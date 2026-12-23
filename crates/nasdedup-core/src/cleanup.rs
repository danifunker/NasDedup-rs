//! Cleanup lists: files the user picked to be rid of, and what has to be true before one may go.
//! Nothing here touches a file. A list becomes a script (`nasdedup_controller::script`) the user
//! runs, which checks all of it again.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::Db;
use crate::error;
use crate::whereabouts::{copies, FileCopy};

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
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanupItem {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    /// The file, and the copies that stay, any of which will do.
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

/// Every list, the newest first.
pub fn lists(db: &Db) -> Result<Vec<CleanupList>> {
    let sql = "SELECT list_id, name, made_at FROM cleanup_lists ORDER BY list_id DESC";
    let mut stmt = db.conn.prepare(sql)?;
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
        for (volume, path) in places(db, list.list_id)? {
            list.files += 1;
            list.bytes += find(db, &volume, &path)?.map_or(0, |f| f.1);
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

/// Put files on a list, or take them off it.
pub fn pick(db: &mut Db, list: i64, places: &[Place], on: bool) -> Result<()> {
    let tx = db.conn.transaction()?;
    let sql = match on {
        true => {
            "INSERT INTO cleanup_items (list_id, volume_id, path) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING"
        }
        false => "DELETE FROM cleanup_items WHERE list_id = ?1 AND volume_id = ?2 AND path = ?3",
    };
    for (volume, path) in places {
        tx.prepare_cached(sql)?
            .execute(params![list, volume, path])?;
    }
    Ok(tx.commit()?)
}

/// Each file on a list, with the copy that stays when it goes. That one is never on the list
/// itself, and both were read in full.
pub fn items(db: &Db, list: i64) -> Result<Vec<CleanupItem>> {
    let all = places(db, list)?;
    let picked: HashSet<&Place> = all.iter().collect();
    let mut out = Vec::new();
    for place in &all {
        let (volume_id, path) = place.clone();
        let found = find(db, &volume_id, &path)?;
        let mut item = CleanupItem {
            volume_id,
            path,
            bytes: found.map_or(0, |f| f.1),
            go: Err(Obstacle::Gone),
            entry_id: found.map(|f| f.0),
        };
        if let Some((entry_id, _)) = found {
            let mut known = copies(db, entry_id)?.into_iter();
            if let Some(own) = known.next() {
                item.go = stays(own, known, &picked);
            }
        }
        out.push(item);
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    Ok(out)
}

fn stays(
    own: FileCopy,
    others: impl Iterator<Item = FileCopy>,
    picked: &HashSet<&Place>,
) -> std::result::Result<Box<(FileCopy, Vec<FileCopy>)>, Obstacle> {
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
    if !stay.is_empty() {
        return Ok(Box::new((own, stay)));
    }
    Err(match (any, left) {
        (false, _) => Obstacle::Gone,
        (_, false) => Obstacle::LastCopy,
        _ => Obstacle::NotCertain,
    })
}
