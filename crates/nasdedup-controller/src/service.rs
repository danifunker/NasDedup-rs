//! Scanning on a schedule: one long run that looks at the clock and, once a day, scans its
//! folders, looks for copies and writes a report. It is what the NAS container runs, and what
//! a Windows or systemd service will.
//!
//! - **When.** A round is due when the last one that ended is older than the latest scheduled
//!   moment. So one that was missed, because the machine was off, is made up for; one that
//!   was cut off by a restart is started again, and as a delta scan it soon is where it was;
//!   and a change of the clock does no harm.
//! - **One at a time.** A scan runs until it is finished, days if need be. Scheduled moments
//!   that pass meanwhile are skipped, and the lock on the database keeps any other
//!   program from starting one.
//! - **Until.** Only confirming copies can be given an end time, since it reads whole files. It
//!   stops there and goes on in the next round.
//! - **Trouble.** A folder that cannot be scanned is said and the rest goes on. A round that
//!   fails waits for the next day; it is not tried in a loop.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nasdedup_core::compare::{compare, CompareOptions};
use nasdedup_core::db::WorkLock;
use nasdedup_core::duplicates::{duplicates, DuplicateQuery};
use nasdedup_core::reference::{reference, ReferenceQuery};
use nasdedup_core::{platform, volumes, Db, ScanMonitor};

use crate::job::{Job, JobCtx, Notify};
use crate::report;
use crate::scan::{scan_folder, ScanRequest};
use crate::table::format_size;
use crate::{lock, Controller, Counts, Failure, FailureKind};

const DAY: i64 = 24 * 60 * 60;

/// How often the clock is looked at. Short, so that a stop is noticed soon.
const TICK: Duration = Duration::from_millis(500);

/// Where the end of the last round is kept in the database, in Unix seconds.
const LAST_ROUND: &str = "service_last_round";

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

impl TimeOfDay {
    /// Seconds since it last was this time, when it is `now` seconds after midnight.
    fn since(self, now: i64) -> i64 {
        (now - self.0).rem_euclid(DAY)
    }

    /// Seconds until it is this time again.
    fn until(self, now: i64) -> i64 {
        DAY - self.since(now)
    }
}

#[derive(Debug, Clone)]
pub struct ServiceRequest {
    /// One per folder; all into the same database.
    pub scans: Vec<ScanRequest>,
    pub db: PathBuf,
    pub at: TimeOfDay,
    /// When to stop reading files in full; the next round goes on.
    pub until: Option<TimeOfDay>,
    /// Do one round now and end.
    pub once: bool,
    /// Look for likely copies after the scans.
    pub compare: Option<CompareOptions>,
    /// A folder of our own for the report.
    pub report: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ServiceAction {
    Start(Box<ServiceRequest>),
    Cancel,
}

#[derive(Debug)]
pub enum ServiceEffect {
    /// Something to log.
    Said(String),
    /// It ended: the one round is done, or it was told to stop. With how much trouble it had.
    Ended {
        problems: u64,
    },
    Failed(Failure),
}

pub struct ServiceController {
    notify: Arc<dyn Notify>,
    job: Option<Job<Vec<String>, u64>>,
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
            out.push(
                outcome.map_or_else(ServiceEffect::Failed, |problems| ServiceEffect::Ended {
                    problems,
                }),
            );
        }
        out
    }
}

type Ctx = JobCtx<Vec<String>, u64>;

struct Service<'a> {
    req: &'a ServiceRequest,
    ctx: &'a Ctx,
    /// Everything said, for the shell; and since when for this round's report.
    said: Mutex<Vec<String>>,
    problems: u64,
}

/// Watches a scan or comparison for a stop, and says now and then that it goes on.
struct Watch<'a> {
    service: &'a Service<'a>,
    what: String,
    /// Stop at this moment, in Unix seconds.
    end: Option<i64>,
    last: Mutex<Instant>,
}

