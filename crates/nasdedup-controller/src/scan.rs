//! Scanning one folder into the agent's database.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nasdedup_core::db::WorkLock;
use nasdedup_core::helper::Launch;
use nasdedup_core::scan::SyncMarks;
use nasdedup_core::{
    alike, figures, platform, run_scan_monitored, scan, siblings, volumes, whereabouts, Db, Rules,
    ScanMonitor, ScanOptions, ScanReport, Verify,
};

use crate::job::{Job, JobCtx, Notify};
use crate::scan::ScanEffect::{Failed, Finished};
use crate::{lock, Controller, Counts, Failure, FailureKind};

/// Which rules a scan runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesChoice {
    Builtin,
    File(PathBuf),
    /// One level for everything, with no excludes.
    Level(u8),
}

#[derive(Debug, Clone)]
pub struct ScanRequest {
    pub path: PathBuf,
    pub db: PathBuf,
    pub rules: RulesChoice,
    /// Folders and files to leave out besides those, as `Rules::with_excludes` takes them.
    pub exclude: Vec<String>,
    /// Folders this program writes to; never scanned, by whatever name they are found.
    pub own_folders: Vec<PathBuf>,
    /// What to do about folders a sync program marked.
    pub marks: SyncMarks,
    pub verify: Verify,
    /// Hashing threads; 0 for the default.
    pub threads: usize,
    /// Compete with other programs as an equal, instead of giving way to them.
    pub full_speed: bool,
    /// Read names, sizes and dates only, no file's contents.
    pub quick: bool,
    /// Overrides the volume ID the platform detects.
    pub volume_id: Option<String>,
    pub agent_version: String,
}

#[derive(Debug)]
pub enum ScanAction {
    Start(Box<ScanRequest>),
    /// Stop the running scan; it ends in [`ScanEffect::Finished`] with status `interrupted`.
    Cancel,
}

#[derive(Debug)]
pub enum ScanEffect {
    /// The scan ended with a report. Unreadable paths and a cancel are in it, not failures.
    Finished(Box<ScanReport>),
    Failed(Failure),
    /// One scan at a time: the one already running is unaffected.
    AlreadyRunning,
}

/// What a running scan is doing, for a status line.
#[derive(Debug, Clone, Default)]
pub struct ScanProgress {
    pub folder: String,
    pub counts: Counts,
}

pub struct ScanController {
    notify: Arc<dyn Notify>,
    job: Option<Job<ScanProgress, ScanReport>>,
}

impl ScanController {
    pub fn new(notify: Arc<dyn Notify>) -> Self {
        ScanController { notify, job: None }
    }

    /// The running scan's progress, or `None` when nothing runs.
    pub fn progress(&self) -> Option<ScanProgress> {
        self.job.as_ref().map(Job::progress)
    }
}

impl Controller for ScanController {
    type Action = ScanAction;
    type Effect = ScanEffect;

    fn apply(&mut self, action: ScanAction) -> Vec<ScanEffect> {
        match action {
            ScanAction::Start(_) if self.job.is_some() => vec![ScanEffect::AlreadyRunning],
            ScanAction::Start(request) => {
                self.job = Some(Job::start("scan", Arc::clone(&self.notify), move |ctx| {
                    let _alone = lock(&request.db)?;
                    let mut report = scan_folder(&request, &Monitor(ctx))?;
                    if report.completed {
                        let done =
                            refresh(&request.db, news(&report), &|| ctx.cancelled(), &|_| {});
                        // The scan itself is done and must not be reported as failed.
                        if let Err(f) = done {
                            let note = format!("the lists were not worked out: {}", f.message);
                            report.notes.push(note);
                        }
                    }
                    Ok(report)
                }));
                Vec::new()
            }
            ScanAction::Cancel => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
                Vec::new()
            }
        }
    }

    fn tick(&mut self) -> Vec<ScanEffect> {
        let Some(outcome) = self.job.as_ref().and_then(Job::take_outcome) else {
            return Vec::new();
        };
        self.job = None;
        vec![match outcome {
            Ok(report) => Finished(Box::new(report)),
            Err(failure) => Failed(failure),
        }]
    }
}

type Ctx = JobCtx<ScanProgress, ScanReport>;

struct Monitor<'a>(&'a Ctx);

impl ScanMonitor for Monitor<'_> {
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }

    fn progress(&self, folder: &str, counts: &Counts) {
        self.0.set_progress(ScanProgress {
            folder: folder.to_string(),
            counts: counts.clone(),
        });
    }
}

/// Whether a scan found anything that was not in the index before.
pub(crate) fn news(r: &ScanReport) -> bool {
    let c = &r.counts;
    c.new + c.changed + c.deleted + c.renamed + c.hashed_files + c.containers > 0
}

