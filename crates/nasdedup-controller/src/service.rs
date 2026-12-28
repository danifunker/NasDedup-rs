//! Scanning on a schedule: one long run that looks at the clock and, once a day, scans its
//! folders, looks for copies and writes a report. It is what the NAS container runs, and what
//! a Windows or systemd service will.
//!
//! - **When.** A round is due when the last one that ended is older than the latest scheduled
//!   moment, both by the clock on the wall. So one that was missed, because the machine was
//!   off, is made up for; one that was cut off by a restart is started again, and as
//!   a delta scan it soon is where it was; and an hour that comes twice in autumn
//!   starts no second round.
//! - **One at a time.** A scan runs until it is finished, days if need be. Scheduled moments
//!   that pass meanwhile are skipped, and the lock on the database keeps any other
//!   program from starting one.
//! - **Until.** Only confirming copies can be given an end time, since it reads whole files.
//!   After that time it begins no further file, finishes those it is reading, and goes on
//!   in the next round. A round that gets there later in the day leaves it out.
//! - **Shares.** Instead of folders it can be given the one they are all in, such as a NAS's
//!   volume. That is listed again in every round, so a new share is scanned without
//!   being named, and one that is gone or left out from now on leaves the index.
//! - **Orders.** With a [`Control`] another shell can start or stop a round and change the time;
//!   what it chose is kept and goes before what the command line says. A round
//!   that was stopped so counts as done: the next one is the next night's.
//! - **Trouble.** What fails is said, in the log and the report, and the rest goes on. A round
//!   that fails waits for the next day; neither it nor a database that cannot be
//!   written ends the service, which would only be started again and again.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nasdedup_core::compare::{compare_and_open, CompareOptions};
use nasdedup_core::db::WorkLock;
use nasdedup_core::duplicates::{duplicates, DuplicateQuery};
use nasdedup_core::platform::LocalTime;
use nasdedup_core::recheck::{recheck, RecheckOptions};
use nasdedup_core::reference::{reference, ReferenceQuery};
use nasdedup_core::{platform, volumes, Db, ScanMonitor};

use crate::control::{Control, Overnight};
use crate::job::{Job, JobCtx, Notify};
use crate::link::{has_hub, sync_now};
use crate::report;
use crate::scan::{news, opening, refresh, rules_of, scan_folder, shares, ScanRequest};
use crate::table::format_size;
use crate::{lock, Controller, Counts, Failure, FailureKind};

const DAY: i64 = 24 * 60 * 60;

/// How often the clock is looked at. Short, so that a stop is noticed soon.
const TICK: Duration = Duration::from_millis(500);

/// Where the end of the last round is kept in the database, in seconds by the clock on the wall.
pub(crate) const LAST_ROUND: &str = "service_last_round";

/// The folders the round that is not done yet has scanned to the end: when, and with what choices.
const SCANNED: &str = "service_scanned";

/// A time of day, in seconds since midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeOfDay(i64);

impl std::str::FromStr for TimeOfDay {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let parts = s.split_once(':').and_then(|(h, m)| {
            let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
            ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
        });
        let (h, m) = parts.ok_or("a time looks like 02:30")?;
        Ok(TimeOfDay((h * 60 + m) * 60))
    }
}

impl std::fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / 3600, self.0 % 3600 / 60)
    }
}

impl TimeOfDay {
    /// Seconds since it last was this time, when it is `now` seconds after midnight.
    fn since(self, now: i64) -> i64 {
        (now - self.0).rem_euclid(DAY)
    }

    /// Seconds until it is this time again.
    pub(crate) fn until(self, now: i64) -> i64 {
        DAY - self.since(now)
    }

    /// How much is left at `now` of the part of the day that begins at `self` and lasts to `end`.
    fn left_until(self, end: TimeOfDay, now: i64) -> i64 {
        let length = match self.since(end.0) {
            0 => DAY,
            length => length,
        };
        length - self.since(now)
    }
}

type Hook = dyn Fn() -> Result<(), String> + Send + Sync;

/// What the program around the service does with what a round found.
#[derive(Clone)]
pub struct AfterRound(Arc<Hook>);

impl AfterRound {
    pub fn new(what: impl Fn() -> Result<(), String> + Send + Sync + 'static) -> Self {
        AfterRound(Arc::new(what))
    }
}

impl std::fmt::Debug for AfterRound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AfterRound")
    }
}

#[derive(Debug, Clone)]
pub struct ServiceRequest {
    /// One per folder; all into the same database.
    pub scans: Vec<ScanRequest>,
    /// Their paths are no folders to scan but what those are in: every folder there is scanned.
    pub shares: Vec<ScanRequest>,
    pub db: PathBuf,
    pub at: TimeOfDay,
    /// When to begin no further file that is read in full; the next round goes on.
    pub until: Option<TimeOfDay>,
    /// Do one round now and end.
    pub once: bool,
    /// Look for likely copies after the scans.
    pub compare: Option<CompareOptions>,
    /// Read files again to find damaged ones, so that all come by once in so many days; 0 for
    /// never. What was chosen on the hub's pages goes before it.
    pub recheck: Option<u32>,
    /// A folder of our own for the report.
    pub report: Option<PathBuf>,
    /// Through which another shell gives orders and looks on.
    pub control: Option<Arc<Control>>,
    /// Done at the end of each round, before the report.
    pub after_round: Option<AfterRound>,
}

#[derive(Debug)]
pub enum ServiceAction {
    Start(Box<ServiceRequest>),
    Cancel,
}

/// A line of the log, and when it was said.
#[derive(Debug, Clone)]
pub struct Line {
    pub at: LocalTime,
    pub text: String,
}

#[derive(Debug)]
pub enum ServiceEffect {
    /// Something to log.
    Said(Line),
    /// It ended, with how much trouble it had.
    Ended {
        problems: u64,
        /// It was told to stop, and did not get to its end.
        stopped: bool,
    },
    Failed(Failure),
}

