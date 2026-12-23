//! One "wait" abstraction for every slow operation, after rusty-backup's `model::job`.
//!
//! A [`Job`] runs its body on a worker thread under a panic guard, so it always
//! ends with an outcome. The body reports through a [`JobCtx`]; a shell reads
//! [`Job::progress`] to draw and is woken through its [`Notify`], so none needs
//! a timer. Progress wakes are throttled to about 10 Hz; the end always wakes.
//! Dropping a job asks its body to stop: nobody is left to want the answer.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::failure::{Failure, FailureKind};

const WAKE_INTERVAL: Duration = Duration::from_millis(100);

/// Wakes a shell so it calls `tick`; implemented once per shell.
pub trait Notify: Send + Sync {
    fn wake(&self);
}

/// For callers that poll, such as tests.
pub struct NoNotify;

impl Notify for NoNotify {
    fn wake(&self) {}
}

struct State<P, R> {
    progress: P,
    /// Set once, when the body ends; `None` again after it is taken.
    outcome: Option<Result<R, Failure>>,
    ended: bool,
    last_wake: Option<Instant>,
}

struct Shared<P, R> {
    state: Mutex<State<P, R>>,
    cancel: AtomicBool,
    notify: Arc<dyn Notify>,
}

impl<P, R> Shared<P, R> {
    // A panicking body must not take the shell down with a poisoned lock.
    fn lock(&self) -> MutexGuard<'_, State<P, R>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, outcome: Result<R, Failure>) {
        {
            let mut st = self.lock();
            st.outcome = Some(outcome);
            st.ended = true;
        }
        self.notify.wake();
    }
}

/// Handed to a job's body: report progress, and check for cancel.
pub struct JobCtx<P, R> {
    shared: Arc<Shared<P, R>>,
}

impl<P, R> JobCtx<P, R> {
    pub fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Relaxed)
    }

    /// [`Self::set_progress`] for what must not wait for the next change: it always wakes.
    pub fn tell(&self, progress: P) {
        self.shared.lock().progress = progress;
        self.shared.notify.wake();
    }

    pub fn set_progress(&self, progress: P) {
        let due = {
            let mut st = self.shared.lock();
            st.progress = progress;
            let due = st.last_wake.is_none_or(|t| t.elapsed() >= WAKE_INTERVAL);
            if due {
                st.last_wake = Some(Instant::now());
            }
            due
        };
        if due {
            self.shared.notify.wake();
        }
    }
}

pub struct Job<P, R> {
    shared: Arc<Shared<P, R>>,
}

impl<P, R> Job<P, R>
where
    P: Clone + Default + Send + 'static,
    R: Send + 'static,
{
    /// Run `body` on its own thread.
    pub fn start(
        name: &str,
        notify: Arc<dyn Notify>,
        body: impl FnOnce(&JobCtx<P, R>) -> Result<R, Failure> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                progress: P::default(),
                outcome: None,
                ended: false,
                last_wake: None,
            }),
            cancel: AtomicBool::new(false),
            notify,
        });
        let ctx = JobCtx {
            shared: Arc::clone(&shared),
        };
        let spawned = std::thread::Builder::new()
            .name(format!("nasdedup-{name}"))
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| body(&ctx))).unwrap_or_else(|p| {
                    Err(Failure::new(
                        FailureKind::Other,
                        format!("internal error: {}", panic_text(p.as_ref())),
                    ))
                });
                ctx.shared.end(outcome);
            });
        if let Err(e) = spawned {
            shared.end(Err(Failure::from_io(&e, "starting a worker thread")));
        }
        Job { shared }
    }

    pub fn progress(&self) -> P {
        self.shared.lock().progress.clone()
    }

    pub fn is_running(&self) -> bool {
        !self.shared.lock().ended
    }

    /// How the job ended, once; `None` while it runs.
    pub fn take_outcome(&self) -> Option<Result<R, Failure>> {
        self.shared.lock().outcome.take()
    }
}

impl<P, R> Job<P, R> {
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

impl<P, R> Drop for Job<P, R> {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> &str {
    p.downcast_ref::<&str>()
        .copied()
        .or_else(|| p.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("a worker panicked")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct Channel(Mutex<mpsc::Sender<()>>);
    impl Notify for Channel {
        fn wake(&self) {
            let _ = self.0.lock().unwrap().send(());
        }
    }

    fn channel() -> (Arc<dyn Notify>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(Channel(Mutex::new(tx))), rx)
    }

    fn outcome<P, R>(job: &Job<P, R>, rx: &mpsc::Receiver<()>) -> Result<R, Failure>
    where
        P: Clone + Default + Send + 'static,
        R: Send + 'static,
    {
        loop {
            if let Some(o) = job.take_outcome() {
                return o;
            }
            rx.recv_timeout(Duration::from_secs(10))
                .expect("the job wakes its shell when it ends");
        }
    }

    // Milestone 2, controller layer: slow work runs as a job with progress...
    #[test]
    fn a_job_reports_progress_and_its_result_once() {
        let (notify, rx) = channel();
        let job: Job<u32, u32> = Job::start("test", notify, |ctx| {
            ctx.set_progress(7);
            Ok(42)
        });
        assert_eq!(outcome(&job, &rx).unwrap(), 42);
        assert_eq!(job.progress(), 7);
        assert!(!job.is_running());
        assert!(job.take_outcome().is_none());
    }

    // A line of a log said right after another is passed on without waiting for a third.
    #[test]
    fn what_is_told_wakes_the_shell_each_time() {
        let (notify, rx) = channel();
        let (go, wait) = mpsc::channel::<()>();
        let job: Job<u32, ()> = Job::start("test", notify, move |ctx| {
            (1..=3).for_each(|i| ctx.tell(i));
            let _ = wait.recv();
            Ok(())
        });
        for _ in 0..3 {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert_eq!(job.progress(), 3);
        go.send(()).unwrap();
        outcome(&job, &rx).unwrap();
    }

    // ...a cancel...
    #[test]
    fn a_cancel_reaches_the_body() {
        let (notify, rx) = channel();
        let job: Job<(), &str> = Job::start("test", notify, |ctx| {
            while !ctx.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok("stopped")
        });
        assert!(job.is_running());
        job.cancel();
        assert_eq!(outcome(&job, &rx).unwrap(), "stopped");
    }

    // ...and a panic guard.
    #[test]
    fn a_panic_is_a_failure_and_not_a_hang() {
        let (notify, rx) = channel();
        let job: Job<(), ()> = Job::start("test", notify, |_| panic!("on purpose"));
        let failure = outcome(&job, &rx).unwrap_err();
        assert_eq!(failure.message, "internal error: on purpose");
    }
}