/// Work out anew what takes too long to be worked out for every look at it. The caller holds the
/// database's lock. What the first page shows comes first; `begins` hears of each part.
pub(crate) fn refresh(
    db: &Path,
    changed: bool,
    stopped: &dyn Fn() -> bool,
    begins: &dyn Fn(&str),
) -> Result<(), Failure> {
    let db = Db::open(db)?;
    begins("finding out where the copies are");
    whereabouts::refresh(&db, changed, stopped)?;
    begins("counting what is there more than once");
    figures::refresh(&db, changed, stopped)?;
    begins("comparing songs, videos, pictures and documents");
    alike::refresh(&db, changed, stopped)?;
    begins("looking for siblings");
    Ok(siblings::refresh(&db, changed, stopped)?)
}

/// How a scan of `req` opens archives, for whoever reads the files later than it did.
pub(crate) fn opening(req: &ScanRequest) -> Result<ScanOptions, Failure> {
    Ok(options(req, req.path.clone(), rules_of(req)?))
}

/// The rules a request asks for, or why they cannot be used.
pub(crate) fn rules_of(req: &ScanRequest) -> Result<Rules, Failure> {
    let rules: Rules = load_rules(&req.rules)?;
    let bad = |e| Failure::new(FailureKind::BadRequest, format!("{e:#}"));
    rules.with_excludes(&req.exclude).map_err(bad)
}

fn load_rules(choice: &RulesChoice) -> Result<Rules, Failure> {
    match choice {
        RulesChoice::Builtin => Ok(Rules::builtin()),
        RulesChoice::Level(level) => Ok(Rules::uniform(*level)),
        RulesChoice::File(path) => {
            // The user's own rules file, named by them; not something found by a scan.
            #[allow(clippy::disallowed_methods)]
            let text = std::fs::read_to_string(path)
                .map_err(|e| Failure::from_io(&e, &format!("rules file {}", path.display())))?;
            Rules::from_toml(&text).map_err(|e| {
                Failure::new(
                    FailureKind::BadRequest,
                    format!("{}: {e:#}", path.display()),
                )
            })
        }
    }
}

// The database and its WAL files, which a scan must never index.
fn db_files(db: &Path) -> Vec<PathBuf> {
    let Ok(db) = platform::canonical(db) else {
        return Vec::new();
    };
    ["", "-wal", "-shm", WorkLock::SUFFIX, WorkLock::JOURNAL]
        .iter()
        .map(|suffix| {
            let mut name = db.clone().into_os_string();
            name.push(suffix);
            PathBuf::from(name)
        })
        .collect()
}

// A root that is not there: deleted, on a drive that is away, or never known (`None`).
fn scan_missing(req: &ScanRequest, rules: Rules) -> Result<Option<ScanReport>, Failure> {
    if !req.db.exists() {
        return Ok(None);
    }
    let mut db = Db::open(&req.db)?;
    if let Some(v) = volumes::absent_volume_of(&db, &req.path)? {
        let label = v.label.map(|l| format!(" \"{l}\"")).unwrap_or_default();
        return Err(Failure::new(
            FailureKind::NotFound,
            format!(
                "scan root {}: volume {}{label} is {}; its entries were left as they are",
                req.path.display(),
                v.volume_id,
                v.state.as_str()
            ),
        ));
    }
    let opts = options(req, req.path.clone(), rules);
    Ok(scan::end_deleted_root(&mut db, &opts)?)
}

// This program, started again as its own confined helper, or the command beside it.
fn helper() -> Option<Launch> {
    // Without a path to start, starting it fails and archives stay closed: never `None`.
    Some(Launch::new(crate::helper::program()))
}

// A folder beside the database for temporary copies of archives inside archives.
fn scratch_dir(db: &Path) -> Option<PathBuf> {
    let dir = platform::canonical(db)
        .ok()?
        .parent()?
        .join("nasdedup-scratch");
    // The agent's own folder, never under a scan root it walks.
    #[allow(clippy::disallowed_methods)]
    let made = std::fs::create_dir_all(&dir);
    made.ok().map(|()| dir)
}

// The same files as the tree that is scanned may show them: in a container the data folder can also
// be part of a share.
fn also_known_as(root: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let Ok(here) = platform::volume_info(root) else {
        return Vec::new();
    };
    let other = |file: &PathBuf| {
        // A folder may itself be what is mounted.
        let at = if file.is_dir() { file } else { file.parent()? };
        let there = platform::volume_info(at).ok()?;
        here.name_here(&there, file)
    };
    files.iter().filter_map(other).collect()
}

