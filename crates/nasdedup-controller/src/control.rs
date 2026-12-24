//! What a second shell in the same program may ask of a running service, and what it can see of
//! it: the web console, beside the log. The service looks here between its steps.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use nasdedup_core::recheck::{standing, Standing};
use nasdedup_core::{platform, Db};
use serde::{Deserialize, Serialize};

use crate::scan::{folders_in, rules_of, ScanRequest};
use crate::service::{wall_now, Line, TimeOfDay};
use crate::Failure;

/// Where a schedule chosen here is kept in the database: a time, or [`NEVER`].
const SCHEDULE: &str = "service_schedule";
const NEVER: &str = "never";

/// Where the folders the user left out are kept.
const LEFT_OUT: &str = "service_left_out";

/// And what is read overnight, and until when.
const OVERNIGHT: &str = "service_overnight";

/// In how many days every file is read again, to find damaged ones; 0 for never.
const RECHECK: &str = "service_recheck";
pub const RECHECK_DAYS: u32 = 30;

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

/// What the nightly rounds read in full, once everything else is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Overnight {
    Nothing,
    /// Files that look the same as another one.
    Likely,
    /// Those first, then all others, over as many nights as it takes.
    Everything,
}

/// A folder the service would scan, for the user to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// Its whole path, `/`-separated.
    pub path: String,
    pub name: String,
    pub scanned: bool,
    /// The command line leaves it out, so it cannot be chosen here.
    pub closed: bool,
}

/// Names of folders that hold backups. Scanning those takes long and says little, so they are
/// left out until the user wants them.
fn is_backup(name: &str) -> bool {
    let name = name.to_lowercase();
    ["time machine", "timemachine", "backup"]
        .iter()
        .any(|b| name.contains(b))
}

