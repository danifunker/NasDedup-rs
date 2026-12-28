//! Finding files that were damaged on the disk, by reading them again and comparing with the
//! SHA-256 of when they were read before. It only reports, and says where a good copy is.
//!
//! - **What is damaged.** The contents are others although the size, the date and the time the file
//!   system itself notes for every change are the same. A program that hides its writes by setting
//!   the date back is told apart by that last one, where there is one. A file is read a second time,
//!   from the disk where the system can be asked for that, before anything is said of it. One that
//!   cannot be read to its end any more is damaged too: a file system with checksums, such as
//!   Btrfs, refuses to hand out what it knows to be wrong.
//! - **What becomes of it.** The row in the index ends, and a new one has the contents as they are
//!   now. So the damaged file is no copy of the good ones any more, and no cleanup lets it stay in
//!   place of one.
//! - **How much at a time.** A round reads those that were not read for the longest, up to its share
//!   of all of them, so that all come by once in the given days. None is read twice within half
//!   of that, however little there is.

use std::collections::HashMap;

use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::cleanup;
use crate::db::Db;
use crate::hash::HashResult;
use crate::platform::{self, FileMeta, Kind, VolumeInfo};
use crate::scan::{hash_file, hashing_pool, now_secs, Counts, ScanError, ScanMonitor};
use crate::store::{self, NewEntry};
use crate::tree::join;
use crate::volumes;
use crate::whereabouts::FileCopy;

pub(crate) const NAME: &str = "damaged";

const DAY: i64 = 86_400;

/// Read between two writes to the database.
const BATCH_BYTES: u64 = 1 << 30;
const BATCH_FILES: usize = 256;

const ERRORS_NAMED: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct RecheckOptions {
    /// In how many days every file is to come by; 0 for all of them now.
    pub days: u32,
    pub threads: usize,
    pub low_priority: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecheckReport {
    /// False when it was stopped, or its time was up. What was done counts.
    pub completed: bool,
    pub files: u64,
    pub bytes: u64,
    /// Whole paths inside their volume.
    pub damaged: Vec<(String, String)>,
    /// Changed or gone since the last scan, or not connected: none of our business.
    pub passed_over: u64,
    pub errors: u64,
    pub first_errors: Vec<ScanError>,
}

/// How far the rounds have come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Standing {
    /// Files whose contents are known, which are those that can be checked.
    pub files: u64,
    pub bytes: u64,
    /// Read within the last so many days, also for the first time.
    pub fresh_files: u64,
    pub fresh_bytes: u64,
}

struct Job {
    entry_id: i64,
    dir_id: i64,
    volume_id: String,
    path: String,
    size: u64,
    mtime_ns: Option<i64>,
    ctime_ns: Option<i64>,
    file_id: Option<String>,
    level: u8,
    scan: i64,
    hash: Vec<u8>,
}

enum Outcome {
    Good,
    Damaged(FileMeta, HashResult),
    Unreadable,
    PassedOver,
    Failed(String),
    Stopped,
}

/// Files that can be checked, and when each was last read. Those of a network drive are for the
/// machine that has them.
const KNOWN: &str = "FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
    LEFT JOIN rechecks r ON r.entry_id = e.entry_id
    LEFT JOIN scans s ON s.scan_id = e.first_scan
    WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
      AND e.content_hash IS NOT NULL AND +e.size > 0 AND e.volume_id NOT LIKE 'share:%'";
const LAST: &str = "COALESCE(r.checked_at, s.started_at, 0)";

