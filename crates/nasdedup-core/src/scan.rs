//! The scanner: walks one tree at the level its rules give each path and
//! records what it finds, as a delta against what the database already holds.
//!
//! How a delta scan decides (docs/BRIEF.md § Scanning):
//!
//! - A file whose size, mtime, ctime and file ID all match its stored row is
//!   unchanged and keeps its hash. Nothing is read.
//! - A new path whose file ID, size and mtime match a stored file reuses that
//!   file's hash: it is a rename when the old path is gone, a hard link when
//!   it is not.
//! - Anything else is new or changed and is hashed (level 2) or recorded from
//!   metadata (level 1). A changed file ends its old row and starts a new one,
//!   unless the content turns out to be identical, in which case the row is
//!   updated in place.
//! - A path that is gone has `deleted_in_scan` set. Rows are never deleted.
//! - A folder that could not be listed, or whose listing broke part-way, is
//!   marked incomplete and nothing beneath it is marked deleted.
//!
//! Each directory is listed, hashed (in parallel across its files) and then
//! written in one transaction, so an interrupted scan loses at most the
//! directory in flight and the next scan picks up without re-hashing. A caller
//! stops a scan the same way, through [`ScanMonitor`].
//!
//! Paths are stored relative to the volume, not to the mount: where only part of a
//! volume is mounted (a Btrfs subvolume, a bind mount), `VolumeInfo::prefix` says
//! which part, so two shares of one volume never look like the same folder.
//!
//! Before anything is ended in a folder, the folder must still be on the volume the
//! scan started on: a drive pulled mid-scan leaves an empty mount point behind,
//! which is not a folder whose files were deleted. A rollup, too, only replaces what
//! is recorded when the folder could be listed.
//!
//! FAT and exFAT keep no file IDs (`VolumeInfo::keeps_file_ids`), so there a renamed
//! file is hashed again: an ID made up at each mount may be another file's.
//!
//! A folder a cloud service syncs is labelled with the service (`dirs.sync_provider`),
//! whether or not its files are placeholders. So is one with a sync program's mark in it,
//! or it is left out, as [`SyncMarks`] says: then what is recorded there ends as excluded.
//!
//! Rescanning a folder that is itself gone ends its rows ([`end_deleted_root`]),
//! provided the folder above it can be read and shows that it is gone.
//!
//! Level 3 files are hashed like level 2 ones and then opened (`contents.rs`), after
//! their folder is written: a listing belongs to the content, so a scan cut short
//! in between finds it missing and makes it next time.
//!
//! Level 0 folders are rolled up to a byte and file count and their contents
//! are not recorded. Without handlers, level 3 is treated as 2.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use rusqlite::{params, Connection};
use serde::Serialize;

use crate::db::Db;
use crate::handler::Registry;
use crate::hash::{self, HashResult};
use crate::helper::{Helpers, Launch};
use crate::opener::{Candidate, Opened, Opener};
use crate::platform::{self, FileMeta, Kind, SyncRoot, VolumeInfo};
use crate::rules::Rules;
use crate::store::{self, DirState, Dirs, NewEntry, Rollup, Row};
use crate::volumes::{self, Sighting};
use crate::{flags, space};

/// How many unreadable paths a report carries; the database always has them all.
const REPORT_ERROR_CAP: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verify {
    #[default]
    None,
    /// Re-hash roughly this percentage of unchanged hashed files.
    Sample(u8),
    All,
}

/// What a sync program's mark in a folder means to a scan (`platform::marked`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SyncMarks {
    /// Nothing: on a hub these are the originals.
    #[default]
    Ignore,
    /// The folder is labelled, and scanned like any other.
    Label,
    /// Nothing in it is recorded.
    LeaveOut,
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub rules: Rules,
    pub verify: Verify,
    /// Hashing threads; 0 picks a default that is gentle on the machine.
    pub threads: usize,
    /// Lower the CPU and disk priority of the hashing threads and of the calling thread,
    /// for good: set it only when the scan has a thread of its own.
    pub low_priority: bool,
    /// Overrides the detected volume ID, for mounts whose device cannot be seen (containers).
    pub volume_id: Option<String>,
    pub agent_version: String,
    /// Canonical paths never walked: the agent's own database files.
    pub skip_paths: Vec<PathBuf>,
    /// Test hook: directories whose listing fails as if permission were denied.
    #[doc(hidden)]
    pub fail_dirs: Vec<PathBuf>,
    /// Test hook: directories found empty because their drive was pulled.
    #[doc(hidden)]
    pub vanished_dirs: Vec<PathBuf>,
    /// Test hook: the file system the tree claims to be on.
    #[doc(hidden)]
    pub filesystem: Option<String>,
    /// What opens level 3 files; with none, they are only hashed.
    pub handlers: Registry,
    /// Read names, sizes and dates only, whatever the rules say: no file is opened for its
    /// contents. What earlier scans hashed stays, as long as the file is unchanged.
    pub quick: bool,
    /// How to start the confined process handlers run in. `None` runs them in this one, which
    /// is for tests: a scan of real files must not.
    pub helper: Option<Launch>,
    /// A folder of the agent's own for temporary copies of archives inside archives.
    pub scratch_dir: Option<PathBuf>,
    /// The folders cloud services sync; `None` asks this machine.
    pub sync_roots: Option<Vec<SyncRoot>>,
    pub sync_marks: SyncMarks,
}

