//! A look at single files the index knows, to see whether they are still there: after a user deleted
//! some of them, without a scan of the whole drive.
//!
//! [`look`] only asks the system, [`settle`] writes what it said into an index: the hub has two, and
//! both hear of it. Nothing is opened, and nothing is found that was not known before.
//!
//! **Gone** is said only of what is missing from a listing of its folder, on a volume that is there
//! before and after. A folder that cannot be listed, a link in the way or a drive that was pulled
//! prove nothing, and what they hide is counted as not reached. When the folder itself is gone,
//! all that was known in it is.
//!
//! A file that **changed** gets a new row without a hash, which the next scan fills. The lists of what is
//! there more than once are mended for the files concerned (`whereabouts::mend`); everything
//! else that is worked out after a scan stays as it is until the next one.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::cleanup::Place;
use crate::db::Db;
use crate::platform::{self, FileMeta, Kind, VolumeInfo};
use crate::store::{self, NewEntry};
use crate::volumes;

/// What was found. Paths are as the index has them.
#[derive(Debug, Default)]
pub struct Look {
    gone: Vec<Place>,
    gone_folders: Vec<Place>,
    changed: Vec<(Place, FileMeta)>,
    pub seen: Seen,
}

/// How many files, for whoever asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    pub same: usize,
    pub gone: usize,
    pub changed: usize,
    /// On another computer, on a drive that is not connected, or in a folder that cannot be read.
    pub not_reached: usize,
}

#[derive(Clone)]
enum Folder {
    There,
    /// The outermost folder that is gone.
    Gone(String),
    Unknown,
}

/// What is known of the folders of one mounted volume.
struct Eyes<'a> {
    volume: &'a VolumeInfo,
    folders: HashMap<String, Folder>,
    names: HashMap<PathBuf, Option<HashSet<OsString>>>,
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

impl Eyes<'_> {
    /// Whether a folder that can be listed does not have this name in it.
    fn lacks(&mut self, path: &Path) -> bool {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        let names = self.names.entry(folder.to_path_buf()).or_insert_with(|| {
            let all = std::fs::read_dir(folder).ok()?;
            all.map(|e| Some(e.ok()?.file_name())).collect()
        });
        names.as_ref().is_some_and(|n| !n.contains(name))
    }

    /// Step by step from the root of the volume, so that no link is followed.
    fn folder(&mut self, path: &str) -> Folder {
        if path.len() <= self.volume.prefix.len() {
            return Folder::There;
        }
        if let Some(known) = self.folders.get(path) {
            return known.clone();
        }
        let above = self.folder(split(path).0);
        let found = match (above, self.volume.locate(path)) {
            (Folder::There, Some(at)) => match platform::stat(&at) {
                Ok(m) if m.kind == Kind::Dir => Folder::There,
                Err(e) if e.kind() == ErrorKind::NotFound && self.lacks(&at) => {
                    Folder::Gone(path.to_string())
                }
                _ => Folder::Unknown,
            },
            (Folder::There, None) => Folder::Unknown,
            (above, _) => above,
        };
        self.folders.insert(path.to_string(), found.clone());
        found
    }
}

/// Look whether these files are still there and unchanged. `db` is the index of this computer.
pub fn look(db: &Db, places: &[Place]) -> Result<Look> {
    let mounts = volumes::mounts(db)?;
    let mut by_volume: HashMap<&str, Vec<&Place>> = HashMap::new();
    let mut once = HashSet::new();
    for place in places.iter().filter(|p| once.insert(*p)) {
        by_volume.entry(&place.0).or_default().push(place);
    }
    let mut out = Look::default();
    for (volume_id, places) in by_volume {
        let mounted = mounts.get(volume_id).map_or(&[][..], Vec::as_slice);
        let mut eyes: Vec<Eyes<'_>> = mounted
            .iter()
            .map(|volume| Eyes {
                volume,
                folders: HashMap::new(),
                names: HashMap::new(),
            })
            .collect();
        let mut found = Look::default();
        for place in &places {
            let eyes = eyes
                .iter_mut()
                .find(|e| e.volume.locate(&place.1).is_some());
            match eyes {
                Some(eyes) => one(db, eyes, place, &mut found)?,
                None => found.seen.not_reached += 1,
            }
        }
        // An empty mount point is left of a drive that was pulled meanwhile.
        let still = |v: &VolumeInfo| {
            platform::volume_info(&v.mount_root)
                .is_ok_and(|now| now.volume_id == v.volume_id && now.mount_root == v.mount_root)
        };
        if !mounted.iter().all(still) {
            out.seen.not_reached += places.len();
            continue;
        }
        out.gone.append(&mut found.gone);
        out.gone_folders.append(&mut found.gone_folders);
        out.changed.append(&mut found.changed);
        out.seen.same += found.seen.same;
        out.seen.gone += found.seen.gone;
        out.seen.changed += found.seen.changed;
        out.seen.not_reached += found.seen.not_reached;
    }
    Ok(out)
}

