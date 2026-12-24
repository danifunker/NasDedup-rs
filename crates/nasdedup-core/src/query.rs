//! Read-only questions about past scans, asked by every front end through the
//! controllers. The statements the scanner itself runs are in `store.rs`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::Db;
use crate::error::not_found;
use crate::platform;

/// One past scan.
#[derive(Debug, Clone, Serialize)]
pub struct ScanRow {
    pub scan_id: i64,
    pub volume_id: String,
    pub root_path: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub status: String,
    pub completed: bool,
    pub error_count: i64,
    pub rules_version: String,
    pub verify: Option<String>,
    /// The scan's counters, as the scan reported them.
    pub stats: Option<serde_json::Value>,
}

/// One path a scan could not read, or a verify mismatch.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorRow {
    pub path: String,
    pub kind: String,
    pub message: String,
}

/// The newest `limit` scans, newest first.
pub fn scans(db: &Db, limit: u32) -> Result<Vec<ScanRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT s.scan_id, s.volume_id, s.root_path, s.started_at, s.ended_at, s.status,
                s.completed, s.error_count, r.version, s.verify, s.stats
         FROM scans s JOIN rules r ON r.rules_id = s.rules_id
         ORDER BY s.scan_id DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![limit], |r| {
            let stats: Option<String> = r.get(10)?;
            Ok(ScanRow {
                scan_id: r.get(0)?,
                volume_id: r.get(1)?,
                root_path: r.get(2)?,
                started_at: r.get(3)?,
                ended_at: r.get(4)?,
                status: r.get(5)?,
                completed: r.get(6)?,
                error_count: r.get(7)?,
                rules_version: r.get(8)?,
                verify: r.get(9)?,
                stats: stats.and_then(|s| serde_json::from_str(&s).ok()),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every path one scan could not read; not found when there is no such scan.
pub fn scan_errors(db: &Db, scan: i64) -> Result<Vec<ErrorRow>> {
    let known: i64 = db.conn.query_row(
        "SELECT COUNT(*) FROM scans WHERE scan_id = ?1",
        params![scan],
        |r| r.get(0),
    )?;
    if known == 0 {
        return Err(not_found(format!("no scan {scan} in this database")));
    }
    let mut stmt = db
        .conn
        .prepare("SELECT path, kind, message FROM scan_errors WHERE scan_id = ?1 ORDER BY path")?;
    let rows = stmt
        .query_map(params![scan], |r| {
            Ok(ErrorRow {
                path: r.get(0)?,
                kind: r.get(1)?,
                message: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One scan's space accounting.
#[derive(Debug, Clone, Serialize)]
pub struct SpaceReport {
    pub scan_id: i64,
    pub volume_id: String,
    /// Unix seconds.
    pub taken_at: i64,
    /// False for a scan of one folder, where there is no difference to explain.
    pub whole_volume: bool,
    pub capacity: Option<u64>,
    pub used: Option<u64>,
    pub free: Option<u64>,
    /// Logical size of everything seen, hard links once.
    pub scanned_bytes: u64,
    /// The same as it lies on disk.
    pub scanned_allocated: u64,
    pub items: Vec<SpaceItem>,
    /// Used space neither scanned nor named by an item. Negative when files share blocks.
    pub unexplained: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpaceItem {
    pub kind: String,
    pub detail: String,
    /// `None` when it is there but its size is not known; `method` says why.
    pub bytes: Option<u64>,
    /// Already part of the scanned bytes.
    pub in_scan: bool,
    pub method: String,
}

/// The space accounting of one scan, or of each volume's latest whole-volume scan.
pub fn space(db: &Db, scan: Option<i64>) -> Result<Vec<SpaceReport>> {
    let mut stmt = db.conn.prepare(
        "SELECT scan_id, volume_id, taken_at, whole_volume, capacity, free, scanned_bytes,
                scanned_allocated
         FROM space WHERE scan_id = ?1 OR (?1 IS NULL AND scan_id IN (
             SELECT MAX(scan_id) FROM space WHERE whole_volume = 1 GROUP BY volume_id))
         ORDER BY volume_id",
    )?;
    let mut reports = stmt
        .query_map(params![scan], |r| {
            let capacity = r.get::<_, Option<i64>>(4)?.map(|v| v as u64);
            let free = r.get::<_, Option<i64>>(5)?.map(|v| v as u64);
            Ok(SpaceReport {
                scan_id: r.get(0)?,
                volume_id: r.get(1)?,
                taken_at: r.get(2)?,
                whole_volume: r.get(3)?,
                capacity,
                used: capacity.zip(free).map(|(c, f)| c.saturating_sub(f)),
                free,
                scanned_bytes: r.get::<_, i64>(6)? as u64,
                scanned_allocated: r.get::<_, i64>(7)? as u64,
                items: Vec::new(),
                unexplained: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let (Some(scan), true) = (scan, reports.is_empty()) {
        return Err(not_found(format!("scan {scan} has no space accounting")));
    }
    let mut stmt = db.conn.prepare(
        "SELECT kind, detail, bytes, in_scan, method FROM space_items WHERE scan_id = ?1
         ORDER BY kind, detail",
    )?;
    for report in &mut reports {
        report.items = stmt
            .query_map(params![report.scan_id], |r| {
                Ok(SpaceItem {
                    kind: r.get(0)?,
                    detail: r.get(1)?,
                    bytes: r.get::<_, Option<i64>>(2)?.map(|v| v as u64),
                    in_scan: r.get(3)?,
                    method: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if report.whole_volume {
            let named: u64 = report
                .items
                .iter()
                .filter(|i| !i.in_scan)
                .filter_map(|i| i.bytes)
                .sum();
            report.unexplained = report
                .used
                .map(|u| u as i64 - report.scanned_allocated as i64 - named as i64);
        }
    }
    Ok(reports)
}

/// What one account owns, or one user's home folder holds.
#[derive(Debug, Clone, Serialize)]
pub struct UsageRow {
    pub volume_id: String,
    /// `owner` for an account, `profile` for a home folder.
    pub by: &'static str,
    pub name: String,
    pub files: u64,
    /// Logical size, hard links once.
    pub bytes: u64,
    pub allocated: u64,
}

// The home folder a stored folder path is in: `Users/dani/...`, `home/dani/...`.
fn profile_of(path: &str) -> Option<&str> {
    let mut parts = path.split('/');
    let top = parts.next()?;
    if !["users", "home", "homes"].contains(&top.to_lowercase().as_str()) {
        return None;
    }
    parts.next().filter(|name| !name.is_empty())
}

/// Usage per account and per home folder, largest first. A rolled-up folder counts for
/// the folder's owner, since the owners inside it are not recorded.
pub fn usage(db: &Db) -> Result<Vec<UsageRow>> {
    // A file with several links is counted at the first of its paths.
    const LIVE: &str = "FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
         LEFT JOIN volumes v ON v.volume_id = e.volume_id
         LEFT JOIN owners o ON o.machine_id = v.last_machine_id AND o.owner_id = e.owner
         WHERE e.deleted_in_scan IS NULL AND e.parent_entry IS NULL
           AND (e.kind = 'file' OR e.rollup_bytes IS NOT NULL)
           AND (COALESCE(e.nlink, 1) < 2 OR e.kind = 'dir' OR e.file_id IS NULL
                OR e.entry_id = (SELECT MIN(f.entry_id) FROM entries f
                    WHERE f.volume_id = e.volume_id AND f.file_id = e.file_id
                      AND f.deleted_in_scan IS NULL))";
    const SUMS: &str = "SUM(CASE WHEN e.kind = 'dir' THEN e.rollup_files ELSE 1 END),
         SUM(CASE WHEN e.kind = 'dir' THEN e.rollup_bytes ELSE e.size END),
         SUM(CASE WHEN e.kind = 'dir' THEN COALESCE(e.rollup_allocated, e.rollup_bytes)
             ELSE COALESCE(e.allocated_size, e.size) END)";
    let read = |by: &'static str, key: &str| -> Result<Vec<UsageRow>> {
        let mut stmt = db.conn.prepare(&format!(
            "SELECT e.volume_id, {key}, {SUMS} {LIVE} GROUP BY e.volume_id, {key}"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(UsageRow {
                volume_id: r.get(0)?,
                by,
                name: r.get(1)?,
                files: r.get::<_, i64>(2)? as u64,
                bytes: r.get::<_, i64>(3)? as u64,
                allocated: r.get::<_, i64>(4)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let mut out = read("owner", "COALESCE(o.name, e.owner, 'unknown')")?;

    // A rolled-up folder is itself inside its parent, so its own path decides.
    let own_path = "CASE WHEN e.kind = 'dir' THEN d.path || '/' || e.name ELSE d.path END";
    let mut profiles: BTreeMap<(String, String), UsageRow> = BTreeMap::new();
    for row in read("profile", own_path)? {
        let Some(name) = profile_of(&row.name).map(str::to_string) else {
            continue;
        };
        let key = (row.volume_id.clone(), name.clone());
        let sum = profiles.entry(key).or_insert_with(|| UsageRow {
            name,
            files: 0,
            bytes: 0,
            allocated: 0,
            ..row.clone()
        });
        sum.files += row.files;
        sum.bytes += row.bytes;
        sum.allocated += row.allocated;
    }
    out.extend(profiles.into_values());
    out.sort_by(|a, b| (a.by, b.allocated, &a.name).cmp(&(b.by, a.allocated, &b.name)));
    Ok(out)
}

/// A rolled-up folder that may be worth scanning in full.
#[derive(Debug, Clone, Serialize)]
pub struct FlagRow {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    /// Each reason, worded.
    pub reasons: Vec<String>,
}

/// The expansion flags of each volume's latest completed scan, largest folder first.
pub fn flags(db: &Db) -> Result<Vec<FlagRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT e.entry_id, e.volume_id, d.path, e.name, e.rollup_bytes, e.rollup_files, f.detail
         FROM expansion_flags f
         JOIN entries e ON e.entry_id = f.entry_id
         JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.deleted_in_scan IS NULL AND e.rollup_bytes IS NOT NULL AND f.scan_id = (
             SELECT MAX(s.scan_id) FROM scans s
             WHERE s.volume_id = e.volume_id AND s.completed = 1)
         ORDER BY e.rollup_bytes DESC, e.entry_id, f.reason",
    )?;
    let mut out: Vec<(i64, FlagRow)> = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (id, reason): (i64, String) = (r.get(0)?, r.get(6)?);
        if let Some((_, last)) = out.last_mut().filter(|(last, _)| *last == id) {
            last.reasons.push(reason);
            continue;
        }
        let (dir, name): (String, String) = (r.get(2)?, r.get(3)?);
        let row = FlagRow {
            volume_id: r.get(1)?,
            path: format!("{dir}/{name}").trim_start_matches('/').to_string(),
            bytes: r.get::<_, i64>(4)? as u64,
            files: r.get::<_, i64>(5)? as u64,
            reasons: vec![reason],
        };
        out.push((id, row));
    }
    Ok(out.into_iter().map(|(_, row)| row).collect())
}

/// One archive the index has opened, at one of the places it lies.
#[derive(Debug, Clone, Serialize)]
pub struct ContainerRow {
    pub volume_id: String,
    pub path: String,
    pub handler: String,
    pub members: u64,
    /// False when it was damaged, not supported, or past a limit; `note` says which.
    pub complete: bool,
    pub note: Option<String>,
}

/// Every archive on disk that has been opened, those listed only in part first.
pub fn containers(db: &Db) -> Result<Vec<ContainerRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT e.volume_id, d.path, e.name, c.handler_id, c.members, c.complete, c.note
         FROM containers c JOIN entries e ON e.content_hash = c.content_hash
         JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.deleted_in_scan IS NULL AND c.handler_id NOT IN ('none', 'music', 'document', 'video', 'photo')
         ORDER BY c.complete, e.volume_id, d.path, e.name",
    )?;
    let rows = stmt.query_map([], |r| {
        let (dir, name): (String, String) = (r.get(1)?, r.get(2)?);
        Ok(ContainerRow {
            volume_id: r.get(0)?,
            path: format!("{dir}/{name}").trim_start_matches('/').to_string(),
            handler: r.get(3)?,
            members: r.get::<_, i64>(4)? as u64,
            complete: r.get(5)?,
            note: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// One thing inside an archive.
#[derive(Debug, Clone, Serialize)]
pub struct MemberRow {
    /// Its path in the archive. Inside an inner archive, that one's path comes first.
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub crc32: Option<u32>,
    /// SHA-256 in hex, where the bytes were read.
    pub sha256: Option<String>,
    pub note: Option<String>,
}

/// What is inside one file on disk, inner archives included.
#[derive(Debug, Clone, Serialize)]
pub struct Contents {
    pub handler: String,
    pub complete: bool,
    pub note: Option<String>,
    pub members: Vec<MemberRow>,
}

/// The listing of one archive, named by where it is.
pub fn contents(db: &Db, file: &Path) -> Result<Contents> {
    let shown = file.display();
    let path = platform::canonical(file).map_err(|e| not_found(format!("{shown}: {e}")))?;
    let vol = platform::volume_info(&path)?;
    let stored = vol.relative(&path);
    let (dir, name) = stored.rsplit_once('/').unwrap_or(("", &stored));
    // By the ID the volume was scanned under, which the user may have chosen.
    let hash: Option<Vec<u8>> = db
        .conn
        .query_row(
            "SELECT e.content_hash FROM entries e
             JOIN dirs d ON d.dir_id = e.dir_id JOIN volumes v ON v.volume_id = e.volume_id
             WHERE d.path = ?1 AND e.name = ?2 AND e.deleted_in_scan IS NULL
               AND (v.detected_id = ?3 OR (v.detected_id IS NULL AND ?3 IS NULL))
             ORDER BY e.last_scan DESC LIMIT 1",
            params![dir, name, vol.volume_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let hash = hash.ok_or_else(|| not_found(format!("{shown} is not in the index")))?;
    let mut out = db
        .conn
        .query_row(
            "SELECT handler_id, complete, note FROM containers
             WHERE content_hash = ?1 AND handler_id NOT IN ('none', 'music', 'document', 'video', 'photo')",
            params![hash],
            |r| {
                Ok(Contents {
                    handler: r.get(0)?,
                    complete: r.get(1)?,
                    note: r.get(2)?,
                    members: Vec::new(),
                })
            },
        )
        .optional()?
        .ok_or_else(|| not_found(format!("{shown} has not been opened as an archive")))?;
    let mut open = vec![hash];
    list_members(db, "", &mut open, &mut out.members)?;
    Ok(out)
}

// `open` is the chain of archives around this one, so one that holds itself ends the walk.
fn list_members(
    db: &Db,
    prefix: &str,
    open: &mut Vec<Vec<u8>>,
    out: &mut Vec<MemberRow>,
) -> Result<()> {
    let rows: Vec<(MemberRow, Option<Vec<u8>>, bool)> = {
        let mut stmt = db.conn.prepare_cached(
            "SELECT m.path, m.kind, m.size, m.crc32, m.content_hash, m.note,
                    c.content_hash IS NOT NULL
             FROM members m LEFT JOIN containers c
                 ON c.content_hash = m.content_hash AND c.handler_id NOT IN ('none', 'music', 'document', 'video', 'photo')
             WHERE m.container_hash = ?1 ORDER BY m.member_id",
        )?;
        let rows = stmt.query_map(params![open.last()], |r| {
            let hash: Option<Vec<u8>> = r.get(4)?;
            let row = MemberRow {
                path: format!("{prefix}{}", r.get::<_, String>(0)?),
                kind: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                crc32: r.get(3)?,
                sha256: hash.as_deref().map(crate::hash::hex),
                note: r.get(5)?,
            };
            Ok((row, hash, r.get(6)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (row, hash, is_container) in rows {
        let inner = format!("{}/", row.path);
        out.push(row);
        if let Some(hash) = hash.filter(|h| is_container && !open.contains(h)) {
            open.push(hash);
            list_members(db, &inner, open, out)?;
            open.pop();
        }
    }
    Ok(())
}