/// How often a long step says how far it is.
const STILL_THERE: Duration = Duration::from_secs(15 * 60);

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScanMonitor for Watch<'_> {
    fn cancelled(&self) -> bool {
        self.service.ctx.cancelled() || self.end.is_some_and(|end| unix_now() >= end)
    }

    fn progress(&self, at: &str, counts: &Counts) {
        let mut last = locked(&self.last);
        if last.elapsed() >= STILL_THERE {
            *last = Instant::now();
            let files = counts.files + counts.rollup_files;
            self.service.say(format!(
                "{}: {files} files so far, {} read, now at {at}",
                self.what,
                format_size(counts.hashed_bytes)
            ));
        }
    }
}

fn unix_now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

impl<'a> Service<'a> {
    fn new(req: &'a ServiceRequest, ctx: &'a Ctx) -> Result<Self, Failure> {
        // Nothing may ever be written into a folder that is scanned.
        if let Some(report) = &req.report {
            let inside = |s: &&ScanRequest| {
                let root = platform::canonical(&s.path).unwrap_or_else(|_| s.path.clone());
                let report = existing(report);
                platform::is_within(&platform::slashed(&root), &platform::slashed(&report))
            };
            if let Some(s) = req.scans.iter().find(inside) {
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
        })
    }

    fn say(&self, line: String) {
        let mut said = locked(&self.said);
        said.push(line);
        self.ctx.set_progress(said.clone());
    }

    fn trouble(&mut self, line: String) {
        self.problems += 1;
        self.say(format!("Warning: {line}"));
    }

    fn run(mut self) -> Result<u64, Failure> {
        if self.req.once {
            let _alone = lock(&self.req.db)?;
            self.round()?;
            return Ok(self.problems);
        }
        let mut waiting = false;
        while !self.ctx.cancelled() {
            if self.is_due()? {
                match WorkLock::take(&self.req.db)? {
                    Some(_alone) => {
                        waiting = false;
                        if let Err(f) = self.round() {
                            self.trouble(format!("this round failed: {}", f.message));
                        }
                        // One that was told to stop is not done: it is due again at the next start.
                        if !self.ctx.cancelled() {
                            self.remember()?;
                            self.say_next();
                        }
                    }
                    None if !waiting => {
                        waiting = true;
                        self.say("waiting for another scan into this database to end".into());
                    }
                    None => {}
                }
            } else if locked(&self.said).is_empty() {
                self.say_next();
            }
            // Lines said shortly after one another are only sure to be passed on with this, once
            // the last wake is a moment ago.
            std::thread::sleep(TICK);
            let said = locked(&self.said).clone();
            self.ctx.set_progress(said);
            self.sleep(if waiting { 60 } else { 20 });
        }
        Ok(self.problems)
    }

    fn sleep(&self, seconds: u64) {
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until && !self.ctx.cancelled() {
            std::thread::sleep(TICK);
        }
    }

    fn is_due(&self) -> Result<bool, Failure> {
        let last: Option<i64> = match self.req.db.exists() {
            true => Db::open(&self.req.db)?
                .meta(LAST_ROUND)?
                .and_then(|v| v.parse().ok()),
            false => None,
        };
        let of_day = platform::local_time().seconds_since_midnight();
        Ok(is_due(last, unix_now(), of_day, self.req.at))
    }

    fn remember(&self) -> Result<(), Failure> {
        Ok(Db::open(&self.req.db)?.set_meta(LAST_ROUND, &unix_now().to_string())?)
    }

    fn say_next(&self) {
        let of_day = platform::local_time().seconds_since_midnight();
        let left = self.req.at.until(of_day);
        self.say(format!(
            "the next round starts in {} h {} min",
            left / 3600,
            left % 3600 / 60
        ));
    }

