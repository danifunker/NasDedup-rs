//! Finding copies without reading everything (docs/BRIEF.md: the reference set is far
//! larger than what a network or a night can read).
//!
//! Two files can only be the same when they have the same size, and every scan
//! records sizes. So only files that share their size with another are looked
//! at, and of those three pieces are read: the first, the middle and the last
//! 64 KiB, and of files above 100 MiB sixteen, since disk images and the like may differ in
//! one small place. Files that agree in all are **likely** the same. Small files, up to the
//! three pieces, are read whole and hashed as a scan would.
//!
//! With [`CompareOptions::confirm`], files that are likely copies are then read in full, which
//! makes it certain or shows that they differ after all. With [`CompareOptions::everything`] all
//! other files follow, so that whatever comes later can be compared for certain at once.
//!
//! [`compare_and_open`] also lists what is in the archives among the files it reads in full, and
//! looks at songs, videos and the like, from the same read where their handler allows it. So a
//! quick scan and some nights of this come to what a full scan finds. With `everything` it also
//! opens those that were read before and not opened: small files, or when it was stopped.
//!
//! The largest files come first and every batch is stored, so stopping early keeps
//! the most useful part. A file is only trusted if it is still the one the index
//! describes. Placeholders and links are never read, as in a scan.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use rayon::prelude::*;
use rusqlite::params;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::contents::{Hash, SCAN_SPENT};
use crate::db::Db;
use crate::hash::HashResult;
use crate::helper::Helpers;
use crate::opener::{Candidate, Opened, Opener};
use crate::platform::{self, FileMeta, Kind, VolumeInfo};
use crate::scan::{
    folder_level, hash_file, hashing_pool, Counts, ScanError, ScanMonitor, ScanOptions,
};
use crate::{store, volumes};

const PIECE: usize = 64 << 10;

/// Up to this size the pieces are the whole file.
const SMALL: u64 = 3 * PIECE as u64;

/// Above this size sixteen pieces are read. Changing any of this needs a migration that drops the
/// samples made before.
const LARGE: u64 = 100 << 20;
const MANY: u64 = 16;

/// Files done between two writes to the database.
const BATCH: usize = 256;

/// Fewer when they are read in full and are this large together, so that little is lost when the
/// power goes. Never so few that the threads have nothing to do.
const BATCH_BYTES: u64 = 4 << 30;
const BATCH_LEAST: usize = 4;

/// Errors named in the report; all are counted.
const ERRORS_NAMED: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct CompareOptions {
    /// Read likely copies in full.
    pub confirm: bool,
    /// And then every file that has no SHA-256 yet.
    pub everything: bool,
    /// Leave files smaller than this alone.
    pub min_size: u64,
    /// Reading threads; 0 for the default.
    pub threads: usize,
    pub low_priority: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CompareReport {
    /// False when it was stopped early. What was done is kept.
    pub completed: bool,
    /// Files that share their size with another and had not been looked at.
    pub candidates: u64,
    pub sampled: u64,
    /// Files read in full, because they are small or to confirm them.
    pub hashed: u64,
    pub read_bytes: u64,
    /// Archives, songs, videos and the like that were looked into.
    pub opened: u64,
    /// Why archives stayed closed, and what the process that reads them had to do without.
    pub notes: Vec<String>,
    /// Likely copies left, and what reading them in full would take.
    pub unconfirmed: u64,
    pub unconfirmed_bytes: u64,
    /// Files on volumes that are not connected now.
    pub not_connected: u64,
    /// Files that are gone or changed since they were scanned.
    pub changed: u64,
    pub errors: u64,
    pub first_errors: Vec<ScanError>,
}

/// One file to read.
struct Job {
    entry_id: i64,
    volume_id: String,
    path: String,
    size: u64,
    mtime_ns: Option<i64>,
    file_id: Option<String>,
    scan: i64,
    /// It was read in full before, and is only to be opened.
    hash: Option<Hash>,
}

enum Done {
    Sampled([u8; 32]),
    Hashed(HashResult, Option<Opened>),
    Opened(Opened),
    NotConnected,
    Changed,
    Failed(String),
    Stopped,
}

/// Files to sample: `?2` is the size up to which a hashed one needs none.
const TO_SAMPLE: &str = "(e.size IN (SELECT size FROM wanted_sizes) OR e.size IN (
         SELECT size FROM entries
         WHERE kind = 'file' AND deleted_in_scan IS NULL AND +parent_entry IS NULL
         GROUP BY size HAVING COUNT(*) > 1 AND COUNT(content_hash) < COUNT(*)))
       AND (e.size > ?2 OR e.content_hash IS NULL)
       AND NOT EXISTS (SELECT 1 FROM samples s WHERE s.entry_id = e.entry_id)";