impl ScanOptions {
    pub fn new(root: impl Into<PathBuf>, rules: Rules) -> Self {
        ScanOptions {
            root: root.into(),
            rules,
            verify: Verify::None,
            threads: 0,
            low_priority: false,
            volume_id: None,
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            skip_paths: Vec::new(),
            fail_dirs: Vec::new(),
            vanished_dirs: Vec::new(),
            filesystem: None,
            handlers: Registry::default(),
            quick: false,
            helper: None,
            scratch_dir: None,
            sync_roots: None,
            sync_marks: SyncMarks::Ignore,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub dirs: u64,
    pub files: u64,
    /// Bytes of every file seen at level 1 and up.
    pub bytes_logical: u64,
    /// The same, counting each set of hard links once.
    pub bytes_unique: u64,
    /// Bytes on disk of everything seen, folders and rollups included, hard links once.
    /// This is what `du` adds up.
    pub bytes_allocated: u64,
    pub new: u64,
    pub changed: u64,
    pub unchanged: u64,
    /// Metadata changed but a re-hash showed the same content.
    pub touched: u64,
    pub renamed: u64,
    pub hardlinks: u64,
    pub deleted: u64,
    pub hashed_files: u64,
    pub hashed_bytes: u64,
    pub verified: u64,
    pub verify_mismatches: u64,
    pub symlinks: u64,
    pub placeholders: u64,
    /// Archives opened, and what was listed in them. Copies of a listed one are not reopened.
    pub containers: u64,
    pub members: u64,
    /// Archives listed only in part: damaged, not supported, or past a limit.
    pub containers_incomplete: u64,
    pub rollup_dirs: u64,
    pub rollup_files: u64,
    /// Each set of hard links once.
    pub rollup_bytes: u64,
    pub incomplete_dirs: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ScanError {
    pub path: String,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub scan_id: i64,
    pub machine_id: String,
    pub volume_id: String,
    /// False when no volume ID was found and a machine-scoped stand-in was used.
    pub volume_identified: bool,
    pub mount_root: String,
    pub root: String,
    pub rules_version: String,
    pub status: String,
    pub completed: bool,
    pub counts: Counts,
    pub errors: Vec<ScanError>,
    pub errors_truncated: bool,
    pub notes: Vec<String>,
    /// The synced folders this scan met, and who syncs them.
    pub sync_roots: Vec<SyncRoot>,
    pub elapsed_ms: u64,
}

/// How a caller watches a running scan and stops it. Called from the scan's threads.
pub trait ScanMonitor: Sync {
    /// True once the scan should stop; the folder in flight is dropped, not half written.
    fn cancelled(&self) -> bool {
        false
    }
    /// True once no further file should be begun. Only a comparison asks: one that ends for the
    /// day finishes the files it is reading, or the largest would never be done.
    fn enough(&self) -> bool {
        false
    }
    /// Called before each folder is walked.
    fn progress(&self, _folder: &str, _counts: &Counts) {}
}

struct NoMonitor;
impl ScanMonitor for NoMonitor {}

/// Unwinds the walk when the monitor asks it to stop; never leaves this module.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the scan was cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A file being read for a scan that may be cancelled part-way through it.
struct Watched<'a> {
    file: std::fs::File,
    monitor: &'a dyn ScanMonitor,
}

impl Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.monitor.cancelled() {
            return Err(std::io::Error::other(Cancelled));
        }
        self.file.read(buf)
    }
}

/// Threads that read files: `threads` of them, or for 0 as many as there are CPUs, at most 4.
pub(crate) fn hashing_pool(threads: usize, low_priority: bool) -> Result<rayon::ThreadPool> {
    let cpus = || std::thread::available_parallelism().map_or(2, |n| n.get());
    let threads = if threads > 0 { threads } else { cpus().min(4) };
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("nasdedup-hash-{i}"))
        .start_handler(move |_| {
            if low_priority {
                lower_priority();
            }
        })
        .build()
        .context("starting the hashing threads")
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Scan `opts.root` into `db`. Fails only when the scan could not run at all;
/// unreadable paths are counted and listed in the report.
pub fn run_scan(db: &mut Db, opts: &ScanOptions) -> Result<ScanReport> {
    run_scan_monitored(db, opts, &NoMonitor)
}

