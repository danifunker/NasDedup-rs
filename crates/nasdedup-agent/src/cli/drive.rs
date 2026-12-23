//! Runs a controller to its answer: the CLI does one thing and exits, so it
//! sends one action and waits for the effect that ends it.
//!
//! Ctrl-C (and SIGTERM, which is how a service is stopped) becomes the
//! controller's own cancel action where it has one, so the work ends tidily. A
//! second one does not wait: it ends the process, as it would have without this.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use nasdedup_controller::{Controller, Notify};

use crate::cli::exit;

/// Wakes the CLI's only thread when a job has something to say.
#[derive(Default)]
pub struct Waker {
    woken: Mutex<bool>,
    signal: Condvar,
    interrupted: AtomicBool,
}

impl Waker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn wait(&self) {
        let guard = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
        let mut woken = self
            .signal
            .wait_while(guard, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }
}

impl Notify for Waker {
    fn wake(&self) {
        *self.woken.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.signal.notify_one();
    }
}

/// Apply `action` and return the first effect, waiting on the controller's job if there is one.
pub fn run<C: Controller>(controller: &mut C, waker: &Waker, action: C::Action) -> C::Effect {
    let effects = controller.apply(action);
    wait(controller, waker, effects, &mut || None)
}

/// [`run`], with Ctrl-C sending `cancel` to the controller.
pub fn run_cancellable<C: Controller>(
    controller: &mut C,
    waker: &Arc<Waker>,
    action: C::Action,
    cancel: C::Action,
) -> C::Effect {
    let mut cancel = catch(waker, cancel);
    let effects = controller.apply(action);
    wait(controller, waker, effects, &mut cancel)
}

/// [`run_cancellable`] for a controller that says things on the way: `each` hands an effect
/// back when it is the last one.
pub fn run_until<C: Controller>(
    controller: &mut C,
    waker: &Arc<Waker>,
    action: C::Action,
    cancel: C::Action,
    mut each: impl FnMut(C::Effect) -> Option<C::Effect>,
) -> C::Effect {
    let mut cancel = catch(waker, cancel);
    let mut effects = controller.apply(action);
    loop {
        for effect in std::mem::take(&mut effects) {
            if let Some(last) = each(effect) {
                return last;
            }
        }
        effects = next(controller, waker, &mut cancel);
    }
}

/// Turn Ctrl-C into `cancel`, once.
fn catch<A>(waker: &Arc<Waker>, cancel: A) -> impl FnMut() -> Option<A> {
    let on_signal = Arc::clone(waker);
    let caught = ctrlc::set_handler(move || {
        if on_signal.interrupted.swap(true, Ordering::SeqCst) {
            std::process::exit(exit::SIGINT);
        }
        on_signal.wake();
    });
    if let Err(e) = caught {
        log::warn!("Ctrl-C will end the scan without tidying up: {e}");
    }
    let (waker, mut cancel) = (Arc::clone(waker), Some(cancel));
    move || {
        let interrupted = waker.interrupted.load(Ordering::SeqCst);
        interrupted.then(|| cancel.take()).flatten()
    }
}

/// Sleep until woken, and collect what happened.
fn next<C: Controller>(
    controller: &mut C,
    waker: &Waker,
    next_action: &mut impl FnMut() -> Option<C::Action>,
) -> Vec<C::Effect> {
    waker.wait();
    let mut effects = next_action().map_or(Vec::new(), |action| controller.apply(action));
    effects.extend(controller.tick());
    effects
}

fn wait<C: Controller>(
    controller: &mut C,
    waker: &Waker,
    mut effects: Vec<C::Effect>,
    next_action: &mut impl FnMut() -> Option<C::Action>,
) -> C::Effect {
    loop {
        if !effects.is_empty() {
            return effects.remove(0);
        }
        effects = next(controller, waker, next_action);
    }
}