    fn watch(&self, what: String, end: Option<i64>) -> Watch<'_> {
        Watch {
            service: self,
            what,
            end,
            last: Mutex::new(Instant::now()),
        }
    }

    /// All folders, then the comparison, then the report.
    fn round(&mut self) -> Result<(), Failure> {
        let first_line = locked(&self.said).len();
        for scan in &self.req.scans {
            if self.ctx.cancelled() {
                return Ok(());
            }
            let path = scan.path.display().to_string();
            self.say(format!("scanning {path}"));
            let result = scan_folder(scan, &self.watch(format!("scanning {path}"), None));
            match result {
                Ok(r) if !r.completed => {
                    self.say(format!("scanning {path} was stopped; the next one goes on"));
                }
                Ok(r) => {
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
                }
                Err(f) => self.trouble(format!("{path} was not scanned: {}", f.message)),
            }
        }
        if let Some(options) = &self.req.compare {
            self.compare(options)?;
        }
        if self.ctx.cancelled() {
            return Ok(());
        }
        if let Some(folder) = &self.req.report {
            let log = locked(&self.said)[first_line..].to_vec();
            write_report(&self.req.db, folder, &log)?;
            self.say(format!("the report is in {}", folder.display()));
        }
        Ok(())
    }

    fn compare(&mut self, options: &CompareOptions) -> Result<(), Failure> {
        // First all samples, which are quick; then, if asked for, reading in full.
        let mut steps = vec![(false, None)];
        if options.confirm {
            let of_day = platform::local_time().seconds_since_midnight();
            let end = self.req.until.map(|t| unix_now() + t.until(of_day));
            steps.push((true, end));
        }
        for (confirm, end) in steps {
            if self.ctx.cancelled() {
                return Ok(());
            }
            let what = if confirm {
                "reading likely copies in full"
            } else {
                "comparing files of the same size"
            };
            self.say(what.into());
            let mut db = Db::open(&self.req.db)?;
            let options = CompareOptions {
                confirm,
                ..options.clone()
            };
            let r = compare(&mut db, &options, &self.watch(what.into(), end))?;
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
        Ok(())
    }
}

/// Whether a round is due: none has ended since the latest scheduled moment.
fn is_due(last: Option<i64>, now: i64, of_day: i64, at: TimeOfDay) -> bool {
    // A last round in the future comes from a clock that was set back.
    last.is_none_or(|last| last < now - at.since(of_day) || last > now + DAY)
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
        let (now, of_day) = (1_000_000, 10 * HOUR);
        let due = |last| is_due(last, now, of_day, at);
        assert!(due(None), "the first one starts at once");
        assert!(due(Some(now - 8 * HOUR)), "missed: the machine was off");
        assert!(!due(Some(now - 7 * HOUR)), "done this night");
        // A scan of three days that ended an hour ago: the nights it took are skipped.
        assert!(!due(Some(now - HOUR)));
        assert!(due(Some(now + 9 * DAY)), "the clock was set back");
        assert_eq!(at.until(10 * HOUR), 16 * HOUR + HOUR / 2);
        for bad in ["24:00", "2", "12:60", "-1:00", "a:b"] {
            assert!(bad.parse::<TimeOfDay>().is_err(), "{bad}");
        }
    }

    fn request(tmp: &Path) -> ServiceRequest {
        let db = tmp.join("data/agent.db");
        let scan = |name: &str| ScanRequest {
            path: tmp.join(name),
            db: db.clone(),
            rules: RulesChoice::Builtin,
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
            db: db.clone(),
            at: "02:30".parse().unwrap(),
            until: None,
            once: true,
            compare: Some(CompareOptions::default()),
            report: Some(tmp.join("data/report")),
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
                    ServiceEffect::Said(line) => {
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

    // What the NAS does every night: all shares, a missing one does not stop the rest.
    #[test]
    fn one_round_scans_compares_and_leaves_a_report() {
        let tmp = tempfile::tempdir().unwrap();
        let (said, end) = run(request(tmp.path()), "");
        assert!(
            matches!(end, Some(ServiceEffect::Ended { problems: 1 })),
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
        Db::open(&req.db).unwrap().conn.execute(forget, []).unwrap();
        run(req.clone(), "scanning");
        let (said, _) = run(req, "the next round starts");
        assert!(said[0].starts_with("scanning"), "{said:?}");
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