/// Read a share of all files again.
pub fn recheck(
    db: &mut Db,
    opts: &RecheckOptions,
    monitor: &dyn ScanMonitor,
) -> Result<RecheckReport> {
    let jobs = due(db, opts.days, now_secs())?;
    let mounts = volumes::mounts(db)?;
    let pool = hashing_pool(opts.threads, opts.low_priority)?;
    let mut report = RecheckReport::default();
    let mut counts = Counts::default();
    let mut left = &jobs[..];
    while !left.is_empty() {
        if monitor.cancelled() || monitor.enough() {
            return Ok(report);
        }
        let mut bytes = 0;
        let full = left.iter().position(|j| {
            bytes += j.size;
            bytes >= BATCH_BYTES
        });
        let n = full.map_or(left.len(), |at| at + 1).min(BATCH_FILES);
        let (batch, rest) = left.split_at(n);
        left = rest;
        let done: Vec<Outcome> = pool.install(|| {
            let one = |job: &Job| check(job, &mounts, monitor);
            batch.par_iter().map(one).collect()
        });
        store_batch(db, batch, done, &mut report)?;
        counts.files += batch.len() as u64;
        counts.hashed_bytes = report.bytes;
        monitor.progress(batch.last().map_or("", |j| &j.path), &counts);
    }
    report.completed = !monitor.cancelled();
    Ok(report)
}

/// The oldest first, up to a round's share, then by their place on the disk.
fn due(db: &Db, days: u32, now: i64) -> Result<Vec<Job>> {
    db.large_cache()?;
    let all: i64 = db.conn.query_row(
        &format!("SELECT COALESCE(SUM(e.size), 0) {KNOWN}"),
        [],
        |r| r.get(0),
    )?;
    // A little more, since some nights are too short.
    let share = match days {
        0 => i64::MAX,
        days => (all / i64::from(days)).saturating_mul(11) / 10 + 1,
    };
    let before = match days {
        0 => i64::MAX,
        days => now - i64::from(days) * DAY / 2,
    };
    let mut stmt = db.conn.prepare(&format!(
        "SELECT e.entry_id, e.dir_id, e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.ctime_ns,
                e.file_id, e.scan_level, e.last_scan, e.content_hash
         {KNOWN} AND {LAST} <= ?1 ORDER BY {LAST}, e.volume_id, d.path, e.name"
    ))?;
    let mut rows = stmt.query([before])?;
    let (mut out, mut sum) = (Vec::new(), 0i64);
    while let Some(r) = rows.next()? {
        if sum >= share {
            break;
        }
        let size: i64 = r.get(5)?;
        sum += size.max(0);
        out.push(Job {
            entry_id: r.get(0)?,
            dir_id: r.get(1)?,
            volume_id: r.get(2)?,
            path: join(r.get_ref(3)?.as_str()?, r.get_ref(4)?.as_str()?),
            size: size.max(0) as u64,
            mtime_ns: r.get(6)?,
            ctime_ns: r.get(7)?,
            file_id: r.get(8)?,
            level: r.get(9)?,
            scan: r.get(10)?,
            hash: r.get(11)?,
        });
    }
    out.sort_by(|a, b| (&a.volume_id, &a.path).cmp(&(&b.volume_id, &b.path)));
    Ok(out)
}

fn check(
    job: &Job,
    mounts: &HashMap<String, Vec<VolumeInfo>>,
    monitor: &dyn ScanMonitor,
) -> Outcome {
    if monitor.cancelled() || monitor.enough() {
        return Outcome::Stopped;
    }
    let is_it = |m: &FileMeta| {
        m.kind == Kind::File
            && !m.placeholder
            && m.size == job.size
            && Some(m.mtime_ns) == job.mtime_ns
            && (job.file_id.is_none() || m.file_id == job.file_id)
            // Every write moves this one, also when the date was set back after it.
            && (job.ctime_ns.is_none() || m.ctime_ns == job.ctime_ns)
    };
    let places = mounts.get(&job.volume_id).into_iter().flatten();
    let mut places = places.filter_map(|m| m.locate(&job.path));
    let found = places.find_map(|p| Some((platform::stat(&p).ok()?, p)));
    let Some((meta, path)) = found.filter(|(m, _)| is_it(m)) else {
        return Outcome::PassedOver;
    };
    let mut last = None;
    for again in [false, true] {
        if again {
            platform::forget_cached(&path);
        }
        match hash_file(&path, &meta, monitor, &mut |_| {}) {
            Ok(h) if h.sha256[..] == job.hash[..] => return Outcome::Good,
            Ok(h) => last = Some(Ok(h)),
            Err(_) if monitor.cancelled() => return Outcome::Stopped,
            Err(e) => last = Some(Err(e)),
        }
    }
    // Whoever writes to it right now has moved its dates.
    if !platform::stat(&path).is_ok_and(|m| is_it(&m)) {
        return Outcome::PassedOver;
    }
    match last {
        Some(Ok(h)) => Outcome::Damaged(meta, h),
        Some(Err(_)) if fails_to_read(&path) => Outcome::Unreadable,
        Some(Err(e)) => Outcome::Failed(e),
        None => Outcome::Stopped,
    }
}

