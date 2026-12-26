//! The SQL the scanner runs. Kept apart from the walk so the statements stay
//! portable and easy to audit: nothing here deletes a row from `entries`.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row as SqlRow};

use crate::rules::TagDef;

/// A stored entry, as much of it as a delta scan compares.
#[derive(Debug, Clone)]
pub struct Row {
    pub entry_id: i64,
    pub dir_id: i64,
    pub name: String,
    pub kind: String,
    pub size: u64,
    pub mtime_ns: Option<i64>,
    pub ctime_ns: Option<i64>,
    pub file_id: Option<String>,
    pub nlink: Option<u64>,
    pub allocated: Option<u64>,
    pub detected_type: Option<String>,
    pub content_hash: Option<Vec<u8>>,
    pub crc32: Option<u32>,
    pub deleted_in_scan: Option<i64>,
}

const ROW_COLUMNS: &str = "entry_id, dir_id, name, kind, size, mtime_ns, ctime_ns, file_id, \
                           detected_type, content_hash, crc32, deleted_in_scan, nlink, \
                           allocated_size";

fn row_from(r: &SqlRow<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        entry_id: r.get(0)?,
        dir_id: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        size: r.get::<_, i64>(4)? as u64,
        mtime_ns: r.get(5)?,
        ctime_ns: r.get(6)?,
        file_id: r.get(7)?,
        detected_type: r.get(8)?,
        content_hash: r.get(9)?,
        crc32: r.get::<_, Option<i64>>(10)?.map(|c| c as u32),
        deleted_in_scan: r.get(11)?,
        nlink: r.get::<_, Option<i64>>(12)?.map(|n| n as u64),
        allocated: r.get::<_, Option<i64>>(13)?.map(|n| n as u64),
    })
}

/// Everything one `entries` row is written from.
#[derive(Debug, Clone, Default)]
pub struct NewEntry<'a> {
    pub volume_id: &'a str,
    pub dir_id: i64,
    pub name: &'a str,
    pub kind: &'a str,
    pub size: u64,
    pub allocated: Option<u64>,
    pub mtime_ns: Option<i64>,
    pub ctime_ns: Option<i64>,
    pub created_ns: Option<i64>,
    pub file_id: Option<&'a str>,
    pub nlink: Option<u64>,
    pub owner: Option<&'a str>,
    pub detected_type: Option<&'a str>,
    pub content_hash: Option<&'a [u8]>,
    pub crc32: Option<u32>,
    pub scan_level: u8,
    pub scan: i64,
    pub note: Option<&'a str>,
}

/// Interned directory paths for one volume.
pub struct Dirs {
    volume_id: String,
    cache: HashMap<String, i64>,
}

impl Dirs {
    pub fn new(volume_id: &str) -> Self {
        Dirs {
            volume_id: volume_id.to_string(),
            cache: HashMap::new(),
        }
    }

    pub fn id(&mut self, conn: &Connection, path: &str) -> Result<i64> {
        if let Some(id) = self.cache.get(path) {
            return Ok(*id);
        }
        conn.execute(
            "INSERT INTO dirs (volume_id, path) VALUES (?1, ?2)
             ON CONFLICT (volume_id, path) DO NOTHING",
            params![self.volume_id, path],
        )?;
        let id: i64 = conn.query_row(
            "SELECT dir_id FROM dirs WHERE volume_id = ?1 AND path = ?2",
            params![self.volume_id, path],
            |r| r.get(0),
        )?;
        // The cache only ever holds paths walked in this scan, so it stays bounded by the tree.
        self.cache.insert(path.to_string(), id);
        Ok(id)
    }
}

/// Label a folder with the service that syncs it, or clear a label that no longer holds.
pub fn set_sync_provider(
    conn: &Connection,
    volume_id: &str,
    path: &str,
    provider: Option<&str>,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE dirs SET sync_provider = ?3
         WHERE volume_id = ?1 AND path = ?2
           AND COALESCE(sync_provider, '') <> COALESCE(?3, '')",
    )?
    .execute(params![volume_id, path, provider])?;
    Ok(())
}

pub fn dir_path(conn: &Connection, dir_id: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT path FROM dirs WHERE dir_id = ?1",
        params![dir_id],
        |r| r.get(0),
    )?)
}