/// [`run_scan`] with progress and cancel. A cancelled scan is a report whose status is
/// `interrupted`: what it had written stays, and the next scan picks up from there.
pub fn run_scan_monitored(
    db: &mut Db,
    opts: &ScanOptions,
    monitor: &dyn ScanMonitor,
) -> Result<ScanReport> {
    let started = Instant::now();
    let root = platform::canonical(&opts.root)
        .with_context(|| format!("scan root {}", opts.root.display()))?;
    let root_meta = platform::stat(&root)?;
    if root_meta.kind != Kind::Dir {
        bail!("scan root {} is not a directory", root.display());
    }
    let mut vol = platform::volume_info(&root)?;
    if opts.filesystem.is_some() {
        vol.filesystem.clone_from(&opts.filesystem);
    }
    let machine_id = db.machine_id(&opts.agent_version)?;
    let (volume_id, volume_identified) = volume_id_for(opts, &vol, &machine_id);
    let mut notes = Vec::new();
    if !volume_identified {
        notes.push(
            "no volume ID found for this mount; using a machine-scoped ID (pass --volume-id to set one)"
                .to_string(),
        );
    }
    let rel_root = vol.relative(&root);
    let conn = &mut db.conn;
    let scan_id = open_scan(
        conn,
        opts,
        &rel_root,
        &Sighting {
            volume_id: &volume_id,
            identified: volume_identified,
            info: &vol,
            machine_id: &machine_id,
            scan: None,
            at: now_secs(),
        },
    )?;

    if opts.low_priority {
        lower_priority();
    }
    let pool = hashing_pool(opts.threads, opts.low_priority)?;

    let tag_ids = store::tag_ids(conn, opts.rules.tags())?;
    let tagging = !tag_ids.is_empty() || store::any_tagged(conn)?;
    let mut walker = Walker {
        opts,
        monitor,
        scan: scan_id,
        volume_id: volume_id.clone(),
        vol: vol.clone(),
        sync_roots: opts.sync_roots.clone().unwrap_or_else(platform::sync_roots),
        synced: Vec::new(),
        tag_ids,
        tagging,
        owners: HashSet::new(),
        root_dev: root_meta.dev,
        dirs: Dirs::new(&volume_id),
        counts: Counts::default(),
        errors: Vec::new(),
        pending_errors: Vec::new(),
        seen_links: HashSet::new(),
        level3_clamped: false,
        helpers: opts
            .helper
            .clone()
            .map(|launch| Helpers::new(launch, opts.rules.limits(), opts.scratch_dir.clone())),
        expanded: AtomicU64::new(0),
        seen_archives: Mutex::default(),
        pool,
    };
    let mut outcome = walker.walk(conn, &root, &rel_root, &root_meta);

    let (status, completed) = match &outcome {
        Ok(()) => ("completed", true),
        Err(e) if e.is::<Cancelled>() => ("interrupted", false),
        Err(_) => ("failed", false),
    };
    if status == "interrupted" {
        walker.flush_errors(conn)?;
        outcome = Ok(());
    }
    if walker.level3_clamped {
        notes.push(
            "level 3 rules were scanned at level 2: no handlers are built into this program".into(),
        );
    }
    if let Some(helpers) = &walker.helpers {
        notes.extend(helpers.notes());
    }
    close_scan(conn, scan_id, status, completed, &walker.counts)?;
    outcome?;
    for owner in &walker.owners {
        if let Some(name) = platform::account_name(owner) {
            store::set_owner_name(conn, &machine_id, owner, &name)?;
        }
    }
    if completed {
        let rules = &opts.rules;
        space::record(
            conn,
            scan_id,
            &volume_id,
            &vol,
            &root,
            rules,
            &walker.counts,
        )?;
        flags::record(conn, scan_id, &volume_id, vol.capacity, &rules.expansion())?;
    }

    let errors_truncated = walker.counts.errors as usize > walker.errors.len();
    Ok(ScanReport {
        scan_id,
        machine_id,
        volume_id,
        volume_identified,
        mount_root: platform::slashed(&vol.mount_root),
        root: platform::slashed(&root),
        rules_version: opts.rules.version().to_string(),
        status: status.to_string(),
        completed,
        counts: walker.counts,
        errors: walker.errors,
        errors_truncated,
        notes,
        sync_roots: walker.synced,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

// The ID to file this volume under, and whether it is the volume's own.
fn volume_id_for(opts: &ScanOptions, vol: &VolumeInfo, machine_id: &str) -> (String, bool) {
    match opts.volume_id.clone().or_else(|| vol.volume_id.clone()) {
        Some(id) => (id, true),
        None => {
            let mount = platform::slashed(&vol.mount_root);
            (format!("unidentified:{machine_id}:{mount}"), false)
        }
    }
}

// Start a scan's row, and settle what an earlier scan that never ended left behind.
fn open_scan(
    conn: &Connection,
    opts: &ScanOptions,
    rel_root: &str,
    seen: &Sighting<'_>,
) -> Result<i64> {
    volumes::check_same_volume(conn, seen.volume_id, seen.info)?;
    conn.execute(
        "INSERT INTO rules (version, body, created_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (version) DO NOTHING",
        params![opts.rules.version(), opts.rules.text(), seen.at],
    )?;
    let rules_id: i64 = conn.query_row(
        "SELECT rules_id FROM rules WHERE version = ?1",
        params![opts.rules.version()],
        |r| r.get(0),
    )?;
    // A scan still 'running' here was cut short; its committed directories stay valid.
    conn.execute(
        "UPDATE scans SET status = 'interrupted', ended_at = ?1 WHERE status = 'running'",
        params![seen.at],
    )?;
    let verify = match opts.verify {
        Verify::None => None,
        Verify::Sample(p) => Some(format!("sample:{p}")),
        Verify::All => Some("all".to_string()),
    };
    conn.execute(
        "INSERT INTO scans (machine_id, volume_id, root_path, started_at, rules_id, status, verify)
         VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
        params![
            seen.machine_id,
            seen.volume_id,
            rel_root,
            seen.at,
            rules_id,
            verify
        ],
    )?;
    let scan_id = conn.last_insert_rowid();
    volumes::record(
        conn,
        &Sighting {
            scan: Some(scan_id),
            ..*seen
        },
    )?;
    Ok(scan_id)
}

fn close_scan(
    conn: &Connection,
    scan_id: i64,
    status: &str,
    completed: bool,
    counts: &Counts,
) -> Result<()> {
    conn.execute(
        "UPDATE scans SET ended_at = ?2, status = ?3, completed = ?4, error_count = ?5, stats = ?6
         WHERE scan_id = ?1",
        params![
            scan_id,
            now_secs(),
            status,
            completed,
            counts.errors as i64,
            serde_json::to_string(counts)?
        ],
    )?;
    Ok(())
}

// Whether nothing is at `path` any more, as far as a readable folder above it can show.
fn is_gone(path: &Path) -> Option<PathBuf> {
    let gone = |p: &Path| {
        std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    if !gone(path) {
        return None;
    }
    // The nearest folder that is still there must be readable, or "gone" proves nothing.
    let missing = path.ancestors().take_while(|p| gone(p)).last()?;
    let above = platform::canonical(missing.parent()?).ok()?;
    let name = missing.file_name()?;
    for entry in std::fs::read_dir(&above).ok()? {
        if entry.ok()?.file_name() == name {
            return None;
        }
    }
    Some(above.join(path.strip_prefix(missing.parent()?).ok()?))
}

/// Rescan a folder that has been deleted: end its row and everything under it, as a scan
/// of its parent would. `None` when it is not known to be gone or was never in the index.
pub fn end_deleted_root(db: &mut Db, opts: &ScanOptions) -> Result<Option<ScanReport>> {
    let root = std::path::absolute(&opts.root)?;
    let Some(root) = is_gone(&root) else {
        return Ok(None);
    };
    let note = "the folder is gone; everything recorded under it is marked deleted";
    end_root(db, opts, &root, "deleted", note)
}

/// End what is recorded of a folder that is there but no longer to be scanned, as a scan of its
/// parent would. `None` when nothing is recorded of it.
pub fn end_excluded_root(db: &mut Db, opts: &ScanOptions) -> Result<Option<ScanReport>> {
    let root = std::path::absolute(&opts.root)?;
    let note = "the folder is left out now; nothing in it was changed";
    end_root(db, opts, &root, "excluded", note)
}

/// The names of the folders recorded directly inside `opts.root`, whether they are still there or not.
pub fn known_folders_in(db: &Db, opts: &ScanOptions) -> Result<Vec<String>> {
    let folder = platform::canonical(&opts.root)?;
    let vol = platform::volume_info(&folder)?;
    let (volume_id, _) = volume_id_for(opts, &vol, &db.machine_id(&opts.agent_version)?);
    store::live_folders_in(&db.conn, &volume_id, &vol.relative(&folder))
}

fn end_root(
    db: &mut Db,
    opts: &ScanOptions,
    root: &Path,
    reason: &str,
    note: &str,
) -> Result<Option<ScanReport>> {
    let started = Instant::now();
    let above = root.ancestors().skip(1).find(|p| p.is_dir());
    let Some(above) = above else {
        return Ok(None);
    };
    let vol = platform::volume_info(above)?;
    let machine_id = db.machine_id(&opts.agent_version)?;
    let (volume_id, volume_identified) = volume_id_for(opts, &vol, &machine_id);
    let rel_root = vol.relative(root);
    let (parent, name) = rel_root.rsplit_once('/').unwrap_or(("", &rel_root));
    let conn = &mut db.conn;
    let Some(row) = store::live_entry_at(conn, &volume_id, parent, name)? else {
        return Ok(None);
    };
    let scan_id = open_scan(
        conn,
        opts,
        &rel_root,
        &Sighting {
            volume_id: &volume_id,
            identified: volume_identified,
            info: &vol,
            machine_id: &machine_id,
            scan: None,
            at: now_secs(),
        },
    )?;
    let tx = conn.transaction()?;
    let counts = Counts {
        deleted: end_row(&tx, &volume_id, scan_id, &row, &rel_root, reason)?,
        ..Counts::default()
    };
    close_scan(&tx, scan_id, "completed", true, &counts)?;
    tx.commit()?;
    Ok(Some(ScanReport {
        scan_id,
        machine_id,
        volume_id,
        volume_identified,
        mount_root: platform::slashed(&vol.mount_root),
        root: platform::slashed(root),
        rules_version: opts.rules.version().to_string(),
        status: "completed".into(),
        completed: true,
        counts,
        errors: Vec::new(),
        errors_truncated: false,
        notes: vec![note.into()],
        sync_roots: Vec::new(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

// A scan at normal priority is better than none, so a refusal is only logged.
fn lower_priority() {
    if let Err(e) = platform::lower_thread_priority() {
        log::debug!("scanning at normal priority: {e}");
    }
}

struct DirTask {
    abs: PathBuf,
    rel: String,
    entry_id: i64,
    level: u8,
}

// End a row and, for a directory, everything recorded beneath it. Returns rows ended.
fn end_row(
    conn: &Connection,
    volume_id: &str,
    scan: i64,
    row: &Row,
    rel: &str,
    reason: &str,
) -> Result<u64> {
    // Already ended by this scan (a rename settled earlier): leave its reason alone.
    if !store::end_entry(conn, row.entry_id, scan, reason)? {
        return Ok(0);
    }
    let mut ended = 1;
    if row.kind == "dir" {
        ended += store::end_subtree(conn, volume_id, rel, scan, reason, row.entry_id)? as u64;
    }
    Ok(ended)
}

/// What to do with one file, decided from metadata alone.
enum Plan {
    Unchanged(Row),
    Verify(Row),
    /// Hash it; `old` is the row at this path, `fill` means only the hash was missing.
    Hash {
        old: Option<Row>,
        fill: bool,
    },
    /// Level 1: record metadata and sniff the type.
    MetaOnly {
        old: Option<Row>,
    },
    /// Same file ID, size and mtime as `from`: a rename or a hard link.
    Reuse {
        from: Row,
    },
    Placeholder {
        old: Option<Row>,
        same: bool,
    },
}

struct FilePlan {
    name: String,
    path: PathBuf,
    slashed: String,
    meta: FileMeta,
    level: u8,
    plan: Plan,
}

/// A directory, link or special file: written from metadata alone.
type Simple = (
    String,
    FileMeta,
    Option<&'static str>,
    Option<(PathBuf, u8)>,
);

enum Job {
    Hash,
    Sniff,
}

enum Outcome {
    None,
    Hash(Result<HashResult, String>),
    Sniff(Result<Option<String>, String>),
}

struct Walker<'a> {
    opts: &'a ScanOptions,
    monitor: &'a dyn ScanMonitor,
    scan: i64,
    volume_id: String,
    vol: VolumeInfo,
    sync_roots: Vec<SyncRoot>,
    synced: Vec<SyncRoot>,
    /// The rules' tags as stored; `tagging` is false when no entry has or gets one.
    tag_ids: Vec<i64>,
    tagging: bool,
    /// Every owner ID seen, to be named once at the end.
    owners: HashSet<String>,
    root_dev: Option<u64>,
    dirs: Dirs,
    counts: Counts,
    errors: Vec<ScanError>,
    pending_errors: Vec<ScanError>,
    seen_links: HashSet<String>,
    level3_clamped: bool,
    helpers: Option<Helpers>,
    /// Bytes decompressed so far.
    expanded: AtomicU64,
    /// Size and checksum of the first block of the archives listed while they were hashed.
    seen_archives: Mutex<HashSet<(u64, u32)>>,
    pool: rayon::ThreadPool,
}

fn child_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

pub(crate) fn new_entry<'e>(
    volume_id: &'e str,
    scan: i64,
    dir_id: i64,
    name: &'e str,
    meta: &'e FileMeta,
    level: u8,
) -> NewEntry<'e> {
    NewEntry {
        volume_id,
        dir_id,
        name,
        kind: meta.kind.as_str(),
        size: if meta.kind == Kind::File {
            meta.size
        } else {
            0
        },
        allocated: meta.allocated,
        mtime_ns: Some(meta.mtime_ns),
        ctime_ns: meta.ctime_ns,
        created_ns: meta.created_ns,
        file_id: meta.file_id.as_deref(),
        nlink: meta.nlink,
        owner: meta.owner.as_deref(),
        scan_level: level,
        scan,
        ..NewEntry::default()
    }
}

/// The level the rules give a folder, by way of every folder above it.
pub(crate) fn folder_level(rules: &Rules, mount_root: &Path, folder: &Path) -> u8 {
    let mut prefix = mount_root.to_path_buf();
    let mut level = rules.level_for(&platform::slashed(&prefix), None);
    if let Ok(rest) = folder.strip_prefix(mount_root) {
        for part in rest.components() {
            prefix.push(part);
            level = rules.level_for(&platform::slashed(&prefix), Some(level));
        }
    }
    level
}

/// Hash a file and make sure it did not change meanwhile. `each` sees every block.
pub(crate) fn hash_file(
    path: &Path,
    pre: &FileMeta,
    monitor: &dyn ScanMonitor,
    each: &mut dyn FnMut(&[u8]),
) -> Result<HashResult, String> {
    let file = platform::open_read(path).map_err(|e| e.to_string())?;
    let watched = Watched { file, monitor };
    let result = hash::hash_reader_with(watched, each).map_err(|e| e.to_string())?;
    let post = platform::stat(path).map_err(|e| e.to_string())?;
    if post.size != pre.size || post.mtime_ns != pre.mtime_ns || result.bytes != pre.size {
        return Err("file changed while it was being read".into());
    }
    Ok(result)
}

fn sniff_file(path: &Path) -> Result<Option<String>, String> {
    let file = platform::open_read(path).map_err(|e| e.to_string())?;
    hash::sniff_reader(file).map_err(|e| e.to_string())
}

impl Walker<'_> {
    fn error(&mut self, path: &str, kind: &str, message: impl Into<String>) {
        self.counts.errors += 1;
        self.pending_errors.push(ScanError {
            path: path.to_string(),
            kind: kind.to_string(),
            message: message.into(),
        });
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.monitor.cancelled() {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    fn flush_errors(&mut self, conn: &Connection) -> Result<()> {
        for e in self.pending_errors.drain(..) {
            store::add_error(conn, self.scan, &e.path, &e.kind, &e.message)?;
            if self.errors.len() < REPORT_ERROR_CAP {
                self.errors.push(e);
            }
        }
        Ok(())
    }

    fn entry<'e>(
        &'e self,
        dir_id: i64,
        name: &'e str,
        meta: &'e FileMeta,
        level: u8,
    ) -> NewEntry<'e> {
        new_entry(&self.volume_id, self.scan, dir_id, name, meta, level)
    }

    // The level the scan root inherits from the rules for each of its ancestors.
    fn level_of_root(&self, root: &Path) -> u8 {
        folder_level(&self.opts.rules, &self.vol.mount_root, root)
    }

    fn walk(
        &mut self,
        conn: &mut Connection,
        root: &Path,
        rel_root: &str,
        meta: &FileMeta,
    ) -> Result<()> {
        // The root's own entry lives in its parent directory; the volume root is ('', '').
        let (parent_rel, name) = match rel_root.rsplit_once('/') {
            Some((p, n)) => (p.to_string(), n.to_string()),
            None => (String::new(), rel_root.to_string()),
        };
        let level = self.level_of_root(root);
        let parent_dir = self.dirs.id(conn, &parent_rel)?;
        let entry_id = match store::live_entry(conn, parent_dir, &name)? {
            Some(row) if row.kind == "dir" => row.entry_id,
            other => {
                if let Some(row) = other {
                    store::end_entry(conn, row.entry_id, self.scan, "changed")?;
                }
                store::insert_entry(conn, &self.entry(parent_dir, &name, meta, level))?
            }
        };

        self.tally(meta);
        self.tag(conn, entry_id, &platform::slashed(root))?;
        let mut stack = vec![DirTask {
            abs: root.to_path_buf(),
            rel: rel_root.to_string(),
            entry_id,
            level,
        }];
        while let Some(task) = stack.pop() {
            self.check_cancelled()?;
            self.monitor
                .progress(&platform::slashed(&task.abs), &self.counts);
            let subdirs = if task.level == 0 {
                self.rollup_dir(conn, &task)?;
                Vec::new()
            } else {
                self.scan_dir(conn, &task)?
            };
            stack.extend(subdirs);
        }
        Ok(())
    }

    fn is_skipped(&self, path: &Path, slashed: &str) -> bool {
        self.opts.rules.is_excluded(slashed) || self.opts.skip_paths.iter().any(|p| p == path)
    }

    fn read_dir(&self, dir: &Path) -> std::io::Result<std::fs::ReadDir> {
        if self.opts.fail_dirs.iter().any(|p| p == dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "permission denied (injected)",
            ));
        }
        std::fs::read_dir(dir)
    }

    /// Metadata as this volume can be trusted with it.
    fn stat(&self, path: &Path) -> std::io::Result<FileMeta> {
        let mut meta = platform::stat(path)?;
        if !self.vol.keeps_file_ids() {
            meta.file_id = None;
        }
        Ok(meta)
    }

    fn volume_gone(&mut self, folder: &str) {
        self.error(
            folder,
            "volume",
            "the volume was disconnected during the scan",
        );
    }

    /// Whether a folder is still on the volume this scan started on.
    fn volume_present(&self, dir: &Path) -> bool {
        !self.opts.vanished_dirs.iter().any(|p| p == dir)
            && platform::stat(dir).is_ok_and(|m| m.dev == self.root_dev)
    }

    // Record which service syncs this folder, or that none does any more.
    fn label_sync(&mut self, conn: &Connection, task: &DirTask) -> Result<()> {
        let path = platform::slashed(&task.abs);
        let root = self
            .sync_roots
            .iter()
            .filter(|r| platform::is_within(&r.path, &path))
            .max_by_key(|r| r.path.len());
        if let Some(root) = root {
            if !self.synced.contains(root) {
                self.synced.push(root.clone());
            }
            self.dirs.id(conn, &task.rel)?;
        }
        let provider = root.map(|r| r.provider.as_str());
        store::set_sync_provider(conn, &self.volume_id, &task.rel, provider)
    }

    /// Level 0: total the folder without recording what is in it.
    fn rollup_dir(&mut self, conn: &mut Connection, task: &DirTask) -> Result<()> {
        // Whether the folder itself was seen; `clean` says that everything in it was, too.
        let (mut total, mut clean, mut seen) = (Rollup::default(), true, true);
        let allocated_before = self.counts.bytes_allocated;
        let mut stack = vec![task.abs.clone()];
        while let Some(dir) = stack.pop() {
            self.check_cancelled()?;
            let listing = match self.read_dir(&dir) {
                Ok(l) => l,
                Err(e) => {
                    clean = false;
                    seen &= dir != task.abs;
                    self.error(&platform::slashed(&dir), "read-dir", e.to_string());
                    continue;
                }
            };
            for entry in listing {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        clean = false;
                        self.error(&platform::slashed(&dir), "read-dir", e.to_string());
                        continue;
                    }
                };
                let path = entry.path();
                if self.is_skipped(&path, &platform::slashed(&path)) {
                    continue;
                }
                let meta = match platform::stat(&path) {
                    Ok(m) => m,
                    Err(e) => {
                        // Held open by the system: the listing still knows its size.
                        match entry.metadata() {
                            Ok(md) if md.is_file() => {
                                total.files += 1;
                                total.bytes += md.len();
                                self.counts.bytes_allocated += md.len();
                            }
                            _ => {
                                clean = false;
                                self.error(&platform::slashed(&path), "stat", e.to_string());
                            }
                        }
                        continue;
                    }
                };
                let crosses = meta.dev.is_some() && meta.dev != self.root_dev;
                if meta.kind == Kind::Dir && crosses {
                    continue;
                }
                let first = self.tally(&meta);
                match meta.kind {
                    Kind::Dir => stack.push(path),
                    Kind::File => {
                        total.files += 1;
                        if first {
                            total.bytes += meta.size;
                        }
                    }
                    _ => {}
                }
            }
        }
        if seen && !self.volume_present(&task.abs) {
            (clean, seen) = (false, false);
            self.volume_gone(&platform::slashed(&task.abs));
        }
        total.allocated = self.counts.bytes_allocated - allocated_before;
        self.counts.rollup_dirs += 1;
        self.counts.rollup_files += total.files;
        self.counts.rollup_bytes += total.bytes;
        if !clean {
            self.counts.incomplete_dirs += 1;
        }

        let tx = conn.transaction()?;
        self.label_sync(&tx, task)?;
        if !seen {
            store::set_incomplete(&tx, task.entry_id, self.scan)?;
            self.flush_errors(&tx)?;
            return Ok(tx.commit()?);
        }
        // Anything recorded here while the folder had a higher level is superseded by the rollup.
        store::end_subtree(
            &tx,
            &self.volume_id,
            &task.rel,
            self.scan,
            "rolled-up",
            task.entry_id,
        )?;
        store::set_dir_state(
            &tx,
            task.entry_id,
            &DirState {
                scan: self.scan,
                level: 0,
                incomplete: !clean,
                rollup: Some(total),
                note: None,
            },
        )?;
        self.flush_errors(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Levels 1 and 2: list, plan, hash, then write one directory.
    fn scan_dir(&mut self, conn: &mut Connection, task: &DirTask) -> Result<Vec<DirTask>> {
        self.counts.dirs += 1;
        let dir_slashed = platform::slashed(&task.abs);
        let listing = match self.read_dir(&task.abs) {
            Ok(l) => l,
            Err(e) => {
                // Unreadable: keep every row below as it was and say so.
                self.counts.incomplete_dirs += 1;
                self.error(&dir_slashed, "read-dir", e.to_string());
                let message = e.to_string();
                let tx = conn.transaction()?;
                self.label_sync(&tx, task)?;
                store::set_dir_state(
                    &tx,
                    task.entry_id,
                    &DirState {
                        scan: self.scan,
                        level: task.level,
                        incomplete: true,
                        rollup: None,
                        note: Some(&message),
                    },
                )?;
                self.flush_errors(&tx)?;
                tx.commit()?;
                return Ok(Vec::new());
            }
        };

        let mut listing_ok = true;
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for entry in listing {
            match entry {
                Ok(e) => children.push((platform::name_to_text(&e.file_name()), e.path())),
                Err(e) => {
                    listing_ok = false;
                    self.error(&dir_slashed, "read-dir", e.to_string());
                }
            }
        }
        if self.opts.vanished_dirs.contains(&task.abs) {
            children.clear();
        }
        children.sort();
        let provider = match self.opts.sync_marks {
            SyncMarks::Ignore => None,
            _ => platform::marked(&task.abs, children.iter().map(|(name, _)| name.as_str())),
        };
        if let Some(provider) = provider {
            let known = |r: &SyncRoot| platform::is_within(&r.path, &dir_slashed);
            if !self.sync_roots.iter().any(known) {
                self.sync_roots.push(SyncRoot {
                    path: dir_slashed.clone(),
                    provider: provider.to_string(),
                });
            }
        }

        let dir_id = self.dirs.id(conn, &task.rel)?;
        let mut existing = store::live_children(conn, dir_id)?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut excluded: HashSet<String> = HashSet::new();
        if provider.is_some() && self.opts.sync_marks == SyncMarks::LeaveOut {
            excluded.extend(children.drain(..).map(|(name, _)| name));
        }
        let mut simple: Vec<Simple> = Vec::new();
        let mut files: Vec<FilePlan> = Vec::new();

        // Side by side, which a network share answers many times faster than one by one.
        let looked_at: Vec<_> = self.pool.install(|| {
            let look = |(name, path): (String, PathBuf)| {
                let slashed = platform::slashed(&path);
                let skip = self.monitor.cancelled() || self.is_skipped(&path, &slashed);
                let meta = (!skip).then(|| self.stat(&path));
                (name, path, slashed, meta)
            };
            children.into_par_iter().map(look).collect()
        });
        self.check_cancelled()?;
        for (name, path, slashed, meta) in looked_at {
            let Some(meta) = meta else {
                excluded.insert(name);
                continue;
            };
            let meta = match meta {
                Ok(m) => m,
                Err(e) => {
                    // Present but unreadable: keep its row, never call it deleted.
                    seen.insert(name);
                    self.error(&slashed, "stat", e.to_string());
                    continue;
                }
            };
            seen.insert(name.clone());
            match meta.kind {
                Kind::Dir => {
                    if meta.dev.is_some() && meta.dev != self.root_dev {
                        simple.push((name, meta, Some("mount point, not crossed"), None));
                    } else {
                        let level = self.opts.rules.level_for(&slashed, Some(task.level));
                        simple.push((name, meta, None, Some((path, level))));
                    }
                }
                Kind::Symlink => {
                    self.counts.symlinks += 1;
                    simple.push((name, meta, None, None));
                }
                Kind::Other => simple.push((name, meta, None, None)),
                Kind::File => {
                    let old = existing.remove(&name);
                    let plan = self.plan_file(conn, &slashed, &meta, task.level, old)?;
                    files.push(FilePlan {
                        level: plan.0,
                        plan: plan.1,
                        name,
                        path,
                        slashed,
                        meta,
                    });
                }
            }
        }

        let outcomes = self.run_jobs(conn, &files)?;
        // Files cut short by a cancel look like read errors; drop the folder instead.
        self.check_cancelled()?;

        let tx = conn.transaction()?;
        self.label_sync(&tx, task)?;
        let mut subdirs = Vec::new();
        let mut to_open = Vec::new();
        for (name, meta, note, descend) in &simple {
            let level = descend.as_ref().map_or(task.level, |d| d.1);
            self.tally(meta);
            let mut entry = self.entry(dir_id, name, meta, level);
            entry.note = *note;
            let entry_id = match existing.remove(name) {
                Some(row) if row.kind == entry.kind => {
                    store::update_entry(&tx, row.entry_id, &entry)?;
                    row.entry_id
                }
                other => {
                    if let Some(row) = other {
                        self.end_row(&tx, &row, &child_rel(&task.rel, name), "changed")?;
                    }
                    store::insert_entry(&tx, &entry)?
                }
            };
            self.tag(&tx, entry_id, &format!("{dir_slashed}/{name}"))?;
            if let Some((path, level)) = descend {
                subdirs.push(DirTask {
                    abs: path.clone(),
                    rel: child_rel(&task.rel, name),
                    entry_id,
                    level: *level,
                });
            }
        }

        for (file, outcome) in files.into_iter().zip(outcomes) {
            let (path, name) = (file.path.clone(), file.name.clone());
            let (slashed, meta, level) = (file.slashed.clone(), file.meta.clone(), file.level);
            let rel = child_rel(&task.rel, &name);
            let entry_id = self.apply_file(&tx, dir_id, &rel, file, outcome)?;
            if level == 3 && !meta.placeholder {
                if let Some(hash) = store::content_of(&tx, entry_id)? {
                    to_open.push(Candidate {
                        path,
                        slashed,
                        name,
                        meta,
                        hash,
                    });
                }
            }
        }

        if listing_ok && !existing.is_empty() && !self.volume_present(&task.abs) {
            listing_ok = false;
            self.volume_gone(&dir_slashed);
        }
        if listing_ok {
            // Whatever is still in `existing` was not listed: gone, or newly excluded.
            for (name, row) in existing {
                if seen.contains(&name) || row.entry_id == task.entry_id {
                    continue;
                }
                let reason = if excluded.contains(&name) {
                    "excluded"
                } else {
                    "deleted"
                };
                let ended = self.end_row(&tx, &row, &child_rel(&task.rel, &name), reason)?;
                if reason == "deleted" {
                    self.counts.deleted += ended;
                }
            }
        } else {
            self.counts.incomplete_dirs += 1;
        }
        store::set_dir_state(
            &tx,
            task.entry_id,
            &DirState {
                scan: self.scan,
                level: task.level,
                incomplete: !listing_ok,
                rollup: None,
                note: None,
            },
        )?;
        self.flush_errors(&tx)?;
        tx.commit()?;
        self.open_containers(conn, &to_open)?;
        // An archive left half read is not a completed scan, also in the last folder.
        self.check_cancelled()?;
        Ok(subdirs)
    }

    /// List what is inside the folder's level 3 files, those not listed already.
    fn open_containers(&mut self, conn: &mut Connection, files: &[Candidate]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let opener = self.opener(conn);
        let opened: Vec<Result<Opened>> = self
            .pool
            .install(|| files.par_iter().map(|f| opener.open(f)).collect());
        drop(opener);
        for (file, opened) in files.iter().zip(opened) {
            self.count_opened(&file.slashed, opened?);
        }
        self.flush_errors(conn)
    }

    fn opener<'o>(&'o self, conn: &'o mut Connection) -> Opener<'o> {
        Opener {
            registry: &self.opts.handlers,
            limits: self.opts.rules.limits(),
            scratch: self.opts.scratch_dir.as_deref(),
            monitor: self.monitor,
            scan: self.scan,
            expanded: &self.expanded,
            scratch_used: Arc::new(AtomicU64::new(0)),
            conn: Mutex::new(conn),
            claimed: Mutex::new(HashSet::new()),
            helpers: self.helpers.as_ref(),
        }
    }

    fn count_opened(&mut self, slashed: &str, opened: Opened) {
        match opened {
            Opened::Known
            | Opened::Unclaimed
            | Opened::Looked
            | Opened::Cancelled
            | Opened::NoHelper => {}
            Opened::Listed { members, complete } => {
                self.counts.containers += 1;
                self.counts.members += members;
                if !complete {
                    self.counts.containers_incomplete += 1;
                }
            }
            Opened::Unreadable(why) => self.error(slashed, "read", why),
        }
    }

    fn end_row(&self, conn: &Connection, row: &Row, rel: &str, reason: &str) -> Result<u64> {
        end_row(conn, &self.volume_id, self.scan, row, rel, reason)
    }

    /// Give a stored entry the tags its path has in the rules, and take away any others.
    fn tag(&self, conn: &Connection, entry_id: i64, slashed: &str) -> Result<()> {
        if !self.tagging {
            return Ok(());
        }
        let matching = self.opts.rules.tags_for(slashed);
        let ids: Vec<i64> = matching.into_iter().map(|i| self.tag_ids[i]).collect();
        store::set_tags(conn, entry_id, &ids)
    }

    // Count what is on disk and who owns it. False when the same file was counted before.
    fn tally(&mut self, meta: &FileMeta) -> bool {
        let first = match (&meta.file_id, meta.kind, meta.nlink) {
            (Some(id), Kind::File, Some(2..)) => self.seen_links.insert(id.clone()),
            _ => true,
        };
        if first {
            self.counts.bytes_allocated += meta.allocated.unwrap_or(meta.size);
        }
        if let Some(owner) = &meta.owner {
            if !self.owners.contains(owner) {
                self.owners.insert(owner.clone());
            }
        }
        first
    }

    fn verify_selected(&self, entry_id: i64) -> bool {
        match self.opts.verify {
            Verify::None => false,
            Verify::All => true,
            // Deterministic per entry and scan, so successive sampled scans cover different files.
            Verify::Sample(pct) => {
                let mix = (entry_id as u64)
                    .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    .wrapping_add((self.scan as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
                (mix >> 33) % 100 < pct as u64
            }
        }
    }

    fn plan_file(
        &mut self,
        conn: &Connection,
        slashed: &str,
        meta: &FileMeta,
        dir_level: u8,
        old: Option<Row>,
    ) -> Result<(u8, Plan)> {
        let wanted = self.opts.rules.level_for_file(slashed, dir_level);
        let highest = if self.opts.handlers.is_empty() { 2 } else { 3 };
        if wanted > highest {
            self.level3_clamped = true;
        }
        // A file cannot be rolled up on its own.
        let level = if self.opts.quick {
            1
        } else {
            wanted.clamp(1, highest)
        };
        let same = old.as_ref().is_some_and(|o| {
            o.kind == "file"
                && o.size == meta.size
                && o.mtime_ns == Some(meta.mtime_ns)
                && o.ctime_ns == meta.ctime_ns
                && o.file_id == meta.file_id
        });
        if meta.placeholder {
            return Ok((level, Plan::Placeholder { old, same }));
        }
        if same {
            let row = old.expect("same implies a stored row");
            let plan = if level >= 2 && row.content_hash.is_none() {
                Plan::Hash {
                    old: Some(row),
                    fill: true,
                }
            } else if row.content_hash.is_some() && self.verify_selected(row.entry_id) {
                Plan::Verify(row)
            } else {
                Plan::Unchanged(row)
            };
            return Ok((level, plan));
        }
        if old.is_none() {
            if let Some(id) = &meta.file_id {
                let from = store::find_by_file_id(
                    conn,
                    &self.volume_id,
                    id,
                    meta.size,
                    meta.mtime_ns,
                    self.scan,
                )?;
                if let Some(from) = from.filter(|f| level < 2 || f.content_hash.is_some()) {
                    // File IDs are only unique within one subvolume, so stay in the mounted part.
                    let dir = store::dir_path(conn, from.dir_id)?;
                    if self.vol.locate(&dir).is_some() {
                        return Ok((level, Plan::Reuse { from }));
                    }
                }
            }
        }
        if level >= 2 {
            Ok((level, Plan::Hash { old, fill: false }))
        } else {
            Ok((level, Plan::MetaOnly { old }))
        }
    }

    // Hash and sniff in parallel. Hard links in one folder are read once and share the result.
    // An archive that can be listed from the same read is.
    fn run_jobs(&mut self, conn: &mut Connection, files: &[FilePlan]) -> Result<Vec<Outcome>> {
        let mut jobs: Vec<(usize, Job)> = Vec::new();
        let mut leader: HashMap<&str, usize> = HashMap::new();
        let mut follows: Vec<(usize, usize)> = Vec::new();
        for (i, f) in files.iter().enumerate() {
            match &f.plan {
                Plan::Hash { .. } | Plan::Verify(_) => {
                    match f
                        .meta
                        .file_id
                        .as_deref()
                        .filter(|_| f.meta.nlink.unwrap_or(1) > 1)
                    {
                        Some(id) if leader.contains_key(id) => follows.push((i, leader[id])),
                        Some(id) => {
                            leader.insert(id, i);
                            jobs.push((i, Job::Hash));
                        }
                        None => jobs.push((i, Job::Hash)),
                    }
                }
                Plan::MetaOnly { .. } if !self.opts.quick => jobs.push((i, Job::Sniff)),
                _ => {}
            }
        }
        let monitor = self.monitor;
        let opener = self.opener(conn);
        type Done = (usize, Outcome, Option<Opened>);
        let done: Vec<Result<Done>> = self.pool.install(|| {
            jobs.par_iter()
                .map(|(i, job)| {
                    let f = &files[*i];
                    if monitor.cancelled() {
                        return Ok((*i, Outcome::None, None));
                    }
                    if matches!(job, Job::Sniff) {
                        return Ok((*i, Outcome::Sniff(sniff_file(&f.path)), None));
                    }
                    if f.level < 3 || self.listed_before(&opener, &f.plan)? {
                        let hashed = hash_file(&f.path, &f.meta, monitor, &mut |_| {});
                        return Ok((*i, Outcome::Hash(hashed), None));
                    }
                    let seen = &self.seen_archives;
                    let (hashed, opened) = opener.hash_and_open(&f.path, &f.name, &f.meta, seen)?;
                    Ok((*i, Outcome::Hash(hashed), opened))
                })
                .collect()
        });
        let mut outcomes: Vec<Outcome> = files.iter().map(|_| Outcome::None).collect();
        drop(opener);
        for done in done {
            let (i, out, opened) = done?;
            if let Some(opened) = opened {
                self.count_opened(&files[i].slashed, opened);
            }
            if let Outcome::Hash(Ok(h)) = &out {
                self.counts.hashed_files += 1;
                self.counts.hashed_bytes += h.bytes;
            }
            outcomes[i] = out;
        }
        for (i, lead) in follows {
            self.counts.hardlinks += 1;
            outcomes[i] = match &outcomes[lead] {
                Outcome::Hash(r) => Outcome::Hash(r.clone()),
                _ => Outcome::None,
            };
        }
        Ok(outcomes)
    }

    // Whether this is only a check of a file that looks unchanged and is listed. One with a new
    // time may hold anything: reading it a second time would cost more than listing it in vain.
    fn listed_before(&self, opener: &Opener<'_>, plan: &Plan) -> Result<bool> {
        let hash = match plan {
            Plan::Verify(row) => row.content_hash.as_deref(),
            _ => None,
        };
        hash.map_or(Ok(false), |hash| opener.is_listed(hash))
    }

    fn apply_file(
        &mut self,
        conn: &Connection,
        dir_id: i64,
        rel: &str,
        file: FilePlan,
        outcome: Outcome,
    ) -> Result<i64> {
        let FilePlan {
            name,
            slashed,
            meta,
            level,
            plan,
            ..
        } = file;
        self.counts.files += 1;
        self.counts.bytes_logical += meta.size;
        if self.tally(&meta) {
            self.counts.bytes_unique += meta.size;
        }

        // Split the outcome into a hash, a sniffed type and an error to note on the row.
        let (hashed, sniffed, failure) = match outcome {
            Outcome::Hash(Ok(h)) => (Some(h), None, None),
            Outcome::Hash(Err(e)) => (None, None, Some(e)),
            Outcome::Sniff(Ok(t)) => (None, t, None),
            Outcome::Sniff(Err(e)) => (None, None, Some(e)),
            Outcome::None => (None, None, None),
        };
        if let Some(message) = &failure {
            self.error(&slashed, "read", message.clone());
        }
        // A local copy, so the entry does not hold `self` borrowed across the counters below.
        let volume_id = self.volume_id.clone();
        let mut entry = new_entry(&volume_id, self.scan, dir_id, &name, &meta, level);
        entry.note = failure.as_deref();
        if let Some(h) = &hashed {
            entry.content_hash = Some(&h.sha256);
            entry.crc32 = Some(h.crc32);
            entry.detected_type = h.detected_type.as_deref();
            store::insert_content(
                conn,
                &h.sha256,
                h.bytes,
                h.detected_type.as_deref(),
                self.scan,
            )?;
        } else {
            entry.detected_type = sniffed.as_deref();
        }

        let entry_id = match plan {
            Plan::Unchanged(row) => {
                self.counts.unchanged += 1;
                store::touch(conn, row.entry_id, self.scan, level, meta.created_ns)?;
                row.entry_id
            }
            Plan::Verify(row) => {
                self.counts.unchanged += 1;
                match &hashed {
                    Some(h) if row.content_hash.as_deref() == Some(&h.sha256[..]) => {
                        self.counts.verified += 1;
                        store::touch(conn, row.entry_id, self.scan, level, meta.created_ns)?;
                        row.entry_id
                    }
                    Some(_) => {
                        // Same size, times and ID but different bytes: bit rot or a tool that hid its write.
                        self.counts.verified += 1;
                        self.counts.verify_mismatches += 1;
                        self.error(
                            &slashed,
                            "silent-change",
                            "content changed without a metadata change",
                        );
                        store::end_entry(conn, row.entry_id, self.scan, "silent-change")?;
                        store::insert_entry(conn, &entry)?
                    }
                    None => {
                        store::touch(conn, row.entry_id, self.scan, level, meta.created_ns)?;
                        row.entry_id
                    }
                }
            }
            Plan::Hash {
                old: Some(row),
                fill: true,
            } => {
                self.counts.unchanged += 1;
                if hashed.is_some() {
                    store::update_entry(conn, row.entry_id, &entry)?;
                } else {
                    store::touch(conn, row.entry_id, self.scan, level, meta.created_ns)?;
                }
                row.entry_id
            }
            Plan::Hash { old: Some(row), .. } => {
                let same_content = hashed
                    .as_ref()
                    .is_some_and(|h| row.content_hash.as_deref() == Some(&h.sha256[..]));
                if same_content {
                    self.counts.touched += 1;
                    store::update_entry(conn, row.entry_id, &entry)?;
                    row.entry_id
                } else {
                    self.counts.changed += 1;
                    self.end_row(conn, &row, rel, "changed")?;
                    store::insert_entry(conn, &entry)?
                }
            }
            Plan::MetaOnly { old: Some(row) } => {
                self.counts.changed += 1;
                self.end_row(conn, &row, rel, "changed")?;
                store::insert_entry(conn, &entry)?
            }
            Plan::Hash { old: None, .. } | Plan::MetaOnly { old: None } => {
                self.counts.new += 1;
                store::insert_entry(conn, &entry)?
            }
            Plan::Reuse { from } => {
                entry.content_hash = from.content_hash.as_deref();
                entry.crc32 = from.crc32;
                entry.detected_type = from.detected_type.as_deref();
                let id = store::insert_entry(conn, &entry)?;
                // One file under two spellings of one name, where the system ignores case.
                let respelled = from.dir_id == dir_id
                    && meta.nlink == Some(1)
                    && from.name.to_lowercase() == name.to_lowercase();
                self.settle_reuse(conn, &from, respelled)?;
                id
            }
            Plan::Placeholder { old, same } => {
                self.counts.placeholders += 1;
                match old {
                    Some(row) if same => {
                        store::touch(conn, row.entry_id, self.scan, level, meta.created_ns)?;
                        row.entry_id
                    }
                    other => {
                        if let Some(row) = other {
                            self.end_row(conn, &row, rel, "changed")?;
                        }
                        entry.note = Some("cloud placeholder, content not read");
                        store::insert_entry(conn, &entry)?
                    }
                }
            }
        };
        self.tag(conn, entry_id, &slashed)?;
        Ok(entry_id)
    }

    // After reusing `from`'s hash: a rename if its path is gone, a hard link if it is still there.
    fn settle_reuse(&mut self, conn: &Connection, from: &Row, respelled: bool) -> Result<()> {
        if from.deleted_in_scan.is_some() {
            // Its folder was walked first and called it deleted; now we know where it went.
            store::set_end_reason(conn, from.entry_id, "moved")?;
            self.counts.renamed += 1;
            self.counts.deleted = self.counts.deleted.saturating_sub(1);
            return Ok(());
        }
        let dir = store::dir_path(conn, from.dir_id)?;
        let Some(mut old_path) = self.vol.locate(&dir) else {
            return Ok(());
        };
        old_path.push(platform::name_from_text(&from.name));
        match std::fs::symlink_metadata(&old_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                store::end_entry(conn, from.entry_id, self.scan, "moved")?;
                self.counts.renamed += 1;
            }
            Ok(_) if respelled => {
                store::end_entry(conn, from.entry_id, self.scan, "moved")?;
                self.counts.renamed += 1;
            }
            Ok(_) => self.counts.hardlinks += 1,
            // Unreadable is not the same as gone; leave the old row for its own folder's walk.
            Err(_) => {}
        }
        Ok(())
    }
}