#[derive(Default)]
struct State {
    /// What the user left out, once they chose.
    left_out: Option<Vec<String>>,
    /// Rounds were done before there was a choice, so none is waited for.
    older: bool,
    /// `Some(None)`: only when asked.
    schedule: Option<Option<TimeOfDay>>,
    asked: bool,
    /// The round that was asked for reads every file in full.
    full: bool,
    overnight: Option<(Overnight, TimeOfDay)>,
    recheck: Option<u32>,
    /// What the command line says of it.
    recheck_given: Option<u32>,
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
    /// The folders whose folders are scanned, and how.
    shares: Vec<ScanRequest>,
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
        let read = || -> anyhow::Result<_> {
            if !db.exists() {
                return Ok((None, None, None, None, false));
            }
            let db = Db::open(&db)?;
            let older = db.meta(crate::service::LAST_ROUND)?.is_some();
            Ok((
                db.meta(SCHEDULE)?,
                db.meta(LEFT_OUT)?,
                db.meta(OVERNIGHT)?,
                db.meta(RECHECK)?,
                older,
            ))
        };
        let (kept, left_out, overnight, recheck, older) = read().unwrap_or_else(|e| {
            log::warn!("what was chosen on the web pages could not be read: {e:#}");
            (None, None, None, None, false)
        });
        let left_out = left_out.and_then(|t| serde_json::from_str(&t).ok());
        let overnight = overnight.and_then(|t: String| {
            let (what, until) = t.split_once(' ')?;
            let what = serde_json::from_value(what.into()).ok()?;
            Some((what, until.parse().ok()?))
        });
        let schedule = kept.and_then(|text| match text.as_str() {
            NEVER => Some(None),
            time => time.parse().ok().map(Some),
        });
        Control {
            db,
            gate: Mutex::new(None),
            shares: Vec::new(),
            state: Mutex::new(State {
                schedule,
                left_out,
                overnight,
                recheck: recheck.and_then(|t: String| t.parse().ok()),
                older,
                ..State::default()
            }),
        }
    }

    /// Begin nothing until `may_begin` says yes. It is asked again and again.
    pub fn hold_until(self, may_begin: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(may_begin));
        self
    }

    /// Let the user choose among the folders in these.
    pub fn with_shares(self, shares: Vec<ScanRequest>) -> Self {
        Control { shares, ..self }
    }

    pub(crate) fn held(&self) -> bool {
        if !self.is_set_up() {
            return true;
        }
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

    /// Whether there is nothing the user has to choose before the first round.
    pub fn is_set_up(&self) -> bool {
        let state = self.lock();
        self.shares.is_empty() || state.older || state.left_out.is_some()
    }

    /// The folders there are to choose from, as they are now.
    pub fn folders(&self) -> Result<Vec<Folder>, Failure> {
        let left_out = self.lock().left_out.clone();
        let older = self.lock().older;
        let mut out = Vec::new();
        for all in &self.shares {
            let rules = rules_of(all)?;
            for path in folders_in(all)? {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let name = name.into_owned();
                let path = platform::slashed(&path);
                let closed = rules.is_excluded(&path);
                let wanted = match &left_out {
                    Some(left_out) => !left_out.contains(&path),
                    // Until there is a choice, what was scanned goes on being scanned.
                    None => older || !is_backup(&name),
                };
                out.push(Folder {
                    scanned: wanted && !closed,
                    closed,
                    name,
                    path,
                });
            }
        }
        Ok(out)
    }

    /// Scan these of [`Self::folders`] from now on, and new ones that come. What is left out now
    /// leaves the reports with the next round.
    pub fn choose_folders(&self, wanted: &[String]) -> Result<(), Failure> {
        let mut left_out: Vec<String> = Vec::new();
        for folder in self.folders()? {
            if !folder.closed && !wanted.contains(&folder.path) {
                left_out.push(folder.path);
            }
        }
        let text = serde_json::to_string(&left_out).map_err(anyhow::Error::from)?;
        Db::open(&self.db)?.set_meta(LEFT_OUT, &text)?;
        self.lock().left_out = Some(left_out);
        Ok(())
    }

    /// The paths to leave out besides what the command line says.
    pub(crate) fn left_out(&self) -> Vec<String> {
        self.lock().left_out.clone().unwrap_or_default()
    }

    /// The same, and read every file in full that was not yet: for a large disk that takes days.
    pub fn full_check_now(&self) {
        self.scan_now();
        let mut state = self.lock();
        (state.asked, state.full) = (true, true);
    }

    /// What is read overnight, and until when no further file is begun. `None` when nobody chose,
    /// and the command line says it.
    pub fn overnight(&self) -> Option<(Overnight, TimeOfDay)> {
        self.lock().overnight
    }

    pub fn set_overnight(&self, what: Overnight, until: TimeOfDay) -> Result<(), Failure> {
        let name = serde_json::to_value(what).map_err(anyhow::Error::from)?;
        let text = format!("{} {until}", name.as_str().unwrap_or_default());
        Db::open(&self.db)?.set_meta(OVERNIGHT, &text)?;
        self.lock().overnight = Some((what, until));
        Ok(())
    }

    /// In how many days every file is read again to find damaged ones; 0 for never.
    pub fn recheck(&self) -> u32 {
        let state = self.lock();
        let given = state.recheck.or(state.recheck_given);
        given.unwrap_or(RECHECK_DAYS)
    }

    pub fn set_recheck(&self, days: u32) -> Result<(), Failure> {
        Db::open(&self.db)?.set_meta(RECHECK, &days.to_string())?;
        self.lock().recheck = Some(days);
        Ok(())
    }

    /// What the command line says, which a choice on the pages goes before.
    pub fn give_recheck(&self, days: u32) {
        self.lock().recheck_given = Some(days);
    }

    /// How many of all files were read within that time.
    pub fn rechecked(&self) -> Result<Standing, Failure> {
        if !self.db.exists() {
            return Ok(Standing::default());
        }
        let days = self.recheck().max(1);
        Ok(standing(&Db::open(&self.db)?, days)?)
    }

    /// Files that were never read in full, and their size.
    pub fn unread(&self) -> Result<(u64, u64), Failure> {
        if !self.db.exists() {
            return Ok((0, 0));
        }
        Ok(nasdedup_core::compare::unread(&Db::open(&self.db)?)?)
    }

    /// Start a round as soon as none runs.
    pub fn scan_now(&self) {
        let mut state = self.lock();
        // Asked for twice while one runs is once: that one does it.
        state.asked = state.running.as_ref().is_none_or(|r| r.stopping);
    }

    /// End the round that runs. What it did is kept, and the next one goes on from there.
    pub fn stop(&self) {
        let mut state = self.lock();
        (state.asked, state.full) = (false, false);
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

    /// Whether the round is to read every file in full.
    pub(crate) fn begin(&self) -> bool {
        let mut state = self.lock();
        state.asked = false;
        let full = std::mem::take(&mut state.full);
        state.running = Some(Running {
            doing: "starting".into(),
            at: String::new(),
            files: 0,
            read_bytes: 0,
            since: Instant::now(),
            stopping: false,
        });
        full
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