pub fn compare(
    db: &mut Db,
    opts: &CompareOptions,
    monitor: &dyn ScanMonitor,
) -> Result<CompareReport> {
    look(db, opts, None, monitor)
}

/// [`compare`], which also opens what it reads in full as a scan with these options would.
pub fn compare_and_open(
    db: &mut Db,
    opts: &CompareOptions,
    scan: &ScanOptions,
    monitor: &dyn ScanMonitor,
) -> Result<CompareReport> {
    look(db, opts, Some(scan), monitor)
}

fn look(
    db: &mut Db,
    opts: &CompareOptions,
    scan: Option<&ScanOptions>,
    monitor: &dyn ScanMonitor,
) -> Result<CompareReport> {
    let mut run = Run::new(db, opts, monitor)?;
    run.opening = scan
        .filter(|s| opts.confirm && !s.handlers.is_empty())
        .map(|s| Opening::new(db, s))
        .transpose()?;
    // Files of a size where not all are hashed yet. Those that are take part too: their samples
    // are what the others are compared with. A small hashed file needs none. The hub asks for more
    // sizes, those it has on other machines.
    let jobs = jobs(db, TO_SAMPLE, opts.min_size.max(1))?;
    run.report.candidates = jobs.len() as u64;
    let mut going = run.all(db, &jobs, false)?;
    if opts.confirm && going {
        let jobs = unconfirmed(db, opts.min_size.max(1))?;
        going = run.all(db, &jobs, true)?;
    }
    if opts.everything && going {
        let jobs = run.closed(db, opts.min_size.max(1))?;
        going = run.all(db, &jobs, true)?;
    }
    if opts.everything && going {
        let jobs = self::jobs(db, UNREAD, opts.min_size.max(1))?;
        going = run.all(db, &jobs, true)?;
    }
    let left = unconfirmed(db, opts.min_size.max(1))?;
    run.report.unconfirmed = left.len() as u64;
    run.report.unconfirmed_bytes = left.iter().map(|j| j.size).sum();
    run.report.completed = going;
    if let Some(helpers) = run.opening.as_ref().and_then(|o| o.helpers.as_ref()) {
        run.report.notes = helpers.notes();
    }
    if run.report.sampled + run.report.hashed > 0 {
        crate::whereabouts::outdated(&db.conn)?;
        crate::figures::outdated(&db.conn)?;
    }
    Ok(run.report)
}

const UNREAD: &str = "e.content_hash IS NULL AND ?2 = ?2";

/// Which files to read in full.
#[derive(Debug, Clone)]
pub enum Which {
    Entries(Vec<i64>),
    /// All that have one of these samples.
    Samples(Vec<Vec<u8>>),
}

/// Read certain files in full, unless they were.
pub fn read_in_full(
    db: &mut Db,
    which: &Which,
    opts: &CompareOptions,
    monitor: &dyn ScanMonitor,
) -> Result<CompareReport> {
    db.conn.execute_batch(
        "DROP TABLE IF EXISTS temp.asked; CREATE TEMP TABLE asked (entry_id INTEGER PRIMARY KEY);",
    )?;
    match which {
        Which::Entries(all) => {
            let sql = "INSERT INTO asked VALUES (?1) ON CONFLICT DO NOTHING";
            let mut stmt = db.conn.prepare(sql)?;
            for id in all {
                stmt.execute([id])?;
            }
        }
        Which::Samples(all) => {
            let sql = "INSERT INTO asked SELECT entry_id FROM samples WHERE sample = ?1
                       ON CONFLICT DO NOTHING";
            let mut stmt = db.conn.prepare(sql)?;
            for sample in all {
                stmt.execute([sample])?;
            }
        }
    }
    let mut run = Run::new(db, opts, monitor)?;
    let which = "e.content_hash IS NULL AND ?2 = ?2 AND e.entry_id IN (SELECT entry_id FROM asked)";
    let jobs = jobs(db, which, 1)?;
    run.report.candidates = jobs.len() as u64;
    run.report.completed = run.all(db, &jobs, true)?;
    if run.report.hashed > 0 {
        crate::whereabouts::outdated(&db.conn)?;
        crate::figures::outdated(&db.conn)?;
    }
    Ok(run.report)
}

