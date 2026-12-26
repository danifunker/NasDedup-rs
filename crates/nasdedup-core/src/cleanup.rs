//! Cleanup lists: files the user picked to be rid of, and what has to be true before one may go.
//! Nothing here touches a file. A list becomes a script (`nasdedup_controller::script`) the user
//! runs, which checks all of it again.
//!
//! A file goes for one of three reasons ([`Reason`]): an identical copy stays, or another version
//! of the same song, video or picture does, which the user chose, or it is junk and nothing has to.
//! The copy or version that stays is never on the list itself.
//!
//! The hub keeps its lists in its own index and looks the files up in the combined one, which is
//! made again at will. So both are asked for: `lists` has the lists, `index` the files.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error;
use crate::tree::join;
use crate::whereabouts::{copies, has_findings, Also, FileCopy};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupList {
    pub list_id: i64,
    pub name: String,
    pub made_at: i64,
    pub files: u64,
    pub bytes: u64,
}

/// A file as a cleanup or the review names it.
pub type Place = (String, String);

/// Why a file may go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// An identical copy stays.
    #[default]
    Same,
    /// Another version stays.
    Alike,
    /// Nothing has to stay.
    Junk,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::Same => "same",
            Reason::Alike => "alike",
            Reason::Junk => "junk",
        }
    }
}

/// A file or folder for a list, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Pick {
    pub place: Place,
    pub reason: Reason,
    /// The version that stays, for [`Reason::Alike`].
    pub stays: Option<Place>,
    /// A whole folder, for [`Reason::Junk`] only.
    pub folder: bool,
}

/// Why a file on a list cannot go now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Obstacle {
    /// It is not in the index any more, or has no copy since it changed.
    Gone,
    /// It or its copies were not read in full.
    NotCertain,
    /// Every copy is on the list as well.
    LastCopy,
    /// The version that was to stay is not in the index any more.
    NoOther,
    /// It is on the hub, and what would stay is only on a computer: that is no backup of it.
    NotOnHub,
    /// A sync program would remove it everywhere else as well, the copy that stays included.
    Synced,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanupItem {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    pub reason: Reason,
    pub folder: bool,
    /// The file, and the copies that stay, any of which will do; none for junk. Of a folder, its
    /// size is that of all in it and its date that of the newest file.
    pub go: std::result::Result<Box<(FileCopy, Vec<FileCopy>)>, Obstacle>,
    pub entry_id: Option<i64>,
}

/// The live file at a place: its ID and what it takes on disk.
fn find(db: &Db, volume: &str, path: &str) -> Result<Option<(i64, u64)>> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut stmt = db.conn.prepare_cached(
        "SELECT e.entry_id, COALESCE(e.allocated_size, e.size)
         FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
         WHERE d.volume_id = ?1 AND d.path = ?2 AND e.name = ?3 AND e.kind = 'file'
           AND e.deleted_in_scan IS NULL",
    )?;
    let found = stmt.query_row(params![volume, folder, name], |r| {
        Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64))
    });
    Ok(found.optional()?)
}

