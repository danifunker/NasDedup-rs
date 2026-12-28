//! The volumes the index knows, which of them are connected, and which stay put.
//!
//! A volume is **removable** until the user marks it **permanent** (docs/PLAN.md,
//! "Settled on 2026-12-22"). The mark changes no scan: a volume that is not
//! there cannot be scanned, so nothing on it is ever ended either way. It
//! decides what its absence means: a removable volume is not connected, a
//! permanent one is missing.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::db::Db;
use crate::error::{not_found, refused};
use crate::platform::{self, VolumeInfo};
use crate::reference::MarkedFolder;
use crate::tree;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VolumeState {
    Connected,
    /// Absent, as a removable volume may be.
    NotConnected,
    /// Absent, though the user said it is always there.
    Missing,
}

impl VolumeState {
    pub fn as_str(self) -> &'static str {
        match self {
            VolumeState::Connected => "connected",
            VolumeState::NotConnected => "not connected",
            VolumeState::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VolumeStatus {
    pub volume_id: String,
    pub label: Option<String>,
    pub filesystem: Option<String>,
    /// Where it is now, or where it was last seen.
    pub mount_point: Option<String>,
    pub capacity: Option<u64>,
    pub free: Option<u64>,
    pub permanent: bool,
    pub state: VolumeState,
    /// Unix seconds.
    pub last_seen_at: Option<i64>,
    pub last_scan_id: Option<i64>,
    /// The whole volume is part of the reference set.
    pub reference: bool,
    /// Folders on it with a mark of their own.
    pub marked_folders: Vec<MarkedFolder>,
    /// The computer that sent it, when it is not this one.
    pub computer: Option<String>,
}

/// Everything known about a volume at the moment it is scanned or marked.
#[derive(Clone, Copy)]
pub(crate) struct Sighting<'a> {
    pub volume_id: &'a str,
    pub identified: bool,
    pub info: &'a VolumeInfo,
    pub machine_id: &'a str,
    pub scan: Option<i64>,
    pub at: i64,
}

/// Record a volume as seen now. The user's permanent mark is left as it is.
pub(crate) fn record(conn: &Connection, s: &Sighting<'_>) -> Result<()> {
    conn.execute(
        "INSERT INTO volumes (volume_id, identified, label, filesystem, mount_point, capacity,
             free, last_machine_id, last_scan_id, detected_id, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (volume_id) DO UPDATE SET
             identified = excluded.identified, label = excluded.label,
             filesystem = excluded.filesystem, mount_point = excluded.mount_point,
             capacity = excluded.capacity, free = excluded.free,
             last_machine_id = excluded.last_machine_id,
             last_scan_id = COALESCE(excluded.last_scan_id, volumes.last_scan_id),
             detected_id = excluded.detected_id, last_seen_at = excluded.last_seen_at",
        params![
            s.volume_id,
            s.identified,
            s.info.label,
            s.info.filesystem,
            platform::slashed(&s.info.mount_root),
            s.info.capacity.map(|v| v as i64),
            s.info.free.map(|v| v as i64),
            s.machine_id,
            s.scan,
            s.info.volume_id,
            s.at,
        ],
    )?;
    Ok(())
}

/// Refuse an ID the user chose when it already stands for a different disk: scanning
/// the wrong one under it would end every row of the right one.
pub(crate) fn check_same_volume(
    conn: &Connection,
    volume_id: &str,
    now: &VolumeInfo,
) -> Result<()> {
    let before: Option<String> = conn
        .query_row(
            "SELECT detected_id FROM volumes WHERE volume_id = ?1",
            params![volume_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    match (before, &now.volume_id) {
        (Some(before), Some(now_id)) if before != *now_id => Err(refused(format!(
            "volume ID {volume_id} belongs to {before}, but {} is on {now_id}; is the right \
             drive connected? Give a different drive its own ID",
            platform::slashed(&now.mount_root)
        ))),
        _ => Ok(()),
    }
}

/// Every volume in the index, with whether it is here now.
pub fn list(db: &Db) -> Result<Vec<VolumeStatus>> {
    list_against(db, &platform::mounted_parts())
}

/// [`list`] against a given set of connected volumes; tests supply their own.
#[doc(hidden)]
pub fn list_against(db: &Db, mounted: &[VolumeInfo]) -> Result<Vec<VolumeStatus>> {
    let mut stmt = db.conn.prepare(
        "SELECT volume_id, label, filesystem, mount_point, capacity, free, permanent,
                last_seen_at, last_scan_id, detected_id,
                (SELECT CASE WHEN m.machine_id = (SELECT value FROM meta WHERE key = 'own_machine')
                             THEN 'NAS' ELSE m.hostname END
                     FROM machines m WHERE m.machine_id = v.last_machine_id
                     AND m.machine_id <> COALESCE(
                         (SELECT value FROM meta WHERE key = 'viewer_machine'),
                         (SELECT value FROM meta WHERE key = 'own_machine'),
                         (SELECT value FROM meta WHERE key = 'machine_id'), ''))
         FROM volumes v ORDER BY volume_id",
    )?;
    let rows = stmt.query_map([], |r| {
        let detected: Option<String> = r.get(9)?;
        Ok((
            VolumeStatus {
                volume_id: r.get(0)?,
                label: r.get(1)?,
                filesystem: r.get(2)?,
                mount_point: r.get(3)?,
                capacity: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                free: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                permanent: r.get(6)?,
                state: VolumeState::NotConnected,
                last_seen_at: r.get(7)?,
                last_scan_id: r.get(8)?,
                reference: false,
                marked_folders: Vec::new(),
                computer: r.get(10)?,
            },
            detected,
        ))
    })?;
    let marks = tree::marks(db)?;
    let mut out = Vec::new();
    for row in rows {
        let (mut v, detected) = row?;
        let mut parts = mounted
            .iter()
            .filter(|m| detected.is_some() && m.volume_id == detected);
        // Of several parts, the one the user knows: where it was scanned.
        let known = parts
            .clone()
            .find(|m| Some(platform::slashed(&m.mount_root)) == v.mount_point);
        let here = known
            .or_else(|| parts.next())
            .cloned()
            .or_else(|| probe(&v, detected.as_deref()));
        v.state = match (&here, v.permanent) {
            (Some(_), _) => VolumeState::Connected,
            (None, true) => VolumeState::Missing,
            (None, false) => VolumeState::NotConnected,
        };
        if let Some(info) = here {
            v.mount_point = Some(platform::slashed(&info.mount_root));
            v.capacity = info.capacity.or(v.capacity);
            v.free = info.free.or(v.free);
        }
        for ((volume_id, path), is_reference) in &marks {
            match path.as_str() {
                _ if *volume_id != v.volume_id => {}
                "" => v.reference = *is_reference,
                _ => v.marked_folders.push(MarkedFolder {
                    volume_id: volume_id.clone(),
                    path: path.clone(),
                    is_reference: *is_reference,
                }),
            }
        }
        out.push(v);
    }
    Ok(out)
}

// Shares and volumes without an ID are not in the mounted list; look where they last were.
fn probe(v: &VolumeStatus, detected: Option<&str>) -> Option<VolumeInfo> {
    if detected.is_some_and(|id| !id.starts_with("share:")) {
        return None;
    }
    let mount_point = v.mount_point.as_ref()?;
    let info = platform::volume_info(Path::new(mount_point)).ok()?;
    // An unmounted folder is on its parent's volume, so its mount point no longer matches.
    let same = info.volume_id.as_deref() == detected
        && platform::slashed(&info.mount_root) == *mount_point;
    same.then_some(info)
}

/// Where every known volume can be read from now. A volume of which several parts are mounted,
/// as the shares of a Synology are, has one entry for each.
pub(crate) fn mounts(db: &Db) -> Result<HashMap<String, Vec<VolumeInfo>>> {
    mounts_among(db, &platform::mounted_parts())
}

/// [`mounts`] against a given set of mounted parts; the tests supply their own.
fn mounts_among(db: &Db, mounted: &[VolumeInfo]) -> Result<HashMap<String, Vec<VolumeInfo>>> {
    let mut out: HashMap<String, Vec<VolumeInfo>> = HashMap::new();
    let mut stmt = db
        .conn
        .prepare("SELECT volume_id, detected_id FROM volumes")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let detected: HashMap<String, Option<String>> = rows.collect::<rusqlite::Result<_>>()?;
    for v in list_against(db, mounted)? {
        let id = detected.get(&v.volume_id).cloned().flatten();
        let same = |m: &&VolumeInfo| id.is_some() && m.volume_id == id;
        let mut here: Vec<VolumeInfo> = mounted.iter().filter(same).cloned().collect();
        if here.is_empty() {
            here.extend(probe(&v, id.as_deref()));
        }
        out.insert(v.volume_id, here);
    }
    Ok(out)
}

/// What the user can say about a volume or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Permanent,
    Removable,
    /// Part of the reference set: where the copies that count are kept.
    Reference,
    NotReference,
}

/// Mark a volume. `target` is its ID or any folder on it, which need not have been scanned yet.
pub fn mark(db: &mut Db, target: &str, mark: Mark, agent_version: &str) -> Result<VolumeStatus> {
    let (id, _) = resolve(db, target, agent_version)?;
    match mark {
        Mark::Permanent | Mark::Removable => {
            db.conn.execute(
                "UPDATE volumes SET permanent = ?2 WHERE volume_id = ?1",
                params![id, mark == Mark::Permanent],
            )?;
        }
        Mark::Reference | Mark::NotReference => {
            set_reference(db, &id, "", mark == Mark::Reference)?;
        }
    }
    status(db, &id)
}

/// Say whether one folder and all below it is part of the reference set.
pub fn mark_folder(
    db: &mut Db,
    folder: &Path,
    reference: bool,
    agent_version: &str,
) -> Result<VolumeStatus> {
    let (id, path) = resolve(db, &folder.to_string_lossy(), agent_version)?;
    let Some(path) = path else {
        return Err(refused("name the folder by its path, not by a volume ID"));
    };
    set_reference(db, &id, &path, reference)?;
    status(db, &id)
}

fn set_reference(db: &Db, volume_id: &str, path: &str, reference: bool) -> Result<()> {
    db.conn.execute(
        "DELETE FROM reference_marks WHERE volume_id = ?1 AND path = ?2",
        params![volume_id, path],
    )?;
    // Only a mark that says something new is kept.
    if tree::is_reference(&tree::marks(db)?, volume_id, path) != reference {
        db.conn.execute(
            "INSERT INTO reference_marks (volume_id, path, is_reference) VALUES (?1, ?2, ?3)",
            params![volume_id, path, reference],
        )?;
    }
    crate::figures::outdated(&db.conn)?;
    Ok(())
}

fn status(db: &Db, id: &str) -> Result<VolumeStatus> {
    list(db)?
        .into_iter()
        .find(|v| v.volume_id == id)
        .ok_or_else(|| not_found(format!("no volume {id}")))
}

/// The volume a target names, and the folder on it if it is a path.
fn resolve(db: &mut Db, target: &str, agent_version: &str) -> Result<(String, Option<String>)> {
    let known: i64 = db.conn.query_row(
        "SELECT COUNT(*) FROM volumes WHERE volume_id = ?1",
        params![target],
        |r| r.get(0),
    )?;
    let resolved = if known > 0 {
        (target.to_string(), None)
    } else {
        let path = platform::canonical(Path::new(target)).map_err(|_| {
            not_found(format!(
                "{target} is neither a volume in this database nor a folder"
            ))
        })?;
        let info = platform::volume_info(&path)?;
        if info.volume_id.is_none() {
            // Without an ID of its own it is known by where it is, once it was scanned.
            let here = platform::slashed(&info.mount_root);
            let scanned: Option<String> = db
                .conn
                .query_row(
                    "SELECT volume_id FROM volumes
                     WHERE detected_id IS NULL AND mount_point = ?1
                     ORDER BY last_seen_at DESC LIMIT 1",
                    params![here],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = scanned {
                return Ok((id, Some(info.relative(&path))));
            }
        }
        let Some(detected) = info.volume_id.clone() else {
            return Err(refused(format!(
                "no volume ID found for {}; scan it first, then mark it",
                platform::slashed(&info.mount_root)
            )));
        };
        // Prefer the ID the user scanned this volume under, if they chose one.
        let chosen: Option<String> = db
            .conn
            .query_row(
                "SELECT volume_id FROM volumes WHERE detected_id = ?1
                 ORDER BY last_seen_at DESC LIMIT 1",
                params![detected],
                |r| r.get(0),
            )
            .optional()?;
        let id = chosen.unwrap_or(detected);
        let machine_id = db.machine_id(agent_version)?;
        record(
            &db.conn,
            &Sighting {
                volume_id: &id,
                identified: true,
                info: &info,
                machine_id: &machine_id,
                scan: None,
                at: crate::scan::now_secs(),
            },
        )?;
        (id, Some(info.relative(&path)))
    };
    Ok(resolved)
}

/// The absent volume that `path` was last seen on, to explain why a folder is not there.
pub fn absent_volume_of(db: &Db, path: &Path) -> Result<Option<VolumeStatus>> {
    if !path.is_absolute() {
        return Ok(None);
    }
    let path = platform::slashed(path);
    Ok(list(db)?.into_iter().find(|v| {
        v.state != VolumeState::Connected
            && v.mount_point
                .as_deref()
                .is_some_and(|m| platform::is_within(m, &path))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // The shares of a NAS in a container: parts of one volume, and nothing else of it.
    #[test]
    fn every_mounted_part_of_a_volume_can_be_read_from() {
        let db = Db::open_in_memory().unwrap();
        let part = |name: &str| VolumeInfo {
            volume_id: Some("uuid:1".into()),
            mount_root: PathBuf::from("/shares").join(name),
            prefix: format!("@syno/{name}"),
            label: None,
            filesystem: Some("btrfs".into()),
            capacity: None,
            free: None,
        };
        let parts = [part("Games"), part("Media")];
        let sighting = Sighting {
            volume_id: "uuid:1",
            identified: true,
            info: &parts[1],
            machine_id: "m",
            scan: None,
            at: 1,
        };
        record(&db.conn, &sighting).unwrap();
        let mounts = mounts_among(&db, &parts).unwrap();
        let find = |stored: &str| mounts["uuid:1"].iter().find_map(|m| m.locate(stored));
        let at = |path: &str| Some(PathBuf::from(path));
        assert_eq!(find("@syno/Games/a/b.iso"), at("/shares/Games/a/b.iso"));
        assert_eq!(find("@syno/Media/c.mkv"), at("/shares/Media/c.mkv"));
        assert_eq!(find("@syno/Other/d"), None);
        // The list names the part that was scanned, not whichever is mounted first.
        let shown = list_against(&db, &parts).unwrap();
        assert_eq!(shown[0].mount_point.as_deref(), Some("/shares/Media"));
    }
}