/// How many files were never read in full, and their size.
pub fn unread(db: &Db) -> Result<(u64, u64)> {
    // From end to end: by the index of hashes it would jump about the disk once for each file.
    let row: (i64, i64) = db.conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM entries
         WHERE kind = 'file' AND deleted_in_scan IS NULL AND +parent_entry IS NULL AND +size > 0
           AND +content_hash IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((row.0 as u64, row.1 as u64))
}

/// Whether [`compare`] would have files to sample.
pub fn left_to_sample(db: &Db) -> Result<bool> {
    Ok(!jobs(db, TO_SAMPLE, 1)?.is_empty())
}

/// How many files are likely copies that were not read in full, and their size.
pub(crate) fn left_to_confirm(db: &Db) -> Result<(u64, u64)> {
    let left = unconfirmed(db, 1)?;
    Ok((left.len() as u64, left.iter().map(|j| j.size).sum()))
}

/// Files not read in full that have the samples of another file.
fn unconfirmed(db: &Db, min_size: u64) -> Result<Vec<Job>> {
    jobs(
        db,
        "e.content_hash IS NULL AND ?2 = ?2 AND e.entry_id IN (
             SELECT s.entry_id FROM samples s WHERE s.sample IN (
                 SELECT s.sample FROM samples s JOIN entries o ON o.entry_id = s.entry_id
                 WHERE o.deleted_in_scan IS NULL GROUP BY s.sample HAVING COUNT(*) > 1))",
        min_size,
    )
}