pub struct ServiceController {
    notify: Arc<dyn Notify>,
    job: Option<Job<Vec<Line>, ServiceEffect>>,
    /// Lines of the job's log handed out already.
    told: usize,
}

impl ServiceController {
    pub fn new(notify: Arc<dyn Notify>) -> Self {
        ServiceController {
            notify,
            job: None,
            told: 0,
        }
    }
}

impl Controller for ServiceController {
    type Action = ServiceAction;
    type Effect = ServiceEffect;

    fn apply(&mut self, action: ServiceAction) -> Vec<ServiceEffect> {
        match action {
            ServiceAction::Start(request) if self.job.is_none() => {
                self.job = Some(Job::start(
                    "service",
                    Arc::clone(&self.notify),
                    move |ctx| Service::new(&request, ctx)?.run(),
                ));
            }
            ServiceAction::Start(_) => {}
            ServiceAction::Cancel => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
            }
        }
        Vec::new()
    }

    fn tick(&mut self) -> Vec<ServiceEffect> {
        let Some(job) = &self.job else {
            return Vec::new();
        };
        let outcome = job.take_outcome();
        let lines = job.progress();
        let new = lines.iter().skip(self.told).cloned();
        let mut out: Vec<ServiceEffect> = new.map(ServiceEffect::Said).collect();
        self.told = lines.len();
        if let Some(outcome) = outcome {
            self.job = None;
            out.push(outcome.unwrap_or_else(ServiceEffect::Failed));
        }
        out
    }
}

type Ctx = JobCtx<Vec<Line>, ServiceEffect>;

struct Service<'a> {
    req: &'a ServiceRequest,
    ctx: &'a Ctx,
    /// Everything said, for the shell; and since when for this round's report.
    said: Mutex<Vec<Line>>,
    problems: u64,
    /// When the last round ended, if that was in this run: the database may refuse to keep it.
    last: Option<i64>,
    /// This round was asked for, whatever the time.
    by_hand: bool,
    /// And reads every file in full.
    full: bool,
}

/// Watches a scan or comparison for a stop, and says now and then that it goes on.
struct Watch<'a> {
    service: &'a Service<'a>,
    what: String,
    /// Begin nothing new from this moment on.
    end: Option<Instant>,
    last: Mutex<Instant>,
}

/// How often a long step says how far it is.
const STILL_THERE: Duration = Duration::from_secs(15 * 60);

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScanMonitor for Watch<'_> {
    fn cancelled(&self) -> bool {
        self.service.stopped()
    }

    fn enough(&self) -> bool {
        self.end.is_some_and(|end| Instant::now() >= end)
    }

    fn progress(&self, at: &str, counts: &Counts) {
        let files = counts.files + counts.rollup_files;
        if let Some(control) = &self.service.req.control {
            control.progress(at, files, counts.hashed_bytes);
        }
        log::trace!("{}: at {at}", self.what);
        let mut last = locked(&self.last);
        if last.elapsed() >= STILL_THERE {
            *last = Instant::now();
            self.service.say(format!(
                "{}: {files} files so far, {} read, now at {at}",
                self.what,
                format_size(counts.hashed_bytes)
            ));
        }
    }
}

pub(crate) fn wall_now() -> i64 {
    platform::local_time().wall_seconds()
}

impl<'a> Service<'a> {
    fn new(req: &'a ServiceRequest, ctx: &'a Ctx) -> Result<Self, Failure> {
        let every = || req.scans.iter().chain(&req.shares);
        for scan in every() {
            rules_of(scan)?;
        }
        // Nothing may ever be written into a folder that is scanned.
        if let Some(report) = &req.report {
            let folder = std::path::absolute(report).unwrap_or_else(|_| report.clone());
            let folder = existing(&folder);
            if folder.components().any(|c| c == Component::ParentDir) {
                return Err(Failure::new(
                    FailureKind::BadRequest,
                    format!(
                        "cannot tell where the report folder {} is",
                        report.display()
                    ),
                ));
            }
            let scanned = |s: &&ScanRequest| {
                is_inside(&folder, &s.path) && !s.own_folders.iter().any(|o| is_inside(&folder, o))
            };
            if let Some(s) = every().find(scanned) {
                return Err(Failure::new(
                    FailureKind::BadRequest,
                    format!(
                        "the report folder {} is inside {}, which is scanned; choose another",
                        report.display(),
                        s.path.display()
                    ),
                ));
            }
        }
        Ok(Service {
            req,
            ctx,
            said: Mutex::default(),
            problems: 0,
            last: None,
            by_hand: req.once,
            full: false,
        })
    }

    fn say(&self, text: String) {
        let at = platform::local_time();
        if let Some(control) = &self.req.control {
            let text = text.clone();
            control.say(Line { at, text });
        }
        let mut said = locked(&self.said);
        said.push(Line { at, text });
        self.ctx.tell(said.clone());
    }

    fn trouble(&mut self, line: String) {
        self.problems += 1;
        self.say(format!("Warning: {line}"));
    }

    /// Whether this round is to end, or everything.
    fn stopped(&self) -> bool {
        self.ctx.cancelled() || self.req.control.as_ref().is_some_and(|c| c.stopping())
    }

    /// When rounds start, unless only when asked.
    fn at(&self) -> Option<TimeOfDay> {
        match &self.req.control {
            Some(control) => control.schedule(self.req.at),
            None => Some(self.req.at),
        }
    }

    fn asked(&self) -> bool {
        self.req.control.as_ref().is_some_and(|c| c.waiting())
    }