/// The live entries directly inside one directory, by name.
pub fn live_children(conn: &Connection, dir_id: i64) -> Result<HashMap<String, Row>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ROW_COLUMNS} FROM entries
         WHERE dir_id = ?1 AND deleted_in_scan IS NULL AND parent_entry IS NULL"
    ))?;
    let rows = stmt.query_map(params![dir_id], row_from)?;
    let mut out = HashMap::new();
    for row in rows {
        let row = row?;
        out.insert(row.name.clone(), row);
    }
    Ok(out)
}

pub fn live_entry(conn: &Connection, dir_id: i64, name: &str) -> Result<Option<Row>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ROW_COLUMNS} FROM entries
         WHERE dir_id = ?1 AND name = ?2 AND deleted_in_scan IS NULL AND parent_entry IS NULL"
    ))?;
    Ok(stmt.query_row(params![dir_id, name], row_from).optional()?)
}

/// The content hash of one entry.
pub fn content_of(conn: &Connection, entry_id: i64) -> Result<Option<[u8; 32]>> {
    let hash: Option<Vec<u8>> = conn
        .prepare_cached("SELECT content_hash FROM entries WHERE entry_id = ?1")?
        .query_row(params![entry_id], |r| r.get(0))?;
    Ok(hash.and_then(|h| h.try_into().ok()))
}

/// [`live_entry`] by folder path, without interning a folder that is not there yet.
pub fn live_entry_at(
    conn: &Connection,
    volume_id: &str,
    dir: &str,
    name: &str,
) -> Result<Option<Row>> {
    let dir_id: Option<i64> = conn
        .query_row(
            "SELECT dir_id FROM dirs WHERE volume_id = ?1 AND path = ?2",
            params![volume_id, dir],
            |r| r.get(0),
        )
        .optional()?;
    match dir_id {
        Some(id) => live_entry(conn, id, name),
        None => Ok(None),
    }
}

/// The names of the live folders directly inside one directory.
pub fn live_folders_in(conn: &Connection, volume_id: &str, dir: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.name FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
         WHERE d.volume_id = ?1 AND d.path = ?2 AND e.kind = 'dir' AND e.name <> ''
           AND e.deleted_in_scan IS NULL AND e.parent_entry IS NULL
         ORDER BY e.name",
    )?;
    let names = stmt.query_map(params![volume_id, dir], |r| r.get(0))?;
    Ok(names.collect::<rusqlite::Result<_>>()?)
}

/// A file with this ID, size and mtime that is live or was ended by this very scan.
pub fn find_by_file_id(
    conn: &Connection,
    volume_id: &str,
    file_id: &str,
    size: u64,
    mtime_ns: i64,
    scan: i64,
) -> Result<Option<Row>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ROW_COLUMNS} FROM entries
         WHERE volume_id = ?1 AND file_id = ?2 AND kind = 'file' AND parent_entry IS NULL
           AND size = ?3 AND mtime_ns = ?4
           AND (deleted_in_scan IS NULL OR (deleted_in_scan = ?5 AND end_reason = 'deleted'))
         ORDER BY (content_hash IS NULL), entry_id DESC
         LIMIT 1"
    ))?;
    Ok(stmt
        .query_row(
            params![volume_id, file_id, size as i64, mtime_ns, scan],
            row_from,
        )
        .optional()?)
}

pub fn insert_entry(conn: &Connection, e: &NewEntry<'_>) -> Result<i64> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO entries (volume_id, dir_id, name, kind, size, allocated_size, mtime_ns,
             ctime_ns, file_id, nlink, owner, detected_type, content_hash, crc32, scan_level,
             first_scan, last_scan, note, created_ns)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16, ?17,
             ?18)",
    )?;
    stmt.execute(params![
        e.volume_id,
        e.dir_id,
        e.name,
        e.kind,
        e.size as i64,
        e.allocated.map(|v| v as i64),
        e.mtime_ns,
        e.ctime_ns,
        e.file_id,
        e.nlink.map(|v| v as i64),
        e.owner,
        e.detected_type,
        e.content_hash,
        e.crc32.map(|v| v as i64),
        e.scan_level,
        e.scan,
        e.note,
        e.created_ns,
    ])?;
    Ok(conn.last_insert_rowid())
}