fn jobs(db: &Db, which: &str, min_size: u64) -> Result<Vec<Job>> {
    db.large_cache()?;
    // By place on the disk within one size, which is kinder to spinning ones.
    let mut stmt = db.conn.prepare(&format!(
        "SELECT e.entry_id, e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.file_id, e.last_scan,
                e.content_hash
         FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
           AND e.size >= ?1 AND {which}
         ORDER BY e.size DESC, e.volume_id, d.path, e.name"
    ))?;
    let rows = stmt.query_map(params![min_size as i64, SMALL as i64], |r| {
        Ok(Job {
            entry_id: r.get(0)?,
            volume_id: r.get(1)?,
            path: crate::tree::join(&r.get::<_, String>(2)?, &r.get::<_, String>(3)?),
            size: r.get::<_, i64>(4)? as u64,
            mtime_ns: r.get(5)?,
            file_id: r.get(6)?,
            scan: r.get(7)?,
            hash: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What it takes to open archives, as a scan does.
struct Opening<'a> {
    scan: &'a ScanOptions,
    /// The latest one, which listings are recorded under.
    scan_id: i64,
    helpers: Option<Helpers>,
    expanded: AtomicU64,
    /// Size and checksum of the first block of the archives listed while they were hashed.
    seen: Mutex<HashSet<(u64, u32)>>,
    /// The level of every folder a file was read in.
    levels: Mutex<HashMap<PathBuf, u8>>,
}

impl<'a> Opening<'a> {
    fn new(db: &Db, scan: &'a ScanOptions) -> Result<Self> {
        let latest = "SELECT COALESCE(MAX(scan_id), 0) FROM scans";
        let launch = scan.helper.clone();
        let limits = scan.rules.limits();
        Ok(Opening {
            scan,
            scan_id: db.conn.query_row(latest, [], |r| r.get(0))?,
            helpers: launch.map(|l| Helpers::new(l, limits, scan.scratch_dir.clone())),
            expanded: AtomicU64::new(0),
            seen: Mutex::default(),
            levels: Mutex::default(),
        })
    }

    /// Whether the rules want this file opened.
    fn wants(&self, mount_root: &Path, path: &Path) -> bool {
        let rules = &self.scan.rules;
        let Some(folder) = path.parent() else {
            return false;
        };
        let mut levels = self.levels.lock().unwrap_or_else(PoisonError::into_inner);
        let level = match levels.get(folder) {
            Some(level) => *level,
            None => {
                let level = folder_level(rules, mount_root, folder);
                levels.insert(folder.to_path_buf(), level);
                level
            }
        };
        rules.level_for_file(&platform::slashed(path), level) == 3
    }

    fn opener<'o>(&'o self, db: &'o mut Db, monitor: &'o dyn ScanMonitor) -> Opener<'o> {
        Opener {
            registry: &self.scan.handlers,
            limits: self.scan.rules.limits(),
            scratch: self.scan.scratch_dir.as_deref(),
            monitor,
            scan: self.scan_id,
            expanded: &self.expanded,
            scratch_used: Arc::new(AtomicU64::new(0)),
            conn: Mutex::new(&mut db.conn),
            claimed: Mutex::default(),
            helpers: self.helpers.as_ref(),
        }
    }

    /// Whether archives cannot be read at all.
    fn is_shut(&self) -> bool {
        let helpers = self.helpers.as_ref();
        helpers.is_some_and(|h| h.trouble().is_some())
    }
}

struct Run<'a> {
    mounts: HashMap<String, Vec<VolumeInfo>>,
    pool: rayon::ThreadPool,
    monitor: &'a dyn ScanMonitor,
    report: CompareReport,
    /// For the progress line.
    counts: Counts,
    opening: Option<Opening<'a>>,
}

impl<'a> Run<'a> {
    fn new(db: &Db, opts: &CompareOptions, monitor: &'a dyn ScanMonitor) -> Result<Self> {
        Ok(Run {
            mounts: volumes::mounts(db)?,
            pool: hashing_pool(opts.threads, opts.low_priority)?,
            monitor,
            report: CompareReport::default(),
            counts: Counts::default(),
            opening: None,
        })
    }

    /// Files that were read in full and that the rules want opened, but nobody did; one for each
    /// content that has a copy here.
    fn closed(&self, db: &Db, min_size: u64) -> Result<Vec<Job>> {
        let Some(opening) = &self.opening else {
            return Ok(Vec::new());
        };
        db.large_cache()?;
        let registry = &opening.scan.handlers;
        // Whether the listings a handler made are still good, asked once for each.
        let mut good: HashMap<(String, u32), bool> = HashMap::new();
        let mut taken: HashSet<Hash> = HashSet::new();
        let mut out = Vec::new();
        let mut stmt = db.conn.prepare(
            "SELECT e.entry_id, e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.file_id,
                    e.last_scan, e.content_hash, c.handler_id, c.handler_version,
                    c.note LIKE '%' || ?2 || '%' AND c.indexed_scan <> ?3
             FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
             LEFT JOIN containers c ON c.content_hash = e.content_hash
             WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
               AND e.content_hash IS NOT NULL AND +e.size >= ?1
             ORDER BY e.size DESC, e.volume_id, d.path, e.name",
        )?;
        let mut rows = stmt.query(params![min_size as i64, SCAN_SPENT, opening.scan_id])?;
        while let Some(r) = rows.next()? {
            if let Some(id) = r.get::<_, Option<String>>(9)? {
                let cut_short = r.get::<_, Option<bool>>(11)?.unwrap_or(false);
                let by = (id, r.get(10)?);
                let good = *good
                    .entry(by)
                    .or_insert_with_key(|(id, version)| registry.still_good(id, *version));
                if good && !cut_short {
                    continue;
                }
            }
            let hash: Hash = r.get(8)?;
            if taken.contains(&hash) {
                continue;
            }
            let volume_id: String = r.get(1)?;
            let path = crate::tree::join(r.get_ref(2)?.as_str()?, r.get_ref(3)?.as_str()?);
            let mut mounts = self.mounts.get(&volume_id).into_iter().flatten();
            let wanted = mounts.any(|m| {
                m.locate(&path)
                    .is_some_and(|at| opening.wants(&m.mount_root, &at))
            });
            if !wanted {
                continue;
            }
            taken.insert(hash);
            out.push(Job {
                entry_id: r.get(0)?,
                volume_id,
                path,
                size: r.get::<_, i64>(4)? as u64,
                mtime_ns: r.get(5)?,
                file_id: r.get(6)?,
                scan: r.get(7)?,
                hash: Some(hash),
            });
        }
        Ok(out)
    }

    /// Read and store every job; false when it was stopped.
    fn all(&mut self, db: &mut Db, jobs: &[Job], in_full: bool) -> Result<bool> {
        let mut left = jobs;
        while !left.is_empty() {
            let (batch, rest) = left.split_at(batch_of(left, in_full));
            left = rest;
            if batch[0].hash.is_some() && self.opening.as_ref().is_some_and(Opening::is_shut) {
                return Ok(true);
            }
            let opening = self.opening.as_ref();
            let opener = opening.map(|o| o.opener(db, self.monitor));
            let done: Vec<Result<Done>> = self.pool.install(|| {
                let one = |job: &Job| {
                    let in_full = in_full || job.size <= SMALL;
                    self.read(job, in_full, opener.as_ref())
                };
                batch.par_iter().map(one).collect()
            });
            drop(opener);
            let mut stopped = false;
            let tx = db.conn.transaction()?;
            for (job, done) in batch.iter().zip(done) {
                match done? {
                    Done::Sampled(sample) => {
                        self.report.sampled += 1;
                        self.report.read_bytes += pieces(job.size) * PIECE as u64;
                        tx.prepare_cached(
                            "INSERT INTO samples (entry_id, sample) VALUES (?1, ?2)
                             ON CONFLICT (entry_id) DO UPDATE SET sample = excluded.sample",
                        )?
                        .execute(params![job.entry_id, sample])?;
                    }
                    Done::Opened(opened) => self.count(job, opened),
                    Done::Hashed(h, opened) => {
                        if let Some(opened) = opened {
                            self.count(job, opened);
                        }
                        self.report.hashed += 1;
                        self.report.read_bytes += h.bytes;
                        let kind = h.detected_type.as_deref();
                        store::insert_content(&tx, &h.sha256, h.bytes, kind, job.scan)?;
                        tx.prepare_cached(
                            "UPDATE entries SET content_hash = ?2, crc32 = ?3,
                                 detected_type = COALESCE(?4, detected_type)
                             WHERE entry_id = ?1",
                        )?
                        .execute(params![
                            job.entry_id,
                            h.sha256,
                            h.crc32,
                            kind
                        ])?;
                    }
                    Done::NotConnected => self.report.not_connected += 1,
                    Done::Changed => self.report.changed += 1,
                    Done::Failed(message) => self.failed(job, message),
                    Done::Stopped => stopped = true,
                }
            }
            tx.commit()?;
            if stopped || self.monitor.cancelled() || (self.monitor.enough() && !left.is_empty()) {
                return Ok(false);
            }
            self.counts.files += batch.len() as u64;
            self.counts.hashed_bytes = self.report.read_bytes;
            let last = batch.last().map_or("", |j| &j.path);
            self.monitor.progress(last, &self.counts);
        }
        Ok(true)
    }

    fn failed(&mut self, job: &Job, message: String) {
        self.report.errors += 1;
        if self.report.first_errors.len() < ERRORS_NAMED {
            self.report.first_errors.push(ScanError {
                path: job.path.clone(),
                kind: "read".into(),
                message,
            });
        }
    }

    fn count(&mut self, job: &Job, opened: Opened) {
        match opened {
            Opened::Listed { .. } | Opened::Looked => self.report.opened += 1,
            Opened::Unreadable(why) => self.failed(job, why),
            Opened::Known | Opened::Unclaimed | Opened::Cancelled | Opened::NoHelper => {}
        }
    }

    /// `Err` only when the database fails.
    fn read(&self, job: &Job, in_full: bool, opener: Option<&Opener<'_>>) -> Result<Done> {
        if self.monitor.cancelled() || self.monitor.enough() {
            return Ok(Done::Stopped);
        }
        let mounts = self.mounts.get(&job.volume_id).into_iter().flatten();
        let places: Vec<(&Path, PathBuf)> = mounts
            .filter_map(|m| Some((m.mount_root.as_path(), m.locate(&job.path)?)))
            .collect();
        let Some((_, first)) = places.first() else {
            return Ok(Done::NotConnected);
        };
        let is_it = |m: &FileMeta| {
            m.kind == Kind::File
                && !m.placeholder
                && m.size == job.size
                && Some(m.mtime_ns) == job.mtime_ns
                // Not stored where the file system keeps none.
                && (job.file_id.is_none() || m.file_id == job.file_id)
        };
        let now = places
            .iter()
            .find_map(|(root, p)| Some((root, p, platform::stat(p).ok()?)));
        let Some((mount_root, path, meta)) = now else {
            // Not at any place: gone, or not to be reached.
            return Ok(match platform::stat(first) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Done::Failed(e.to_string()),
                _ => Done::Changed,
            });
        };
        if !is_it(&meta) {
            return Ok(Done::Changed);
        }
        if in_full {
            let wanted = |_: &&Opener<'_>| {
                let opening = self.opening.as_ref();
                opening.is_some_and(|o| o.wants(mount_root, path))
            };
            return self.read_in_full(job, path, meta, opener.filter(wanted));
        }
        let sample = platform::open_read(path).and_then(|mut f| sample(&mut f, job.size));
        Ok(match (sample, platform::stat(path)) {
            (Ok(sample), Ok(after)) if is_it(&after) => Done::Sampled(sample),
            (Ok(_), _) => Done::Changed,
            (Err(e), _) => Done::Failed(e.to_string()),
        })
    }

    /// Hash a file unless it was, and open it with `opener`, from the same read if that can be.
    fn read_in_full(
        &self,
        job: &Job,
        path: &Path,
        meta: FileMeta,
        opener: Option<&Opener<'_>>,
    ) -> Result<Done> {
        let name = job.path.rsplit('/').next().unwrap_or_default();
        let candidate = |hash, meta| Candidate {
            path: path.to_path_buf(),
            slashed: job.path.clone(),
            name: name.to_string(),
            meta,
            hash,
        };
        let (hashed, opened) = match (job.hash, opener, &self.opening) {
            (Some(hash), Some(opener), _) => {
                return Ok(Done::Opened(opener.open(&candidate(hash, meta))?));
            }
            (None, Some(opener), Some(opening)) => {
                opener.hash_and_open(path, name, &meta, &opening.seen)?
            }
            _ => (hash_file(path, &meta, self.monitor, &mut |_| {}), None),
        };
        let h = match hashed {
            Ok(h) => h,
            Err(_) if self.monitor.cancelled() => return Ok(Done::Stopped),
            Err(e) => return Ok(Done::Failed(e)),
        };
        // Its handler jumps around in the file, so it takes a second look.
        let opened = match (opened, opener) {
            (None, Some(opener)) => Some(opener.open(&candidate(h.sha256, meta))?),
            (opened, _) => opened,
        };
        Ok(Done::Hashed(h, opened))
    }
}