/// The files on a list.
pub fn places(db: &Db, list: i64) -> Result<Vec<Place>> {
    let mut stmt = db.conn.prepare(
        "SELECT volume_id, path FROM cleanup_items WHERE list_id = ?1 ORDER BY volume_id, path",
    )?;
    let rows = stmt.query_map([list], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What a list has, as it was picked.
pub fn picks(db: &Db, list: i64) -> Result<Vec<Pick>> {
    let mut stmt = db.conn.prepare(
        "SELECT volume_id, path, reason, stays_volume, stays_path, is_folder
         FROM cleanup_items WHERE list_id = ?1 ORDER BY volume_id, path",
    )?;
    let rows = stmt.query_map([list], |r| {
        let stays: Option<String> = r.get(3)?;
        Ok(Pick {
            place: (r.get(0)?, r.get(1)?),
            reason: match r.get_ref(2)?.as_str()? {
                "alike" => Reason::Alike,
                "junk" => Reason::Junk,
                _ => Reason::Same,
            },
            stays: stays.zip(r.get(4)?),
            folder: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every list, the newest first.
pub fn lists(db: &Db) -> Result<Vec<CleanupList>> {
    lists_in(db, db)
}

/// [`lists`], with the files looked up in `index`.
pub fn lists_in(lists: &Db, index: &Db) -> Result<Vec<CleanupList>> {
    lists_among(lists, &[index])
}

/// [`lists`], with each file looked up in the first of these that has it.
pub fn lists_among(lists: &Db, indexes: &[&Db]) -> Result<Vec<CleanupList>> {
    let sql = "SELECT list_id, name, made_at FROM cleanup_lists ORDER BY list_id DESC";
    let mut stmt = lists.conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok(CleanupList {
            list_id: r.get(0)?,
            name: r.get(1)?,
            made_at: r.get(2)?,
            files: 0,
            bytes: 0,
        })
    })?;
    let mut out: Vec<CleanupList> = rows.collect::<rusqlite::Result<_>>()?;
    for list in &mut out {
        for p in picks(lists, list.list_id)? {
            let (volume, path) = &p.place;
            list.files += u64::from(!p.folder);
            for index in indexes {
                let found = match p.folder {
                    true => whole_folder(index, volume, path)?.map(|f| (f.0, f.1.size)),
                    false => find(index, volume, path)?.map(|f| (0, f.1)),
                };
                if let Some((files, bytes)) = found {
                    list.files += files;
                    list.bytes += bytes;
                    break;
                }
            }
        }
    }
    Ok(out)
}

pub fn create(db: &Db, name: &str) -> Result<i64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    db.conn.execute(
        "INSERT INTO cleanup_lists (name, made_at) VALUES (?1, ?2)",
        params![name, now.as_secs() as i64],
    )?;
    Ok(db.conn.last_insert_rowid())
}

pub fn rename(db: &Db, list: i64, name: &str) -> Result<()> {
    let sql = "UPDATE cleanup_lists SET name = ?2 WHERE list_id = ?1";
    match db.conn.execute(sql, params![list, name])? {
        0 => Err(error::not_found("this cleanup list is gone")),
        _ => Ok(()),
    }
}

/// Forget a list. The files on it stay where they are.
pub fn remove(db: &mut Db, list: i64) -> Result<()> {
    let tx = db.conn.transaction()?;
    tx.execute("DELETE FROM cleanup_items WHERE list_id = ?1", [list])?;
    tx.execute("DELETE FROM cleanup_lists WHERE list_id = ?1", [list])?;
    Ok(tx.commit()?)
}

/// Put files that have an identical copy on a list, or take any files off it.
pub fn pick(db: &mut Db, list: i64, places: &[Place], on: bool) -> Result<()> {
    if on {
        let of = |place: &Place| Pick {
            place: place.clone(),
            ..Pick::default()
        };
        return add(db, list, &places.iter().map(of).collect::<Vec<_>>());
    }
    let tx = db.conn.transaction()?;
    for (volume, path) in places {
        tx.prepare_cached(
            "DELETE FROM cleanup_items WHERE list_id = ?1 AND volume_id = ?2 AND path = ?3",
        )?
        .execute(params![list, volume, path])?;
    }
    Ok(tx.commit()?)
}

/// Put files on a list for whatever reason. One that is there already gets the new reason.
pub fn add(db: &mut Db, list: i64, picks: &[Pick]) -> Result<()> {
    let tx = db.conn.transaction()?;
    for p in picks {
        if p.folder && (p.reason != Reason::Junk || p.place.1.is_empty()) {
            return Err(error::refused("only a folder of junk goes as a whole"));
        }
        if p.stays.as_ref() == Some(&p.place) {
            return Err(error::refused("a file cannot stay in place of itself"));
        }
        let (volume, path) = p.stays.clone().unzip();
        tx.prepare_cached(
            "INSERT INTO cleanup_items (list_id, volume_id, path, reason, stays_volume, stays_path,
                 is_folder) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (list_id, volume_id, path) DO UPDATE SET reason = excluded.reason,
                 stays_volume = excluded.stays_volume, stays_path = excluded.stays_path,
                 is_folder = excluded.is_folder",
        )?
        .execute(params![
            list,
            p.place.0,
            p.place.1,
            p.reason.as_str(),
            volume,
            path,
            p.folder
        ])?;
    }
    Ok(tx.commit()?)
}

/// The live files of a folder and all below it.
pub fn files_in(index: &Db, volume: &str, folder: &str) -> Result<Vec<Place>> {
    let mut stmt = index.conn.prepare(&format!(
        "SELECT d.path, e.name FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
         WHERE {BELOW} AND e.kind = 'file' AND e.deleted_in_scan IS NULL
           AND +e.parent_entry IS NULL ORDER BY d.path, e.name"
    ))?;
    let rows = stmt.query_map(params![volume, folder], |r| {
        let (folder, name): (String, String) = (r.get(0)?, r.get(1)?);
        Ok((volume.to_string(), join(&folder, &name)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `?2` and every folder in it; a zero comes right after the slash.
const BELOW: &str = "d.volume_id = ?1
    AND (?2 = '' OR d.path = ?2 OR (d.path > ?2 || '/' AND d.path < ?2 || '0'))";

/// How many files a folder has, and the folder as if it were one.
fn whole_folder(index: &Db, volume: &str, path: &str) -> Result<Option<(u64, FileCopy)>> {
    // One that was only counted is an entry of the folder it is in.
    let (above, name) = path.rsplit_once('/').unwrap_or(("", path));
    let sql = format!(
        "SELECT SUM(n), SUM(bytes), MAX(newest) FROM (
             SELECT 1 AS n, e.size AS bytes, e.mtime_ns AS newest
             FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             WHERE {BELOW} AND e.kind = 'file' AND e.deleted_in_scan IS NULL
               AND +e.parent_entry IS NULL
             UNION ALL
             SELECT e.rollup_files, e.rollup_bytes, s.started_at * 1000000000
             FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             LEFT JOIN scans s ON s.scan_id = e.last_scan
             WHERE e.rollup_bytes IS NOT NULL AND e.deleted_in_scan IS NULL
               AND ({BELOW} OR (d.volume_id = ?1 AND d.path = ?3 AND e.name = ?4)))"
    );
    let all: (Option<i64>, Option<i64>, Option<i64>) = index
        .conn
        .prepare_cached(&sql)?
        .query_row(params![volume, path, above, name], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let Some(files) = all.0.filter(|n| *n > 0) else {
        return Ok(None);
    };
    let folder = FileCopy {
        also: None,
        on_hub: false,
        volume_id: volume.to_string(),
        path: path.to_string(),
        size: all.1.unwrap_or(0).max(0) as u64,
        mtime_ns: all.2,
        hash: None,
        sample: None,
        entry_id: None,
    };
    Ok(Some((files as u64, folder)))
}

/// Files of an index that may be of several computers, by what `with` asks of `e`, an entry.
fn every(index: &Db, with: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<FileCopy>> {
    let hub = index.meta(crate::sync::OWN)?;
    let own = match index.meta(crate::sync::VIEWER)?.or(hub.clone()) {
        Some(id) => Some(id),
        None => index.meta("machine_id")?,
    };
    let mut stmt = index.conn.prepare_cached(&format!(
        "SELECT e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.content_hash, e.entry_id,
                v.last_machine_id, m.hostname, v.mount_point, v.filesystem
         FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
         JOIN volumes v ON v.volume_id = e.volume_id
         LEFT JOIN machines m ON m.machine_id = v.last_machine_id
         WHERE {with} AND e.kind = 'file' AND e.deleted_in_scan IS NULL
           AND +e.parent_entry IS NULL
         ORDER BY e.volume_id, d.path, e.name LIMIT 200"
    ))?;
    let rows = stmt.query_map(args, |r| {
        let (volume_id, folder, name): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let path = join(&folder, &name);
        let machine: Option<String> = r.get(7)?;
        let on_hub = hub.is_some() && machine == hub;
        let also = match machine == own {
            true => None,
            false => Some(Also {
                computer: Some(r.get::<_, Option<String>>(8)?.unwrap_or_default()),
                volume_id: volume_id.clone(),
                mount_point: r.get(9)?,
                filesystem: r.get(10)?,
                path: path.clone(),
            }),
        };
        Ok(FileCopy {
            also,
            on_hub,
            volume_id,
            path,
            size: r.get::<_, i64>(3)?.max(0) as u64,
            mtime_ns: r.get(4)?,
            hash: r.get(5)?,
            sample: None,
            entry_id: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every live file with these contents.
pub(crate) fn with_contents(index: &Db, hash: &[u8]) -> Result<Vec<FileCopy>> {
    every(index, "e.content_hash = ?1", &[&hash])
}

fn one(index: &Db, entry_id: i64) -> Result<Option<FileCopy>> {
    Ok(every(index, "e.entry_id = ?1", &[&entry_id])?.pop())
}

/// A file, and all that are the same or seem to be.
fn with_copies(index: &Db, entry_id: i64) -> Result<Vec<FileCopy>> {
    if has_findings(index)? {
        return copies(index, entry_id);
    }
    let Some(own) = one(index, entry_id)? else {
        return Ok(Vec::new());
    };
    let mut others = match &own.hash {
        Some(hash) => every(index, "e.content_hash = ?1", &[hash])?,
        None => Vec::new(),
    };
    others.retain(|c| c.entry_id != own.entry_id);
    // What is on the same machine as the index comes first.
    others.sort_by_key(|c| c.also.is_some());
    Ok(std::iter::once(own).chain(others).collect())
}

/// Each file on a list, with the copy that stays when it goes. That one is never on the list
/// itself, and both were read in full.
pub fn items(db: &Db, list: i64) -> Result<Vec<CleanupItem>> {
    items_in(db, db, list)
}

/// [`items`], with the files looked up in `index`.
pub fn items_in(lists: &Db, index: &Db, list: i64) -> Result<Vec<CleanupItem>> {
    items_among(lists, &[index], list)
}

/// [`items`], each looked up in the first of these that has it: a computer knows its own files
/// better than its copy of the hub's index does.
pub fn items_among(lists: &Db, indexes: &[&Db], list: i64) -> Result<Vec<CleanupItem>> {
    let all = picks(lists, list)?;
    let picked: HashSet<&Place> = all.iter().map(|p| &p.place).collect();
    let mut out = Vec::new();
    for p in &all {
        let (volume_id, path) = p.place.clone();
        let mut index = indexes[0];
        for other in indexes {
            let sql = "SELECT EXISTS (SELECT 1 FROM entries WHERE volume_id = ?1)";
            if other
                .conn
                .prepare_cached(sql)?
                .query_row([&volume_id], |r| r.get(0))?
            {
                index = other;
                break;
            }
        }
        let mut item = CleanupItem {
            volume_id,
            path,
            bytes: 0,
            reason: p.reason,
            folder: p.folder,
            go: Err(Obstacle::Gone),
            entry_id: None,
        };
        if synced(index, p)? {
            item.go = Err(Obstacle::Synced);
            let (volume, path) = &p.place;
            if p.folder {
                item.bytes = whole_folder(index, volume, path)?.map_or(0, |f| f.1.size);
            } else if let Some((entry_id, bytes)) = find(index, volume, path)? {
                (item.bytes, item.entry_id) = (bytes, Some(entry_id));
            }
        } else if p.folder {
            if let Some((_, folder)) = whole_folder(index, &item.volume_id, &item.path)? {
                item.bytes = folder.size;
                let v =
                    "SELECT m.hostname, v.mount_point, v.filesystem, v.last_machine_id = COALESCE(
                                (SELECT value FROM meta WHERE key = 'own_machine'), '')
                         FROM volumes v LEFT JOIN machines m ON m.machine_id = v.last_machine_id
                         WHERE v.volume_id = ?1 AND v.last_machine_id <> COALESCE(
                             (SELECT value FROM meta WHERE key = 'viewer_machine'),
                             (SELECT value FROM meta WHERE key = 'own_machine'),
                             (SELECT value FROM meta WHERE key = 'machine_id'), '')";
                let also = index.conn.query_row(v, [&item.volume_id], |r| {
                    let also = Also {
                        computer: Some(r.get::<_, Option<String>>(0)?.unwrap_or_default()),
                        volume_id: item.volume_id.clone(),
                        mount_point: r.get(1)?,
                        filesystem: r.get(2)?,
                        path: item.path.clone(),
                    };
                    Ok((also, r.get(3)?))
                });
                let (also, on_hub) = also.optional()?.unzip();
                let folder = FileCopy {
                    also,
                    on_hub: on_hub.unwrap_or(false),
                    ..folder
                };
                item.go = Ok(Box::new((folder, Vec::new())));
            }
        } else if let Some((entry_id, bytes)) = find(index, &item.volume_id, &item.path)? {
            (item.bytes, item.entry_id) = (bytes, Some(entry_id));
            item.go = go(index, p, entry_id, &picked)?;
        }
        out.push(item);
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    Ok(out)
}

/// Whether something is in a folder that a sync program keeps in step, or has one in it.
fn synced(index: &Db, p: &Pick) -> Result<bool> {
    let (volume, path) = &p.place;
    let above = path.rsplit_once('/').map_or("", |(above, _)| above);
    let asked = |with: &str, at: &str| -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM dirs d WHERE {with} AND d.sync_provider IS NOT NULL)"
        );
        let mut stmt = index.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params![volume, at], |r| r.get(0))?)
    };
    Ok(asked("d.volume_id = ?1 AND d.path = ?2", above)? || p.folder && asked(BELOW, path)?)
}

type Go = std::result::Result<Box<(FileCopy, Vec<FileCopy>)>, Obstacle>;

fn go(index: &Db, p: &Pick, entry_id: i64, picked: &HashSet<&Place>) -> Result<Go> {
    if p.reason == Reason::Same {
        let mut known = with_copies(index, entry_id)?.into_iter();
        return Ok(match known.next() {
            Some(own) => stays(own, known, picked),
            None => Err(Obstacle::Gone),
        });
    }
    let Some(own) = one(index, entry_id)? else {
        return Ok(Err(Obstacle::Gone));
    };
    let Some(other) = &p.stays else {
        return Ok(match p.reason {
            Reason::Junk => Ok(Box::new((own, Vec::new()))),
            _ => Err(Obstacle::NoOther),
        });
    };
    if picked.contains(other) {
        return Ok(Err(Obstacle::LastCopy));
    }
    let there = match find(index, &other.0, &other.1)? {
        Some((id, _)) => one(index, id)?,
        None => None,
    };
    Ok(match there {
        None => Err(Obstacle::NoOther),
        Some(there) if own.hash.is_none() || there.hash.is_none() => Err(Obstacle::NotCertain),
        Some(there) if own.on_hub && !there.on_hub => Err(Obstacle::NotOnHub),
        Some(there) => Ok(Box::new((own, vec![there]))),
    })
}

fn stays(own: FileCopy, others: impl Iterator<Item = FileCopy>, picked: &HashSet<&Place>) -> Go {
    let (mut any, mut left, mut stay) = (false, false, Vec::new());
    for c in others {
        any = true;
        let on_list = c.also.is_none() && picked.contains(&(c.volume_id.clone(), c.path.clone()));
        if on_list {
            continue;
        }
        left = true;
        if own.hash.is_some() && c.hash == own.hash {
            stay.push(c);
        }
    }
    if own.on_hub && !stay.is_empty() {
        stay.retain(|c| c.on_hub);
        if stay.is_empty() {
            return Err(Obstacle::NotOnHub);
        }
    }
    if !stay.is_empty() {
        return Ok(Box::new((own, stay)));
    }
    Err(match (any, left) {
        (false, _) => Obstacle::Gone,
        (_, false) => Obstacle::LastCopy,
        _ => Obstacle::NotCertain,
    })
}