    fn run(mut self) -> Result<ServiceEffect, Failure> {
        if self.req.once {
            let _alone = lock(&self.req.db)?;
            let finished = self.round()?;
            return Ok(self.ended(!finished));
        }
        let held = || self.req.control.as_ref().is_some_and(|c| c.held());
        if held() {
            self.say("nothing is scanned until the setup on the web pages is done".into());
            while held() && !self.ctx.cancelled() {
                std::thread::sleep(TICK);
            }
        }
        let mut waiting = false;
        while !self.ctx.cancelled() {
            self.by_hand = self.asked();
            let due = |at| is_due(self.last_round(), wall_now(), at);
            if self.by_hand || self.at().is_some_and(due) {
                match WorkLock::take(&self.req.db) {
                    Ok(Some(_alone)) => {
                        waiting = false;
                        if let Some(control) = &self.req.control {
                            self.full = control.begin();
                        }
                        self.guarded_round();
                        if let Some(control) = &self.req.control {
                            control.end();
                        }
                    }
                    Ok(None) if !waiting => {
                        waiting = true;
                        self.say("waiting for another scan into this database to end".into());
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.trouble(format!("this round could not begin: {e:#}"));
                        // Or it would be tried without end.
                        if let Some(control) = &self.req.control {
                            control.stop();
                        }
                        self.remember();
                    }
                }
            } else if locked(&self.said).is_empty() {
                self.say_next();
            }
            self.sleep(if waiting { 60 } else { 20 });
        }
        Ok(self.ended(true))
    }

    fn ended(&self, stopped: bool) -> ServiceEffect {
        ServiceEffect::Ended {
            problems: self.problems,
            stopped,
        }
    }

    /// One round, whatever comes of it, and then the wait for the next.
    fn guarded_round(&mut self) {
        match catch_unwind(AssertUnwindSafe(|| self.round())) {
            // Cut off with the whole program it is not done: it is due again at the next start.
            Ok(Ok(false)) if self.ctx.cancelled() => return,
            Ok(Ok(false)) => self.say("this round was stopped; the next one goes on".into()),
            Ok(Ok(true)) => {}
            Ok(Err(f)) => self.trouble(format!("this round failed: {}", f.message)),
            Err(_) => self.trouble("this round failed: internal error".into()),
        }
        self.remember();
    }

    fn sleep(&self, seconds: u64) {
        let until = Instant::now() + Duration::from_secs(seconds);
        let (asked, at) = (self.asked(), self.at());
        // An order is carried out at once.
        while Instant::now() < until
            && !self.ctx.cancelled()
            && self.asked() == asked
            && self.at() == at
        {
            std::thread::sleep(TICK);
        }
    }

    /// When a round last ended. A database that cannot be read has none: the round will say why.
    fn last_round(&self) -> Option<i64> {
        if self.last.is_some() || !self.req.db.exists() {
            return self.last;
        }
        let kept = Db::open(&self.req.db).and_then(|db| db.meta(LAST_ROUND));
        kept.ok().flatten().and_then(|v| v.parse().ok())
    }

    fn remember(&mut self) {
        let now = wall_now();
        self.last = Some(now);
        let kept = Db::open(&self.req.db).and_then(|db| {
            db.set_meta(SCANNED, "{}")?;
            db.set_meta(LAST_ROUND, &now.to_string())
        });
        if let Err(e) = kept {
            self.trouble(format!("the end of this round could not be stored: {e:#}"));
        }
        self.say_next();
    }

    fn say_next(&self) {
        let Some(at) = self.at() else {
            return self.say("the next round starts when it is asked for".into());
        };
        let left = at.until(wall_now());
        self.say(format!(
            "the next round starts in {} h {} min",
            left / 3600,
            left % 3600 / 60
        ));
    }