/// How many of these files to read before what was found is stored.
fn batch_of(jobs: &[Job], in_full: bool) -> usize {
    let mut bytes = 0;
    let large = |job: &Job| {
        bytes += job.size;
        in_full && bytes >= BATCH_BYTES
    };
    let full = jobs.iter().position(large).map_or(BATCH, |at| at + 1);
    full.clamp(BATCH_LEAST, BATCH).min(jobs.len())
}

/// How many pieces a file of this size is sampled in.
fn pieces(size: u64) -> u64 {
    if size > LARGE {
        MANY
    } else {
        3
    }
}

fn sample(src: &mut (impl Read + Seek), size: u64) -> std::io::Result<[u8; 32]> {
    let mut sha = Sha256::new();
    sha.update(size.to_le_bytes());
    let mut piece = vec![0; PIECE];
    let last = size - PIECE as u64;
    let gaps = pieces(size) - 1;
    for i in 0..=gaps {
        // In this order, or a very large size would overflow.
        let at = if i == gaps { last } else { last / gaps * i };
        src.seek(SeekFrom::Start(at))?;
        src.read_exact(&mut piece)?;
        sha.update(&piece);
    }
    Ok(sha.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_file_is_sampled_in_more_places() {
        struct Watched(u64, Vec<u64>);
        impl Read for Watched {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(1);
                Ok(buf.len())
            }
        }
        impl Seek for Watched {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                let SeekFrom::Start(at) = to else { panic!() };
                assert!(at + PIECE as u64 <= self.0);
                self.1.push(at);
                Ok(at)
            }
        }
        let places = |size| {
            let mut file = Watched(size, Vec::new());
            sample(&mut file, size).unwrap();
            file.1
        };
        assert_eq!(places(LARGE).len(), 3);
        let many = places(LARGE + 1);
        assert_eq!((many.len(), many[0]), (16, 0));
        assert!(many.windows(2).all(|w| w[1] - w[0] > 6 << 20), "{many:?}");
        assert_eq!(places(1 << 60).last(), Some(&((1 << 60) - PIECE as u64)));
    }

    #[test]
    fn large_files_are_stored_a_few_at_a_time() {
        let jobs = |sizes: &[u64]| -> Vec<Job> {
            let job = |size: &u64| Job {
                entry_id: 1,
                volume_id: String::new(),
                path: String::new(),
                size: *size,
                mtime_ns: None,
                file_id: None,
                scan: 1,
                hash: None,
            };
            sizes.iter().map(job).collect()
        };
        assert_eq!(batch_of(&jobs(&[1 << 40; 300]), true), BATCH_LEAST);
        assert_eq!(batch_of(&jobs(&[1 << 30; 300]), true), 4);
        assert_eq!(batch_of(&jobs(&[1 << 28; 300]), true), 16);
        assert_eq!(batch_of(&jobs(&[1 << 40; 300]), false), BATCH);
        assert_eq!(batch_of(&jobs(&[1 << 40; 2]), true), 2);
        assert_eq!(batch_of(&jobs(&[1; 300]), true), BATCH);
    }
}