fn options(req: &ScanRequest, root: PathBuf, rules: Rules) -> ScanOptions {
    let mut opts = ScanOptions::new(root, rules);
    opts.agent_version = req.agent_version.clone();
    opts.threads = req.threads;
    // This job's thread ends with the scan, so nothing else is slowed down.
    opts.low_priority = !req.full_speed;
    opts.volume_id = req.volume_id.clone();
    opts.verify = req.verify;
    opts.quick = req.quick;
    opts.sync_marks = req.marks;
    opts.skip_paths = db_files(&req.db);
    opts.handlers = nasdedup_handlers::registry(opts.rules.externals());
    opts.helper = helper();
    let scratch = scratch_dir(&req.db);
    opts.skip_paths.extend(scratch.clone());
    opts.skip_paths.extend(own_folders(req));
    opts.scratch_dir = scratch;
    let others = also_known_as(&opts.root, &opts.skip_paths);
    opts.skip_paths.extend(others);
    opts
}

fn own_folders(req: &ScanRequest) -> Vec<PathBuf> {
    let own = req.own_folders.iter();
    own.filter_map(|f| platform::canonical(f).ok()).collect()
}

/// The folders directly inside `req.path` a scan could be made of, but for what is ours or the
/// system's.
pub(crate) fn folders_in(req: &ScanRequest) -> Result<Vec<PathBuf>, Failure> {
    let what = format!("listing {}", req.path.display());
    let failed = |e: std::io::Error| Failure::from_io(&e, &what);
    let root = platform::canonical(&req.path).map_err(failed)?;
    let mut own = own_folders(req);
    own.extend(also_known_as(&root, &own));
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        // Links are never followed; `@` and `#` are how a Synology names what is its own.
        let system = entry.file_name().to_string_lossy().starts_with(['@', '#']);
        let path = entry.path();
        if entry.file_type().map_err(failed)?.is_dir() && !system && !own.contains(&path) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Those of [`folders_in`] that are to be scanned, each on its own, and what became of those
/// that were recorded there and no longer are to be: gone, or left out now.
pub(crate) fn shares(req: &ScanRequest) -> Result<(Vec<PathBuf>, Vec<ScanReport>), Failure> {
    let rules = rules_of(req)?;
    let what = format!("listing {}", req.path.display());
    let failed = |e: std::io::Error| Failure::from_io(&e, &what);
    let root = platform::canonical(&req.path).map_err(failed)?;
    let mut found = folders_in(req)?;
    found.retain(|path| !rules.is_excluded(&platform::slashed(path)));
    let mut ended = Vec::new();
    if req.db.exists() {
        let mut db = Db::open(&req.db)?;
        let volume = options(req, root.clone(), rules.clone());
        for name in scan::known_folders_in(&db, &volume)? {
            let path = root.join(platform::name_from_text(&name));
            if found.contains(&path) {
                continue;
            }
            let there = path.symlink_metadata().is_ok();
            let opts = options(req, path, rules.clone());
            let end = if there {
                scan::end_excluded_root
            } else {
                scan::end_deleted_root
            };
            ended.extend(end(&mut db, &opts)?);
        }
    }
    Ok((found, ended))
}

/// Scan one folder. The caller holds the database's lock.
pub(crate) fn scan_folder(
    req: &ScanRequest,
    monitor: &dyn ScanMonitor,
) -> Result<ScanReport, Failure> {
    let rules = rules_of(req)?;

    // Fail on a bad root before touching the database: a refused scan creates none.
    let what = format!("scan root {}", req.path.display());
    let root = match platform::canonical(&req.path) {
        Ok(root) => root,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                if let Some(report) = scan_missing(req, rules)? {
                    return Ok(report);
                }
            }
            return Err(Failure::from_io(&e, &what));
        }
    };
    if !root.is_dir() {
        return Err(Failure::new(
            FailureKind::BadRequest,
            format!("scan root {} is not a directory", root.display()),
        ));
    }

    let mut db = Db::open(&req.db)?;
    let mut ended = 0;
    if req.marks == SyncMarks::LeaveOut {
        ended = end_left_out(&mut db, req, &root, &rules)?;
    }
    let opts = options(req, root, rules);

    log::info!("scanning {} into {}", opts.root.display(), req.db.display());
    let done = run_scan_monitored(&mut db, &opts, monitor);
    let mut report = done.map_err(|e| Failure::from(e.context("scan failed")))?;
    report.counts.deleted += ended;
    Ok(report)
}