/// Rewrite a live row in place: same path, same content, new metadata.
pub fn update_entry(conn: &Connection, entry_id: i64, e: &NewEntry<'_>) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "UPDATE entries SET size = ?2, allocated_size = ?3, mtime_ns = ?4, ctime_ns = ?5,
             file_id = ?6, nlink = ?7, owner = ?8, detected_type = ?9, content_hash = ?10,
             crc32 = ?11, scan_level = ?12, last_scan = ?13, note = ?14,
             created_ns = ?15
         WHERE entry_id = ?1",
    )?;
    stmt.execute(params![
        entry_id,
        e.size as i64,
        e.allocated.map(|v| v as i64),
        e.mtime_ns,
        e.ctime_ns,
        e.file_id,
        e.nlink.map(|v| v as i64),
        e.owner,
        e.detected_type,
        e.content_hash,
        e.crc32.map(|v| v as i64),
        e.scan_level,
        e.scan,
        e.note,
        e.created_ns,
    ])?;
    Ok(())
}

/// A row that stands as it is. One from before created dates were kept gets its date now.
pub fn touch(
    conn: &Connection,
    entry_id: i64,
    scan: i64,
    level: u8,
    created_ns: Option<i64>,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE entries SET last_scan = ?2, scan_level = ?3,
             created_ns = COALESCE(created_ns, ?4)
         WHERE entry_id = ?1",
    )?
    .execute(params![entry_id, scan, level, created_ns])?;
    Ok(())
}

/// End a live row. Returns false when it had already been ended.
pub fn end_entry(conn: &Connection, entry_id: i64, scan: i64, reason: &str) -> Result<bool> {
    let n = conn
        .prepare_cached(
            "UPDATE entries SET deleted_in_scan = ?2, end_reason = ?3
             WHERE entry_id = ?1 AND deleted_in_scan IS NULL",
        )?
        .execute(params![entry_id, scan, reason])?;
    Ok(n > 0)
}

pub fn set_end_reason(conn: &Connection, entry_id: i64, reason: &str) -> Result<()> {
    conn.execute(
        "UPDATE entries SET end_reason = ?2 WHERE entry_id = ?1",
        params![entry_id, reason],
    )?;
    Ok(())
}

/// End every live entry inside directory `path` and below it; `keep` is spared.
pub fn end_subtree(
    conn: &Connection,
    volume_id: &str,
    path: &str,
    scan: i64,
    reason: &str,
    keep: i64,
) -> Result<usize> {
    // '0' is the character after '/', so [path/, path0) is exactly the paths below `path`.
    let (lo, hi) = (format!("{path}/"), format!("{path}0"));
    let n = if path.is_empty() {
        conn.execute(
            "UPDATE entries SET deleted_in_scan = ?2, end_reason = ?3
             WHERE volume_id = ?1 AND deleted_in_scan IS NULL AND entry_id <> ?4",
            params![volume_id, scan, reason, keep],
        )?
    } else {
        conn.execute(
            "UPDATE entries SET deleted_in_scan = ?2, end_reason = ?3
             WHERE deleted_in_scan IS NULL AND entry_id <> ?4 AND dir_id IN (
                 SELECT dir_id FROM dirs
                 WHERE volume_id = ?1 AND (path = ?5 OR (path >= ?6 AND path < ?7)))",
            params![volume_id, scan, reason, keep, path, lo, hi],
        )?
    };
    Ok(n)
}

/// The totals of a folder whose contents are not recorded.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rollup {
    pub bytes: u64,
    pub files: u64,
    pub allocated: u64,
}

pub struct DirState<'a> {
    pub scan: i64,
    pub level: u8,
    pub incomplete: bool,
    pub rollup: Option<Rollup>,
    pub note: Option<&'a str>,
}

pub fn set_dir_state(conn: &Connection, entry_id: i64, s: &DirState<'_>) -> Result<()> {
    conn.prepare_cached(
        "UPDATE entries SET last_scan = ?2, scan_level = ?3, incomplete = ?4,
             rollup_bytes = ?5, rollup_files = ?6, note = ?7, rollup_allocated = ?8
         WHERE entry_id = ?1",
    )?
    .execute(params![
        entry_id,
        s.scan,
        s.level,
        s.incomplete,
        s.rollup.map(|r| r.bytes as i64),
        s.rollup.map(|r| r.files as i64),
        s.note,
        s.rollup.map(|r| r.allocated as i64),
    ])?;
    if let Some(r) = s.rollup {
        conn.prepare_cached(
            "INSERT INTO rollups (entry_id, scan_id, bytes, files) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (entry_id, scan_id) DO NOTHING",
        )?
        .execute(params![entry_id, s.scan, r.bytes as i64, r.files as i64])?;
    }
    Ok(())
}

