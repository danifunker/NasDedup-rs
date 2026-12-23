//! What a second shell in the same program may ask of a running service, and what it can see of
//! it: the web console, beside the log. The service looks here between its steps.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use nasdedup_core::Db;

use crate::service::{wall_now, Line, TimeOfDay};
use crate::Failure;

/// Where a schedule chosen here is kept in the database: a time, or [`NEVER`].
const SCHEDULE: &str = "service_schedule";
const NEVER: &str = "never";

/// Lines of the log a shell can ask for.
const LINES: usize = 200;

/// The round that runs now.
#[derive(Debug, Clone)]
pub struct Running {
    /// The step it is at, such as `scanning /volume1/Media`.
    pub doing: String,
    /// The folder or file it was last seen at.
    pub at: String,
    /// Of this step.
    pub files: u64,
    pub read_bytes: u64,
    pub since: Instant,
    /// It was told to stop, and is finishing what it has open.
    pub stopping: bool,
}

#[derive(Default)]
struct State {
    /// `Some(None)`: only when asked.
    schedule: Option<Option<TimeOfDay>>,
    asked: bool,
    running: Option<Running>,
    /// Rounds that ended, however they did.
    ended: u64,
    lines: Vec<Line>,
}

/// Says whether the service may begin.
type Gate = Box<dyn Fn() -> bool + Send + Sync>;

pub struct Control {
    db: PathBuf,
    /// Taken away once it has said yes.
    gate: Mutex<Option<Gate>>,
    state: Mutex<State>,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control").finish_non_exhaustive()
    }
}

impl Control {
    /// For the service into this database, with the schedule chosen here before, if any.
    pub fn new(db: PathBuf) -> Self {
        let kept = if db.exists() {
            Db::open(&db).and_then(|db| db.meta(SCHEDULE))
        } else {
            Ok(None)
        };
        let kept = kept.unwrap_or_else(|e| {
            log::warn!("the chosen schedule could not be read: {e:#}");
            None
        });
        let schedule = kept.and_then(|text| match text.as_str() {
            NEVER => Some(None),
            time => time.parse().ok().map(Some),
        });
        Control {
            db,
            gate: Mutex::new(None),
            state: Mutex::new(State {
                schedule,
                ..State::default()
            }),
        }
    }

    /// Begin nothing until `may_begin` says yes. It is asked again and again.
    pub fn hold_until(self, may_begin: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(may_begin));
        self
    }

    pub(crate) fn held(&self) -> bool {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let held = gate.as_ref().is_some_and(|may_begin| !may_begin());
        if !held {
            *gate = None;
        }
        held
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- for the shell ----------------------------------------------------

    /// Start a round as soon as none runs.
    pub fn scan_now(&self) {
        let mut state = self.lock();
        // Asked for twice while one runs is once: that one does it.
        state.asked = state.running.as_ref().is_none_or(|r| r.stopping);
    }

    /// End the round that runs. What it did is kept, and the next one goes on from there.
    pub fn stop(&self) {
        let mut state = self.lock();
        state.asked = false;
        if let Some(running) = &mut state.running {
            running.stopping = true;
        }
    }

    /// When rounds start every day; `None` for only when asked. Kept for the next start.
    pub fn set_schedule(&self, at: Option<TimeOfDay>) -> Result<(), Failure> {
        let text = at.map_or(NEVER.to_string(), |at| at.to_string());
        Db::open(&self.db)?.set_meta(SCHEDULE, &text)?;
        self.lock().schedule = Some(at);
        Ok(())
    }

    /// The schedule in force, where `given` is the one from the command line.
    pub fn schedule(&self, given: TimeOfDay) -> Option<TimeOfDay> {
        self.lock().schedule.unwrap_or(Some(given))
    }

    /// Seconds until the next round by that schedule.
    pub fn next_in(&self, given: TimeOfDay) -> Option<u64> {
        let left = self.schedule(given)?.until(wall_now());
        Some(left.max(0) as u64)
    }

    pub fn running(&self) -> Option<Running> {
        self.lock().running.clone()
    }

    /// How many rounds have ended since the start: another number means there is news.
    pub fn ended(&self) -> u64 {
        self.lock().ended
    }

    /// Whether a round was asked for and has not begun.
    pub fn waiting(&self) -> bool {
        self.lock().asked
    }

    /// The newest lines of the log, newest first.
    pub fn lines(&self) -> Vec<Line> {
        self.lock().lines.iter().rev().cloned().collect()
    }

    // --- for the service --------------------------------------------------

    pub(crate) fn begin(&self) {
        let mut state = self.lock();
        state.asked = false;
        state.running = Some(Running {
            doing: "starting".into(),
            at: String::new(),
            files: 0,
            read_bytes: 0,
            since: Instant::now(),
            stopping: false,
        });
    }

    pub(crate) fn step(&self, doing: &str) {
        if let Some(r) = &mut self.lock().running {
            r.doing = doing.to_string();
            r.at.clear();
            (r.files, r.read_bytes) = (0, 0);
        }
    }

    pub(crate) fn progress(&self, at: &str, files: u64, read_bytes: u64) {
        if let Some(r) = &mut self.lock().running {
            if r.at != at {
                r.at = at.to_string();
            }
            (r.files, r.read_bytes) = (files, read_bytes);
        }
    }

    pub(crate) fn end(&self) {
        let mut state = self.lock();
        state.running = None;
        state.ended += 1;
    }

    pub(crate) fn stopping(&self) -> bool {
        self.lock().running.as_ref().is_some_and(|r| r.stopping)
    }

    pub(crate) fn say(&self, line: Line) {
        let lines = &mut self.lock().lines;
        if lines.len() == LINES {
            lines.remove(0);
        }
        lines.push(line);
    }
}