    fn watch(&self, what: String, end: Option<Instant>) -> Watch<'_> {
        Watch {
            service: self,
            what,
            end,
            last: Mutex::new(Instant::now()),
        }
    }

    /// Say what begins now, also to who looks on.
    fn step(&self, what: String) {
        if let Some(control) = &self.req.control {
            control.step(&what);
        }
        self.say(what);
    }

    /// All folders, then the comparison, then the report. False when it was told to stop.
    fn round(&mut self) -> Result<bool, Failure> {
        let first_line = locked(&self.said).len();
        let mut noted: Vec<String> = Vec::new();
        let mut scans = self.req.scans.clone();
        let mut changed = false;
        let left_out = self.req.control.as_ref().map(|c| c.left_out());
        for all in &self.req.shares {
            let mut all = all.clone();
            all.exclude.extend(left_out.iter().flatten().cloned());
            let all = &all;
            match shares(all) {
                Ok((found, ended)) => {
                    if found.is_empty() {
                        let folder = all.path.display();
                        self.trouble(format!("there is no folder to scan in {folder}"));
                    }
                    let one = |path| ScanRequest {
                        path,
                        ..all.clone()
                    };
                    scans.extend(found.into_iter().map(one));
                    for r in ended {
                        changed |= news(&r);
                        self.say(format!(
                            "{}: {}; {} entries ended",
                            r.root,
                            r.notes.join("; "),
                            r.counts.deleted
                        ));
                    }
                }
                Err(f) => self.trouble(format!("the shares were not scanned: {}", f.message)),
            }
        }
        // One that was cut off goes on after the folders it had scanned. One that was asked for
        // looks at all of them.
        let mut scanned = self.scanned();
        for scan in &scans {
            if self.stopped() {
                return Ok(false);
            }
            let path = scan.path.display().to_string();
            let choices = choices_of(scan);
            let known = scanned.get(&path);
            let since_due = |at: i64| {
                self.at()
                    .is_some_and(|due| !is_due(Some(at), wall_now(), due))
            };
            if known.is_some_and(|(at, c)| *c == choices && since_due(*at)) && !self.by_hand {
                changed = true;
                self.say(format!("{path} was scanned before the program was ended"));
                continue;
            }
            self.step(format!("scanning {path}"));
            let scan = &ScanRequest {
                quick: scan.quick && !self.full,
                ..scan.clone()
            };
            let result = scan_folder(scan, &self.watch(format!("scanning {path}"), None));
            match result {
                Ok(r) if !r.completed => {
                    self.say(format!("scanning {path} was stopped; the next one goes on"));
                }
                Ok(r) => {
                    changed |= news(&r);
                    scanned.insert(path.clone(), (wall_now(), choices));
                    self.keep_scanned(&scanned);
                    let c = &r.counts;
                    self.say(format!(
                        "scanned {path} in {}: {} files, {} new, {} changed, {} deleted",
                        lasted(r.elapsed_ms / 1000),
                        c.files + c.rollup_files,
                        c.new,
                        c.changed,
                        c.deleted
                    ));
                    if c.errors > 0 {
                        self.trouble(format!(
                            "{} paths in {path} could not be read (nasdedup show errors {})",
                            c.errors, r.scan_id
                        ));
                    }
                    for note in &r.notes {
                        // True of the machine and not of the folder, so once is enough.
                        if note.starts_with("archives were read without") {
                            if !noted.contains(note) {
                                self.say(note.clone());
                                noted.push(note.clone());
                            }
                            continue;
                        }
                        // Archives that stay closed are missing from every report after this.
                        if note.starts_with("archives were not opened") {
                            self.trouble(format!("{path}: {note}"));
                        } else {
                            self.say(format!("{path}: {note}"));
                        }
                    }
                }
                Err(f) => self.trouble(format!("{path} was not scanned: {}", f.message)),
            }
        }
        if let Some(options) = &self.req.compare {
            match self.compare(options) {
                Ok(found) => changed |= found,
                Err(f) => {
                    // It may have come far before that.
                    changed = true;
                    self.trouble(format!("the comparison failed: {}", f.message));
                }
            }
        }
        if let Err(f) = self.recheck() {
            self.trouble(format!("no files were read again: {}", f.message));
        }
        self.lists(changed);
        self.sync();
        if let Some(AfterRound(after)) = &self.req.after_round {
            if let Err(why) = after() {
                self.trouble(format!("the other computers were not taken in: {why}"));
            }
        }
        if self.stopped() {
            return Ok(false);
        }
        if let Some(folder) = &self.req.report {
            let said = locked(&self.said)[first_line..].to_vec();
            let log: Vec<String> = said.into_iter().map(|l| l.text).collect();
            write_report(&self.req.db, folder, &log)?;
            self.say(format!("the report is in {}", folder.display()));
        }
        Ok(true)
    }

    /// Read a night's share of all files again, to find those that were damaged.
    fn recheck(&mut self) -> Result<(), Failure> {
        let control = self.req.control.as_ref();
        let days = control.map_or(self.req.recheck.unwrap_or(0), |c| c.recheck());
        // It is for the night, and not for somebody who waits for a check they asked for.
        if days == 0 || self.stopped() || !self.req.db.exists() || self.by_hand && !self.req.once {
            return Ok(());
        }
        let until = control.and_then(|c| c.overnight()).map(|o| o.1);
        let usual = || control.map(|_| "07:00".parse().expect("a time"));
        let until = until.or(self.req.until).or_else(usual);
        let left = match (self.at(), until) {
            (Some(at), Some(until)) if !self.req.once => Some(at.left_until(until, wall_now())),
            _ => None,
        };
        if left.is_some_and(|left| left <= 0) {
            self.say("no files are read again now: the night is over".into());
            return Ok(());
        }
        let end = left.map(|left| Instant::now() + Duration::from_secs(left as u64));
        let what = "reading files again, to find damaged ones";
        self.step(what.into());
        let mut db = Db::open(&self.req.db)?;
        let options = RecheckOptions {
            days,
            low_priority: !self
                .req
                .scans
                .iter()
                .chain(&self.req.shares)
                .any(|s| s.full_speed),
            ..RecheckOptions::default()
        };
        let r = recheck(&mut db, &options, &self.watch(what.into(), end))?;
        let rest = if r.completed {
            ""
        } else {
            "; the next night goes on"
        };
        self.say(format!(
            "{} files read again, {}{rest}",
            r.files,
            format_size(r.bytes)
        ));
        for (volume, path) in r.damaged.iter().take(20) {
            self.trouble(format!("{path} on {volume} is damaged"));
        }
        if r.damaged.len() > 20 {
            self.trouble(format!(
                "and {} more files are damaged",
                r.damaged.len() - 20
            ));
        }
        if let Some(first) = r.first_errors.first() {
            let more = r.errors;
            self.trouble(format!(
                "{more} files could not be read again; {}: {}",
                first.path, first.message
            ));
        }
        Ok(())
    }

    fn scanned(&self) -> BTreeMap<String, (i64, String)> {
        let kept = || Db::open(&self.req.db).ok()?.meta(SCANNED).ok()?;
        let kept = self.req.db.exists().then(kept).flatten();
        kept.and_then(|k| serde_json::from_str(&k).ok())
            .unwrap_or_default()
    }

    fn keep_scanned(&self, scanned: &BTreeMap<String, (i64, String)>) {
        let kept = serde_json::to_string(scanned).map_err(anyhow::Error::from);
        let kept = kept.and_then(|k| Db::open(&self.req.db)?.set_meta(SCANNED, &k));
        if let Err(e) = kept {
            log::warn!("how far this round is could not be stored: {e:#}");
        }
    }

    fn lists(&mut self, changed: bool) {
        if !self.req.db.exists() {
            return;
        }
        let begins = |what: &str| self.step(what.into());
        if let Err(f) = refresh(&self.req.db, changed, &|| self.stopped(), &begins) {
            self.trouble(format!("the lists were not worked out: {}", f.message));
        }
    }

    /// Send the hub what changed, if this computer has one.
    fn sync(&mut self) {
        if !has_hub(&self.req.db) || self.stopped() {
            return;
        }
        self.step("sending the hub what changed".into());
        let first = self.req.scans.iter().chain(&self.req.shares).next();
        let version = first.map_or(String::new(), |s| s.agent_version.clone());
        let ctx = self.ctx;
        let samples = self.req.compare.is_some();
        match sync_now(&self.req.db, &version, samples, &[], true, &|| {
            ctx.cancelled()
        }) {
            Ok(r) => {
                self.say(format!(
                    "sent the hub {} folders and what is in {} archives; {} files sampled for it",
                    r.folders, r.listings, r.sampled
                ));
                for (volume, why) in r.refused {
                    self.say(format!("volume {volume} was not sent: {why}"));
                }
            }
            // It may be switched off; the next round sends the rest.
            Err(f) => self.trouble(format!("the hub was not reached: {}", f.message)),
        }
    }

    /// Whether it read anything in full, which may show more than was known.
    fn compare(&mut self, options: &CompareOptions) -> Result<bool, Failure> {
        // The rules are the same for all of them.
        let Some(scan) = self.req.scans.iter().chain(&self.req.shares).next() else {
            return Ok(false);
        };
        let opening = opening(scan)?;
        let mut found = false;
        // First all samples, which are quick; then, if asked for, reading in full.
        let mut steps = vec![(false, None)];
        let chosen = self.req.control.as_ref().and_then(|c| c.overnight());
        // A choice made on the pages goes before the command line, and is for the night only.
        let (confirm, everything, end) = match chosen {
            _ if self.full => (true, true, None),
            Some((_, until)) if self.by_hand => (false, false, Some(until)),
            Some((what, until)) => (
                what != Overnight::Nothing,
                what == Overnight::Everything,
                Some(until),
            ),
            None => (options.confirm, options.everything, self.req.until),
        };
        if confirm {
            let now = wall_now();
            // Started by hand, it may read until that time comes; on a schedule, only at night.
            let left = end.map(|until| match self.at() {
                Some(at) if !self.by_hand => at.left_until(until, now),
                _ => until.until(now),
            });
            match left {
                Some(..=0) => self.say(
                    "no likely copies are read in full now: it is past the time to stop that"
                        .into(),
                ),
                Some(left) => {
                    let end = Instant::now() + Duration::from_secs(left as u64);
                    steps.push((true, Some(end)));
                }
                None => steps.push((true, None)),
            }
        }
        let last = steps.len() - 1;
        for (step, (confirm, end)) in steps.into_iter().enumerate() {
            if self.stopped() {
                return Ok(found);
            }
            let what = if confirm {
                if everything {
                    "reading files in full"
                } else {
                    "reading likely copies in full"
                }
            } else {
                "comparing files of the same size"
            };
            self.step(what.into());
            let mut db = Db::open(&self.req.db)?;
            let options = CompareOptions {
                confirm,
                everything: confirm && everything,
                ..options.clone()
            };
            let watch = self.watch(what.into(), end);
            let r = compare_and_open(&mut db, &options, &opening, &watch)?;
            found |= r.hashed + r.opened > 0;
            let rest = if r.completed {
                ""
            } else {
                "; the next round goes on"
            };
            self.say(format!(
                "{} files looked at, {} read; {} likely copies left to confirm, {}{rest}",
                r.sampled + r.hashed,
                format_size(r.read_bytes),
                r.unconfirmed,
                format_size(r.unconfirmed_bytes)
            ));
            if r.opened > 0 {
                self.say(format!(
                    "{} archives, songs, videos and the like looked into",
                    r.opened
                ));
            }
            for note in &r.notes {
                if note.starts_with("archives were not opened") {
                    self.trouble(note.clone());
                } else {
                    self.say(note.clone());
                }
            }
            // The second step comes past the same files again.
            if step != last {
                continue;
            }
            if r.not_connected > 0 {
                let files = r.not_connected;
                self.trouble(format!(
                    "{files} files were not looked at: the folder or volume they are on is not here"
                ));
            }
            if r.changed > 0 {
                let files = r.changed;
                self.say(format!(
                    "{files} files changed since the scan; the next round sees them"
                ));
            }
            if r.errors > 0 {
                let first = r.first_errors.first();
                let first = first.map_or(String::new(), |e| format!("{}: {}", e.path, e.message));
                self.trouble(format!("{} files could not be read; {first}", r.errors));
            }
        }
        Ok(found)
    }
}

