//! Looking at a single file of the index, for a person who wants to see it before deciding: the
//! file itself, read only and never through a link, or the very small copy that is kept of a picture,
//! which is there even when the picture is on another computer.

use std::fs::File;
use std::path::PathBuf;

use anyhow::Result;
use rusqlite::{params, OptionalExtension};

use crate::db::Db;
use crate::platform;
use crate::volumes;

/// The live file at a place of the index, if this machine has it: where it is now.
pub fn find(db: &Db, volume: &str, path: &str) -> Result<Option<PathBuf>> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let known: bool = db.conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             WHERE d.volume_id = ?1 AND d.path = ?2 AND e.name = ?3 AND e.kind = 'file'
               AND e.deleted_in_scan IS NULL)",
        params![volume, folder, name],
        |r| r.get(0),
    )?;
    if !known {
        return Ok(None);
    }
    let mounts = volumes::mounts(db)?;
    let mounts = mounts.get(volume).into_iter().flatten();
    // A folder on the way may have become a link since.
    let is_itself = |p: &PathBuf| {
        let above = p.parent().and_then(|a| platform::canonical(a).ok());
        let plain = above.is_some_and(|a| Some(a.as_path()) == p.parent());
        plain && platform::stat(p).is_ok_and(|m| m.kind == platform::Kind::File)
    };
    Ok(mounts.filter_map(|m| m.locate(path)).find(is_itself))
}

/// [`find`], opened, with its size.
pub fn open(db: &Db, volume: &str, path: &str) -> Result<Option<(File, u64)>> {
    let Some(at) = find(db, volume, path)? else {
        return Ok(None);
    };
    let Ok(file) = platform::open_read(&at) else {
        return Ok(None);
    };
    let size = file.metadata()?.len();
    Ok(Some((file, size)))
}

/// The very small copy of a picture, as a BMP of 32 by 32.
pub fn tiny(db: &Db, volume: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let print: Option<Vec<u8>> = db
        .conn
        .query_row(
            "SELECT l.print FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             JOIN looks l ON l.content_hash = e.content_hash AND l.kind = 'photo'
             WHERE d.volume_id = ?1 AND d.path = ?2 AND e.name = ?3
               AND e.deleted_in_scan IS NULL",
            params![volume, folder, name],
            |r| r.get(0),
        )
        .optional()?;
    let print = print.map(|p| crate::handler::print_from(&p));
    Ok(print.and_then(|p| crate::photos::tiny_bmp(&p)))
}