/// Whether the disk itself does not hand the file out.
fn fails_to_read(path: &std::path::Path) -> bool {
    let read =
        platform::open_read(path).and_then(|mut f| std::io::copy(&mut f, &mut std::io::sink()));
    read.is_err_and(|e| platform::is_disk_error(&e))
}

fn store_batch(
    db: &mut Db,
    batch: &[Job],
    done: Vec<Outcome>,
    report: &mut RecheckReport,
) -> Result<()> {
    let now = now_secs();
    let tx = db.conn.transaction()?;
    let mut changed = false;
    for (job, done) in batch.iter().zip(done) {
        let read = matches!(done, Outcome::Good | Outcome::Damaged(..));
        if read {
            report.files += 1;
            report.bytes += job.size;
        }
        let mut entry_id = job.entry_id;
        match done {
            Outcome::Good => {
                // It could not be read before, and can again.
                tx.prepare_cached("DELETE FROM damage WHERE entry_id = ?1 AND readable = 0")?
                    .execute([job.entry_id])?;
            }
            Outcome::Damaged(meta, h) => {
                let kind = h.detected_type.as_deref();
                store::insert_content(&tx, &h.sha256, h.bytes, kind, job.scan)?;
                store::end_entry(&tx, job.entry_id, job.scan, "silent-change")?;
                let name = job.path.rsplit('/').next().unwrap_or_default();
                entry_id = store::insert_entry(
                    &tx,
                    &NewEntry {
                        content_hash: Some(&h.sha256),
                        crc32: Some(h.crc32),
                        detected_type: kind,
                        ..crate::scan::new_entry(
                            &job.volume_id,
                            job.scan,
                            job.dir_id,
                            name,
                            &meta,
                            job.level,
                        )
                    },
                )?;
                let before: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT expected FROM damage WHERE entry_id = ?1",
                        [job.entry_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                // One that gets worse is still told by what it was at first.
                note(
                    &tx,
                    entry_id,
                    before.as_deref().unwrap_or(&job.hash),
                    true,
                    now,
                )?;
                changed = true;
                report
                    .damaged
                    .push((job.volume_id.clone(), job.path.clone()));
            }
            Outcome::Unreadable => {
                note(&tx, job.entry_id, &job.hash, false, now)?;
                report
                    .damaged
                    .push((job.volume_id.clone(), job.path.clone()));
            }
            Outcome::PassedOver => report.passed_over += 1,
            Outcome::Failed(message) => {
                report.errors += 1;
                if report.first_errors.len() < ERRORS_NAMED {
                    report.first_errors.push(ScanError {
                        path: job.path.clone(),
                        kind: "read".into(),
                        message,
                    });
                }
            }
            Outcome::Stopped => continue,
        }
        // Also what could not be read now has had its turn.
        tx.prepare_cached(
            "INSERT INTO rechecks (entry_id, checked_at) VALUES (?1, ?2)
             ON CONFLICT (entry_id) DO UPDATE SET checked_at = excluded.checked_at",
        )?
        .execute(params![entry_id, now])?;
    }
    if changed {
        crate::siblings::outdated(&tx)?;
        crate::alike::outdated(&tx)?;
        crate::whereabouts::outdated(&tx)?;
        crate::figures::outdated(&tx)?;
    }
    Ok(tx.commit()?)
}

fn note(
    conn: &rusqlite::Connection,
    entry: i64,
    expected: &[u8],
    readable: bool,
    at: i64,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO damage (entry_id, expected, readable, found_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (entry_id) DO NOTHING",
    )?
    .execute(params![entry, expected, readable, at])?;
    Ok(())
}

pub fn standing(db: &Db, days: u32) -> Result<Standing> {
    let since = now_secs() - i64::from(days) * DAY;
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(e.size), 0), COALESCE(SUM({LAST} >= ?1), 0),
                COALESCE(SUM(CASE WHEN {LAST} >= ?1 THEN e.size ELSE 0 END), 0) {KNOWN}"
    );
    let n = |r: &rusqlite::Row<'_>, i| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
    Ok(db.conn.query_row(&sql, [since], |r| {
        Ok(Standing {
            files: n(r, 0)?,
            bytes: n(r, 1)?,
            fresh_files: n(r, 2)?,
            fresh_bytes: n(r, 3)?,
        })
    })?)
}