fn one(db: &Db, eyes: &mut Eyes<'_>, place: &Place, out: &mut Look) -> Result<()> {
    let (volume_id, path) = place;
    let (folder, name) = split(path);
    let row = store::live_entry_at(&db.conn, volume_id, folder, name)?;
    // A list may be older than the index.
    let Some(row) = row.filter(|r| r.kind == "file") else {
        out.seen.gone += 1;
        return Ok(());
    };
    match eyes.folder(folder) {
        Folder::There => {}
        Folder::Unknown => {
            out.seen.not_reached += 1;
            return Ok(());
        }
        Folder::Gone(outermost) => {
            let gone = (volume_id.clone(), outermost);
            if !out.gone_folders.contains(&gone) {
                out.gone_folders.push(gone);
            }
            out.gone.push(place.clone());
            out.seen.gone += 1;
            return Ok(());
        }
    }
    let Some(at) = eyes.volume.locate(path) else {
        out.seen.not_reached += 1;
        return Ok(());
    };
    match platform::stat(&at) {
        // Its owner or its links may have changed: what is in it did not.
        Ok(m)
            if m.kind == Kind::File
                && (m.placeholder || m.size == row.size && Some(m.mtime_ns) == row.mtime_ns) =>
        {
            out.seen.same += 1;
        }
        Ok(m) if m.kind == Kind::File => {
            out.changed.push((place.clone(), m));
            out.seen.changed += 1;
        }
        Ok(_) => out.seen.not_reached += 1,
        Err(e) if e.kind() == ErrorKind::NotFound && eyes.lacks(&at) => {
            out.gone.push(place.clone());
            out.seen.gone += 1;
        }
        Err(_) => out.seen.not_reached += 1,
    }
    Ok(())
}

/// Write what was seen into an index. `alone` says that no scan is filling it: one could write a file
/// that changed at the same time, so those wait for it otherwise.
pub fn settle(db: &mut Db, look: &Look, alone: bool) -> Result<()> {
    let changed = if alone { &look.changed[..] } else { &[] };
    if look.gone.is_empty() && changed.is_empty() {
        return Ok(());
    }
    let tx = db.conn.transaction()?;
    let mut groups: HashSet<i64> = HashSet::new();
    for (volume_id, path) in &look.gone_folders {
        let (above, name) = split(path);
        let Some(row) = store::live_entry_at(&tx, volume_id, above, name)? else {
            continue;
        };
        let (from, to) = (format!("{path}/"), format!("{path}0"));
        let mut stmt = tx.prepare_cached(
            "SELECT DISTINCT f.same FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             JOIN findings f ON f.entry_id = e.entry_id
             WHERE d.volume_id = ?1 AND (d.path = ?2 OR (d.path >= ?3 AND d.path < ?4))
               AND e.deleted_in_scan IS NULL",
        )?;
        let rows = stmt.query_map(params![volume_id, path, from, to], |r| r.get(0))?;
        for same in rows {
            groups.insert(same?);
        }
        let (_, scan) = level_and_scan(&tx, row.entry_id)?;
        store::end_entry(&tx, row.entry_id, scan, "deleted")?;
        store::end_subtree(&tx, volume_id, path, scan, "deleted", row.entry_id)?;
    }
    let ended = look.gone.iter().map(|p| (p, None));
    let ended = ended.chain(changed.iter().map(|(p, m)| (p, Some(m))));
    for ((volume_id, path), now) in ended {
        let (folder, name) = split(path);
        let row = store::live_entry_at(&tx, volume_id, folder, name)?;
        let Some(row) = row.filter(|r| r.kind == "file") else {
            continue;
        };
        let same = "SELECT same FROM findings WHERE entry_id = ?1";
        let same = tx.prepare_cached(same)?;
        groups.extend(first(same, row.entry_id)?);
        let (level, scan) = level_and_scan(&tx, row.entry_id)?;
        let reason = if now.is_some() { "changed" } else { "deleted" };
        store::end_entry(&tx, row.entry_id, scan, reason)?;
        if let Some(meta) = now {
            let entry: NewEntry<'_> =
                crate::scan::new_entry(volume_id, scan, row.dir_id, name, meta, level);
            store::insert_entry(&tx, &entry)?;
        }
    }
    crate::whereabouts::mend(&tx, &groups)?;
    crate::siblings::outdated(&tx)?;
    crate::alike::outdated(&tx)?;
    crate::figures::outdated(&tx)?;
    Ok(tx.commit()?)
}

fn first(mut stmt: rusqlite::CachedStatement<'_>, entry: i64) -> Result<Option<i64>> {
    Ok(stmt.query_row([entry], |r| r.get(0)).optional()?)
}

fn level_and_scan(conn: &Connection, entry: i64) -> Result<(u8, i64)> {
    let sql = "SELECT scan_level, last_scan FROM entries WHERE entry_id = ?1";
    let mut stmt = conn.prepare_cached(sql)?;
    Ok(stmt.query_row([entry], |r| Ok((r.get(0)?, r.get(1)?)))?)
}