/// A rolled-up folder that could not be looked at: what is known of it stays.
pub fn set_incomplete(conn: &Connection, entry_id: i64, scan: i64) -> Result<()> {
    conn.prepare_cached("UPDATE entries SET last_scan = ?2, incomplete = 1 WHERE entry_id = ?1")?
        .execute(params![entry_id, scan])?;
    Ok(())
}

/// The IDs of the rules' tags, in the rules' order.
pub fn tag_ids(conn: &Connection, tags: &[TagDef]) -> Result<Vec<i64>> {
    tags.iter()
        .map(|t| {
            conn.execute(
                "INSERT INTO tags (glob, tag, reason) VALUES (?1, ?2, ?3)
                 ON CONFLICT (glob, tag, reason) DO NOTHING",
                params![t.glob, t.tag, t.reason],
            )?;
            Ok(conn.query_row(
                "SELECT tag_id FROM tags WHERE glob = ?1 AND tag = ?2 AND reason = ?3",
                params![t.glob, t.tag, t.reason],
                |r| r.get(0),
            )?)
        })
        .collect()
}

pub fn any_tagged(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM entry_tags", [], |r| r.get(0))?;
    Ok(n > 0)
}

/// Make an entry's tags exactly these.
pub fn set_tags(conn: &Connection, entry_id: i64, tags: &[i64]) -> Result<()> {
    conn.prepare_cached("DELETE FROM entry_tags WHERE entry_id = ?1")?
        .execute(params![entry_id])?;
    for tag in tags {
        conn.prepare_cached("INSERT INTO entry_tags (entry_id, tag_id) VALUES (?1, ?2)")?
            .execute(params![entry_id, tag])?;
    }
    Ok(())
}

pub fn set_owner_name(conn: &Connection, machine: &str, owner: &str, name: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO owners (machine_id, owner_id, name) VALUES (?1, ?2, ?3)
         ON CONFLICT (machine_id, owner_id) DO UPDATE SET name = excluded.name",
        params![machine, owner, name],
    )?;
    Ok(())
}

pub fn insert_content(
    conn: &Connection,
    sha256: &[u8],
    size: u64,
    detected_type: Option<&str>,
    scan: i64,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO content (sha256, size, detected_type, first_scan) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (sha256) DO NOTHING",
    )?
    .execute(params![sha256, size as i64, detected_type, scan])?;
    Ok(())
}

pub fn add_error(
    conn: &Connection,
    scan: i64,
    path: &str,
    kind: &str,
    message: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO scan_errors (scan_id, path, kind, message) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![scan, path, kind, message])?;
    Ok(())
}

/// Keep what a file is like, in place of what was known before.
pub(crate) fn save_look(
    conn: &Connection,
    hash: &[u8],
    look: Option<&crate::handler::Look>,
) -> Result<()> {
    for sql in [
        "DELETE FROM looks WHERE content_hash = ?1",
        "DELETE FROM song_pairs WHERE one = ?1",
        "DELETE FROM song_pairs WHERE other = ?1",
        "DELETE FROM video_pairs WHERE one = ?1",
        "DELETE FROM video_pairs WHERE other = ?1",
        "DELETE FROM video_seen WHERE content_hash = ?1",
        "DELETE FROM photo_pairs WHERE one = ?1",
        "DELETE FROM photo_pairs WHERE other = ?1",
        "DELETE FROM photo_seen WHERE content_hash = ?1",
    ] {
        conn.prepare_cached(sql)?.execute(params![hash])?;
    }
    if let Some(look) = look {
        conn.prepare_cached(
            "INSERT INTO looks (content_hash, kind, facts, print) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            hash,
            look.kind.as_str(),
            look.facts,
            look.print_bytes()
        ])?;
        // Also when no file is new, as after an update of the program.
        crate::alike::outdated(conn)?;
    }
    Ok(())
}

pub(crate) fn look_of(conn: &Connection, hash: &[u8]) -> Result<Option<crate::handler::Look>> {
    use crate::handler::{print_from, Look, LookKind};
    let mut stmt =
        conn.prepare_cached("SELECT kind, facts, print FROM looks WHERE content_hash = ?1")?;
    let look = stmt.query_row(params![hash], |r| {
        Ok(Look {
            kind: match r.get_ref(0)?.as_str()? {
                "music" => LookKind::Music,
                "video" => LookKind::Video,
                "photo" => LookKind::Photo,
                _ => LookKind::Document,
            },
            facts: r.get(1)?,
            print: print_from(r.get_ref(2)?.as_blob()?),
        })
    });
    Ok(look.optional()?)
}