/// A damaged file, and where it is still as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamagedFile {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    /// Else it cannot be read to its end any more.
    pub readable: bool,
    /// Unix seconds.
    pub found_at: i64,
    pub good: Vec<GoodCopy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodCopy {
    pub volume_id: String,
    pub path: String,
}

/// The damaged files of `own`, with good copies looked up in `index`, which may be of several
/// computers.
pub fn damaged_in(own: &Db, index: &Db) -> Result<Vec<DamagedFile>> {
    let mut stmt = own.conn.prepare(
        "SELECT e.volume_id, d.path, e.name, e.size, g.readable, g.found_at, g.expected
         FROM damage g JOIN entries e ON e.entry_id = g.entry_id JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.deleted_in_scan IS NULL ORDER BY g.found_at DESC, e.volume_id, d.path, e.name",
    )?;
    let mut rows = stmt.query([])?;
    let mut out: Vec<DamagedFile> = Vec::new();
    let mut expected: Vec<Vec<u8>> = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(DamagedFile {
            volume_id: r.get(0)?,
            path: join(r.get_ref(1)?.as_str()?, r.get_ref(2)?.as_str()?),
            bytes: r.get::<_, i64>(3)?.max(0) as u64,
            readable: r.get(4)?,
            found_at: r.get(5)?,
            good: Vec::new(),
        });
        expected.push(r.get(6)?);
    }
    let bad: Vec<(String, String)> = out
        .iter()
        .map(|d| (d.volume_id.clone(), d.path.clone()))
        .collect();
    for (d, hash) in out.iter_mut().zip(expected) {
        let is_good = |c: &FileCopy| !bad.contains(&(c.volume_id.clone(), c.path.clone()));
        let copies = cleanup::with_contents(index, &hash)?.into_iter();
        let good = copies.filter(is_good).map(|c| GoodCopy {
            volume_id: c.volume_id,
            path: c.path,
        });
        d.good = good.take(20).collect();
    }
    Ok(out)
}

/// What the pages show: of a combined index what [`bring`] put there.
pub fn damaged(db: &Db) -> Result<Vec<DamagedFile>> {
    match crate::alike::stored(db, NAME)? {
        Some(all) => Ok(all),
        None => damaged_in(db, db),
    }
}

/// Put the hub's own damaged files into the combined index, which has no entries of its own.
pub fn bring(own: &Db, all: &Db) -> Result<()> {
    let now = damaged_in(own, all)?;
    let before: Option<Vec<DamagedFile>> = crate::alike::stored(all, NAME)?;
    // Unchanged it is left alone, or every computer would fetch the index again.
    if before.as_ref() != Some(&now) {
        crate::alike::keep(all, NAME, &now)?;
    }
    Ok(())
}