// What was recorded of a folder that is left out now, where this scan does not come by it.
fn end_left_out(
    db: &mut Db,
    req: &ScanRequest,
    root: &Path,
    rules: &Rules,
) -> Result<u64, Failure> {
    let mut ended = 0;
    for path in req.exclude.iter().map(Path::new) {
        if path.is_absolute() && !path.starts_with(root) && !root.starts_with(path) {
            let opts = options(req, path.to_path_buf(), rules.clone());
            let report = scan::end_excluded_root(db, &opts)?;
            ended += report.map_or(0, |r| r.counts.deleted);
        }
    }
    Ok(ended)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoNotify;
    use std::time::{Duration, Instant};

    fn request(tmp: &Path) -> ScanRequest {
        ScanRequest {
            path: tmp.join("tree"),
            db: tmp.join("agent.db"),
            rules: RulesChoice::Level(2),
            exclude: Vec::new(),
            own_folders: Vec::new(),
            marks: SyncMarks::Label,
            verify: Verify::None,
            threads: 1,
            full_speed: false,
            quick: false,
            volume_id: None,
            agent_version: "test".into(),
        }
    }

    fn wait(c: &mut ScanController) -> ScanEffect {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(e) = c.tick().pop() {
                return e;
            }
            assert!(Instant::now() < deadline, "the scan never ended");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // Milestone 2, controller layer: a scan is driven by actions and effects, with no shell.
    #[test]
    fn a_scan_runs_from_an_action_to_a_report() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("tree")).unwrap();
        std::fs::write(tmp.path().join("tree/a.txt"), b"alpha").unwrap();
        let mut c = ScanController::new(Arc::new(NoNotify));
        assert!(c
            .apply(ScanAction::Start(Box::new(request(tmp.path()))))
            .is_empty());
        let again = c.apply(ScanAction::Start(Box::new(request(tmp.path()))));
        assert!(matches!(again[..], [ScanEffect::AlreadyRunning]));
        match wait(&mut c) {
            Finished(report) => {
                assert!(report.completed);
                assert_eq!(report.counts.hashed_files, 1);
            }
            other => panic!("{other:?}"),
        }
        assert!(c.progress().is_none(), "nothing runs any more");
    }

    #[test]
    fn a_scan_gives_way_unless_full_speed_is_asked_for() {
        let mut req = request(Path::new("."));
        let low = |req: &ScanRequest| options(req, "tree".into(), Rules::builtin()).low_priority;
        assert!(low(&req));
        req.full_speed = true;
        assert!(!low(&req));
    }

    #[test]
    fn a_bad_request_is_a_failure_with_its_kind_and_makes_no_database() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = ScanController::new(Arc::new(NoNotify));
        c.apply(ScanAction::Start(Box::new(request(tmp.path()))));
        match wait(&mut c) {
            Failed(f) => assert_eq!(f.kind, FailureKind::NotFound),
            other => panic!("{other:?}"),
        }
        std::fs::write(tmp.path().join("tree"), b"a file").unwrap();
        c.apply(ScanAction::Start(Box::new(request(tmp.path()))));
        match wait(&mut c) {
            Failed(f) => assert_eq!(f.kind, FailureKind::BadRequest),
            other => panic!("{other:?}"),
        }
        assert!(!tmp.path().join("agent.db").exists());
    }

    // Milestone 2, external drives: an absent one is "not connected" and keeps its entries.
    #[test]
    fn a_root_on_an_absent_volume_says_so_and_touches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("tree")).unwrap();
        std::fs::write(tmp.path().join("tree/a.txt"), b"alpha").unwrap();
        let mut c = ScanController::new(Arc::new(NoNotify));
        c.apply(ScanAction::Start(Box::new(request(tmp.path()))));
        assert!(matches!(wait(&mut c), Finished(_)));

        // Stand in for a pulled drive: its mount point and its ID are both gone.
        let drive = platform::canonical(tmp.path()).unwrap().join("drive");
        let db = Db::open(&tmp.path().join("agent.db")).unwrap();
        db.conn
            .execute(
                "UPDATE volumes SET detected_id = 'ntfs:0000000000000001', mount_point = ?1",
                [platform::slashed(&drive)],
            )
            .unwrap();
        let mut req = request(tmp.path());
        req.path = drive.join("photos");
        c.apply(ScanAction::Start(Box::new(req)));
        match wait(&mut c) {
            Failed(f) => {
                assert_eq!(f.kind, FailureKind::NotFound);
                assert!(f.message.contains("is not connected"), "{}", f.message);
            }
            other => panic!("{other:?}"),
        }
        let (ended, scans): (i64, i64) = db
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM entries WHERE deleted_in_scan IS NOT NULL),
                        (SELECT COUNT(*) FROM scans)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((ended, scans), (0, 1));
    }
}