/// What a scan of a folder depends on: with other choices it is another one.
fn choices_of(scan: &ScanRequest) -> String {
    format!("{} {}", scan.quick, scan.exclude.join("|"))
}

/// Whether a round is due: none has ended since the latest scheduled moment. All by the clock on
/// the wall, so that 02:00 is one moment also in the night in which it comes twice.
fn is_due(last: Option<i64>, now: i64, at: TimeOfDay) -> bool {
    // A last round in the future comes from a clock that was set back.
    last.is_none_or(|last| last < now - at.since(now) || last > now + DAY)
}

/// Whether a folder, which need not be there yet, is inside a scanned one: by its path, or
/// because the same folder is mounted in two places.
fn is_inside(folder: &Path, scanned: &Path) -> bool {
    let root = platform::canonical(scanned).unwrap_or_else(|_| scanned.to_path_buf());
    let within =
        |folder: &Path| platform::is_within(&platform::slashed(&root), &platform::slashed(folder));
    let there = folder.ancestors().find(|p| p.exists());
    let other_name = || {
        let there = platform::volume_info(there?).ok()?;
        platform::volume_info(&root).ok()?.name_here(&there, folder)
    };
    within(folder) || other_name().is_some_and(|f| within(&f))
}

fn lasted(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The path with as much of it resolved as is there already.
fn existing(path: &Path) -> PathBuf {
    match (platform::canonical(path), path.parent(), path.file_name()) {
        (Ok(path), ..) => path,
        (_, Some(parent), Some(name)) if parent != Path::new("") => existing(parent).join(name),
        _ => path.to_path_buf(),
    }
}

fn write_report(db: &Path, folder: &Path, log: &[String]) -> Result<(), Failure> {
    /// Enough for any spreadsheet, and bounded.
    const ITEMS: usize = 100_000;
    let db = Db::open(db)?;
    let duplicates = duplicates(
        &db,
        &DuplicateQuery {
            limit: ITEMS,
            reference_only: false,
        },
    )?;
    let reference = reference(&db, &ReferenceQuery::default())?;
    report::write(
        folder,
        &report::Report {
            at: platform::local_time(),
            log,
            volumes: &volumes::list(&db)?,
            duplicates: &duplicates,
            reference: &reference,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::RulesChoice;
    use crate::{NoNotify, Verify};

    const HOUR: i64 = 3600;

    #[test]
    fn a_round_is_due_once_per_scheduled_moment() {
        let at: TimeOfDay = "02:30".parse().unwrap();
        // It is 10:00, so the latest moment was 7.5 hours ago.
        let now = 20 * DAY + 10 * HOUR;
        let due = |last| is_due(last, now, at);
        assert!(due(None), "the first one starts at once");
        assert!(due(Some(now - 8 * HOUR)), "missed: the machine was off");
        assert!(!due(Some(now - 7 * HOUR)), "done this night");
        // A scan of three days that ended an hour ago: the nights it took are skipped.
        assert!(!due(Some(now - HOUR)));
        assert!(due(Some(now + 9 * DAY)), "the clock was set back");
        assert_eq!(at.until(10 * HOUR), 16 * HOUR + HOUR / 2);
        // The round of 02:30 ended at 02:50, then the clock went back and it is 02:35 again.
        let ended = 20 * DAY + 2 * HOUR + 50 * 60;
        assert!(!is_due(Some(ended), ended - 15 * 60, at));
        for bad in ["24:00", "2", "12:60", "-1:00", "a:b"] {
            assert!(bad.parse::<TimeOfDay>().is_err(), "{bad}");
        }
    }

    #[test]
    fn reading_in_full_has_the_night_and_not_the_day_after() {
        let time = |t: &str| t.parse::<TimeOfDay>().unwrap();
        let left = |at: &str, until: &str, now: &str| time(at).left_until(time(until), time(now).0);
        assert_eq!(left("02:00", "07:00", "02:00"), 5 * HOUR);
        assert_eq!(left("02:00", "07:00", "06:00"), HOUR);
        assert!(
            left("02:00", "07:00", "07:05") <= 0,
            "the scans took all night"
        );
        assert!(
            left("02:00", "07:00", "10:00") <= 0,
            "started for the first time"
        );
        assert_eq!(left("22:00", "06:00", "01:00"), 5 * HOUR, "over midnight");
        assert!(left("22:00", "06:00", "21:00") <= 0);
    }

    #[test]
    fn a_report_folder_is_known_by_its_whole_path() {
        let relative = existing(&std::path::absolute("not-yet/report").unwrap());
        assert!(relative.is_absolute() && relative.ends_with("not-yet/report"));
        assert!(is_inside(&relative, Path::new(".")));
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.report = Some(tmp.path().join("no-such/../Media/report"));
        let (_, end) = run(req, "");
        assert!(matches!(end, Some(ServiceEffect::Failed(_))));
        assert!(!tmp.path().join("Media/report").exists());
    }

    fn request(tmp: &Path) -> ServiceRequest {
        use crate::SyncMarks;
        let db = tmp.join("data/agent.db");
        let scan = |name: &str| ScanRequest {
            path: tmp.join(name),
            db: db.clone(),
            rules: RulesChoice::Builtin,
            exclude: Vec::new(),
            own_folders: Vec::new(),
            marks: SyncMarks::Ignore,
            verify: Verify::None,
            threads: 0,
            full_speed: false,
            quick: true,
            volume_id: None,
            agent_version: "test".into(),
        };
        for share in ["Media", "Games"] {
            std::fs::create_dir_all(tmp.join(share)).unwrap();
            std::fs::write(tmp.join(share).join("same.iso"), vec![7; 1 << 20]).unwrap();
            std::fs::write(tmp.join(share).join("own.txt"), share).unwrap();
        }
        ServiceRequest {
            scans: vec![scan("Media"), scan("gone"), scan("Games")],
            shares: Vec::new(),
            db: db.clone(),
            at: "02:30".parse().unwrap(),
            until: None,
            once: true,
            compare: Some(CompareOptions::default()),
            recheck: None,
            report: Some(tmp.join("data/report")),
            control: None,
            after_round: None,
        }
    }

    // Milestone 7: the console starts, stops and plans rounds of the service beside it.
    #[test]
    fn another_shell_can_start_stop_and_plan_rounds() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.scans.remove(1);
        req.once = false;
        let control = Arc::new(Control::new(req.db.clone()));
        req.control = Some(Arc::clone(&control));
        // Chosen before the first start: nothing begins by itself then.
        control.set_schedule(None).unwrap();
        let mut c = ServiceController::new(Arc::new(NoNotify));
        c.apply(ServiceAction::Start(Box::new(req.clone())));
        let mut said = Vec::new();
        let mut wait_for = |c: &mut ServiceController, what: &str, times: usize| {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                for effect in c.tick() {
                    if let ServiceEffect::Said(line) = effect {
                        said.push(line.text);
                    }
                }
                if said.iter().filter(|l| l.contains(what)).count() >= times {
                    return said.clone();
                }
                assert!(Instant::now() < deadline, "{what}: {said:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let asked_for = "when it is asked for";
        let said = wait_for(&mut c, asked_for, 1);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(control.running().is_none());
        for round in [1, 2] {
            control.scan_now();
            let said = wait_for(&mut c, asked_for, 1 + round);
            let scanned = said.iter().filter(|l| l.starts_with("scanned ")).count();
            assert_eq!(scanned, 2 * round, "{said:?}");
        }
        assert!(control.lines()[0].text.contains(asked_for));
        // A time that has passed since the last round is due, one still to come is not.
        let next = TimeOfDay((wall_now() + 2 * HOUR).rem_euclid(DAY) / 60 * 60);
        control.set_schedule(Some(next)).unwrap();
        c.apply(ServiceAction::Cancel);

        // Kept for the next start, and before what the command line says.
        let again = Control::new(req.db.clone());
        assert_eq!(again.schedule(req.at), Some(next));
        assert_eq!(
            Control::new(tmp.path().join("no.db")).schedule(req.at),
            Some(req.at)
        );
        // A stop ends the round that runs, and takes back one that was only asked for.
        again.scan_now();
        again.stop();
        assert!(!again.waiting());
        again.begin();
        again.stop();
        assert!(again.stopping() && again.running().is_some_and(|r| r.stopping));
        again.scan_now();
        assert!(again.waiting(), "another one after it");
    }

    // The user's decision of 2026-12-23: no scan before the hub is somebody's.
    #[test]
    fn nothing_is_scanned_while_the_service_is_held() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.once = false;
        let set = tmp.path().join("set");
        let asked = set.clone();
        let control = Control::new(req.db.clone()).hold_until(move || asked.exists());
        req.control = Some(Arc::new(control));
        let mut c = ServiceController::new(Arc::new(NoNotify));
        c.apply(ServiceAction::Start(Box::new(req.clone())));
        std::thread::sleep(TICK * 3);
        let said = c.tick();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(!req.db.exists());
        std::fs::write(&set, "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let scanned = |e: &ServiceEffect| matches!(e, ServiceEffect::Said(l) if l.text.starts_with("scanned"));
        while !c.tick().iter().any(scanned) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Asked for on 2026-12-24: a share of all files is read again at night, and one that was damaged is
    // a warning in the log and in the report.
    #[test]
    fn a_round_finds_a_damaged_file_and_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.scans.remove(1);
        // Only what was read in full once can be compared.
        req.compare = Some(CompareOptions {
            confirm: true,
            ..CompareOptions::default()
        });
        run(req.clone(), "");
        let file = tmp.path().join("Media/same.iso");
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        let mut open = std::fs::File::options().write(true).open(&file).unwrap();
        std::io::Write::write_all(&mut open, b"rot").unwrap();
        open.set_times(std::fs::FileTimes::new().set_modified(before))
            .unwrap();
        drop(open);
        // As the disk would have done it, a month after the scan: the file system knows of nothing.
        let ctime = platform::stat(&file).unwrap().ctime_ns.unwrap_or(0);
        let sql = format!(
            "UPDATE entries SET ctime_ns = {ctime} WHERE ctime_ns IS NOT NULL AND name = 'same.iso'
                 AND dir_id IN (SELECT dir_id FROM dirs WHERE path LIKE '%Media');
             UPDATE scans SET started_at = started_at - 2592000;"
        );
        Db::open(&req.db).unwrap().conn.execute_batch(&sql).unwrap();
        req.recheck = Some(1);
        let (said, _) = run(req.clone(), "");
        let has = |what: &str| said.iter().any(|l| l.contains(what));
        assert!(has("4 files read again"), "{said:?}");
        assert!(has("Media/same.iso on ") && has("is damaged"), "{said:?}");
        let report = std::fs::read_to_string(tmp.path().join("data/report/report.html")).unwrap();
        assert!(report.contains("is damaged"));
        // Without being told to, it reads nothing again.
        req.recheck = None;
        let (said, _) = run(req, "");
        assert!(!said.iter().any(|l| l.contains("read again")), "{said:?}");
    }

    #[test]
    fn a_time_of_day_is_written_as_it_is_read() {
        for time in ["00:00", "02:30", "23:59"] {
            assert_eq!(time.parse::<TimeOfDay>().unwrap().to_string(), time);
        }
    }

    /// Run until it ends or `enough`; what it said, and how it ended.
    fn run(req: ServiceRequest, enough: &str) -> (Vec<String>, Option<ServiceEffect>) {
        let mut c = ServiceController::new(Arc::new(NoNotify));
        c.apply(ServiceAction::Start(Box::new(req)));
        let (mut said, deadline) = (Vec::new(), Instant::now() + Duration::from_secs(60));
        loop {
            for effect in c.tick() {
                match effect {
                    ServiceEffect::Said(Line { text: line, .. }) => {
                        if !enough.is_empty() && line.contains(enough) {
                            c.apply(ServiceAction::Cancel);
                        }
                        said.push(line);
                    }
                    end => return (said, Some(end)),
                }
            }
            assert!(Instant::now() < deadline, "{said:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // A round that was cut off, by a crash or an update, goes on after the folders it had done.
    #[test]
    fn a_round_that_was_cut_off_goes_on_where_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        let is = |said: &[String], text: &str| said.iter().any(|l| l.contains(text));
        // What a round leaves behind that came as far as the first folder: no stop is ever as
        // punctual as that.
        let mut first = req.clone();
        first.scans.truncate(1);
        let (said, _) = run(first, "");
        assert!(is(&said, "Media in") && !is(&said, "Games in"), "{said:?}");
        req.once = false;
        let (said, _) = run(req.clone(), "the next round starts");
        assert!(is(&said, "Media was scanned before"), "{said:?}");
        assert!(!is(&said, "Media in") && is(&said, "Games in"), "{said:?}");
        // It is done now, and one that is asked for looks at everything.
        req.once = true;
        let (said, _) = run(req, "");
        assert!(is(&said, "Media in") && is(&said, "Games in"), "{said:?}");
    }

    // What the NAS does every night: all shares, a missing one does not stop the rest.
    #[test]
    fn one_round_scans_compares_and_leaves_a_report() {
        let tmp = tempfile::tempdir().unwrap();
        let (said, end) = run(request(tmp.path()), "");
        assert!(
            matches!(
                end,
                Some(ServiceEffect::Ended {
                    problems: 1,
                    stopped: false
                })
            ),
            "{said:?}"
        );
        assert!(said.iter().any(|l| l.contains("gone was not scanned")));
        let report = tmp.path().join("data/report");
        let html = std::fs::read_to_string(report.join("report.html")).unwrap();
        assert!(html.contains("Media/same.iso") && html.contains("Games/same.iso"));
        assert!(
            html.contains("was not scanned"),
            "the trouble is in the report"
        );
        let csv = std::fs::read_to_string(report.join("duplicates.csv")).unwrap();
        assert_eq!(csv.lines().count(), 3);
        assert!(!report.join("report.html.new").exists());
    }

    // A whole volume, listed anew every night; the program's own folder is on it, as on a NAS.
    #[test]
    fn a_volume_is_scanned_share_by_share() {
        let tmp = tempfile::tempdir().unwrap();
        let root = platform::canonical(tmp.path()).unwrap();
        let mut req = request(&root);
        let mut all = req.scans.remove(0);
        req.scans.clear();
        all.path = root.clone();
        all.own_folders = vec![root.join("data")];
        std::fs::create_dir_all(root.join("@docker/layer")).unwrap();
        std::fs::create_dir_all(root.join("data/mine")).unwrap();
        req.shares = vec![all];
        let live = |name: &str| -> i64 {
            let sql = "SELECT COUNT(*) FROM entries WHERE name = ?1 AND deleted_in_scan IS NULL";
            let db = Db::open(&req.db).unwrap();
            db.conn.query_row(sql, [name], |r| r.get(0)).unwrap()
        };
        let clean = |req: &ServiceRequest| {
            let (said, end) = run(req.clone(), "");
            let fine = matches!(end, Some(ServiceEffect::Ended { problems: 0, .. }));
            assert!(fine, "{said:?} {end:?}");
            said
        };
        clean(&req);
        assert_eq!(live("same.iso"), 2);
        assert_eq!((live("layer"), live("mine"), live("report")), (0, 0, 0));
        assert!(root.join("data/report/report.html").exists());

        // A new share is found without being named, and one that is gone leaves the index.
        std::fs::rename(root.join("Games"), root.join("Fresh")).unwrap();
        std::fs::write(root.join("Fresh/more.txt"), "x").unwrap();
        let said = clean(&req);
        assert!(
            said.iter().any(|l| l.contains("the folder is gone")),
            "{said:?}"
        );
        assert_eq!(
            (live("Games"), live("more.txt"), live("same.iso")),
            (0, 1, 2)
        );

        // So does one that is left out from now on. The files stay where they are.
        let mut without = req.clone();
        without.shares[0].exclude = vec!["Fresh".into()];
        let said = clean(&without);
        assert!(
            said.iter().any(|l| l.contains("is left out now")),
            "{said:?}"
        );
        assert_eq!((live("more.txt"), live("same.iso")), (0, 1));
        assert!(root.join("Fresh/more.txt").exists());

        // The report may be in a scanned folder only where the program's own folder is.
        let mut wrong = req.clone();
        wrong.report = Some(root.join("Media/report"));
        assert!(matches!(run(wrong, "").1, Some(ServiceEffect::Failed(_))));
        assert!(!root.join("Media/report").exists());
    }

    #[test]
    fn a_schedule_makes_up_for_a_missed_round_and_then_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.once = false;
        let (said, end) = run(req.clone(), "the next round starts");
        assert!(matches!(end, Some(ServiceEffect::Ended { .. })));
        assert!(said[0].starts_with("scanning"), "at once, not at 02:30");
        // Started again the same day: nothing is due.
        let (said, _) = run(req.clone(), "the next round starts");
        assert_eq!(said.len(), 1, "{said:?}");
        // Stopped in the middle: it goes on at the next start.
        let forget = "DELETE FROM meta WHERE key = 'service_last_round'";
        let forget = || Db::open(&req.db).unwrap().conn.execute(forget, []).unwrap();
        forget();
        run(req.clone(), "scanning");
        // Two small folders may all be done before the stop comes, and then nothing is due.
        forget();
        let (said, _) = run(req.clone(), "the next round starts");
        // The first folder may have been done before the stop came.
        let first = &said[0];
        assert!(
            first.starts_with("scanning") || first.contains("was scanned before"),
            "{said:?}"
        );
        assert!(
            said.iter().any(|l| l.contains("the report is in")),
            "{said:?}"
        );
    }

    #[test]
    fn one_round_that_is_stopped_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        // Many small folders, so that the stop comes before the end.
        for i in 0..2000 {
            std::fs::create_dir(tmp.path().join(format!("Media/{i}"))).unwrap();
        }
        req.scans.truncate(1);
        let (said, end) = run(req, "scanning");
        assert!(
            matches!(end, Some(ServiceEffect::Ended { stopped: true, .. })),
            "{said:?} {end:?}"
        );
        assert!(!tmp.path().join("data/report").exists());
    }

    // The first page needs only the first of these, and the last took hours on a real NAS.
    #[test]
    fn what_the_first_page_shows_is_worked_out_first_and_each_part_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let (said, _) = run(request(tmp.path()), "");
        let at = |what: &str| said.iter().position(|l| l.contains(what)).expect(what);
        assert!(at("where the copies are") < at("comparing songs"));
        assert!(at("comparing songs") < at("looking for siblings"));
    }

    // A full disk must not end the service: whoever starts it again would only start the round
    // again, day and night. Here the database is a folder.
    #[test]
    fn a_database_that_cannot_be_used_is_trouble_and_not_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.once = false;
        std::fs::create_dir_all(&req.db).unwrap();
        let (said, end) = run(req, "the next round starts");
        assert!(
            matches!(end, Some(ServiceEffect::Ended { problems: 1.., .. })),
            "{said:?} {end:?}"
        );
        let begun = said.iter().filter(|l| l.contains("scanning"));
        assert!(begun.count() <= 3, "each folder once: {said:?}");
    }

    // A first scan may take days: no second one starts meanwhile, from anywhere.
    #[test]
    fn nothing_else_fills_the_database_during_a_round() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        let held = lock(&req.db).unwrap();
        assert!(lock(&req.db).is_err());
        let (_, end) = run(req.clone(), "");
        let Some(ServiceEffect::Failed(f)) = end else {
            panic!("{end:?}");
        };
        assert!(f.message.contains("already running"));
        req.once = false;
        let (said, _) = run(req.clone(), "waiting for another scan");
        assert_eq!(said.len(), 1, "{said:?}");
        drop(held);
        assert!(lock(&req.db).is_ok());
    }

    #[test]
    fn a_report_is_never_written_into_a_scanned_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let mut req = request(tmp.path());
        req.report = Some(tmp.path().join("Media/new/report"));
        let (_, end) = run(req, "");
        assert!(matches!(end, Some(ServiceEffect::Failed(_))));
        assert!(!tmp.path().join("Media/new").exists());
    }
}
