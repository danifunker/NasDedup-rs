//! What would be lost with one disk: files whose every known copy is on a single volume, so that
//! the user knows what to back up. Two copies on one disk are no backup of each other.
//!
//! - It is **certain** when the file was read in full and nothing of its size elsewhere is left
//!   unread, or when no other file has its size at all. Any other file is only **maybe** alone:
//!   it was not compared yet.
//! - Left out are empty files, what the user tagged, and folders of junk ([`crate::junk`]), which
//!   nobody backs up.
//! - Another version of a song or picture is no copy and does not count as one.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::junk;
use crate::tree::join;

pub(crate) const NAME: &str = "only";

/// Rows kept of the summary, the largest.
const FOLDERS: usize = 2_000;
/// How deep a folder of the summary is: a share and what is directly in it, or
/// `Users/name/Documents`.
const DEPTH: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sum {
    pub files: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlyFolder {
    pub volume_id: String,
    pub path: String,
    /// `None` for this one.
    pub computer: Option<String>,
    pub certain: Sum,
    pub maybe: Sum,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlyReport {
    pub folders: Vec<OnlyFolder>,
    pub certain: Sum,
    pub maybe: Sum,
}

/// One file on one disk only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlyFile {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    /// Unix seconds.
    pub changed_at: Option<i64>,
    /// How many there are on that disk.
    pub copies: u64,
    pub certain: bool,
}

/// What the last scan's refresh found.
pub fn only(db: &Db) -> Result<OnlyReport> {
    match crate::alike::stored(db, NAME)? {
        Some(report) => Ok(report),
        None if db.kept_only => Ok(Default::default()),
        None => work_out(db),
    }
}

/// Go through all such files, by folder, until `each` says that it has enough.
pub fn files(db: &Db, each: &mut dyn FnMut(OnlyFile) -> Result<bool>) -> Result<()> {
    const LIVE: &str = "e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
        AND +e.size > 0";
    db.conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.on_disks; DROP TABLE IF EXISTS temp.of_size;
         CREATE TEMP TABLE on_disks (hash BLOB PRIMARY KEY, files INTEGER, disks INTEGER)
             WITHOUT ROWID;
         INSERT INTO on_disks SELECT e.content_hash, COUNT(*), COUNT(DISTINCT e.volume_id)
             FROM entries e WHERE {LIVE} AND e.content_hash IS NOT NULL GROUP BY e.content_hash;
         CREATE TEMP TABLE of_size (size INTEGER PRIMARY KEY, files INTEGER, unread INTEGER);
         INSERT INTO of_size SELECT e.size, COUNT(*), SUM(e.content_hash IS NULL)
             FROM entries e WHERE {LIVE} GROUP BY e.size;"
    ))?;
    let mut junk: HashMap<String, Vec<String>> = HashMap::new();
    for row in junk::junk(db)?.rows {
        if row.folder && !row.scattered {
            junk.entry(row.volume_id).or_default().push(row.path);
        }
    }
    junk.values_mut().for_each(|v| v.sort_unstable());
    let is_junk = |volume: &str, folder: &str| {
        junk.get(volume).is_some_and(|all| {
            let mut above = Some(folder);
            while let Some(f) = above {
                if all.binary_search_by(|j| j.as_str().cmp(f)).is_ok() {
                    return true;
                }
                above = f.rsplit_once('/').map(|(a, _)| a);
            }
            false
        })
    };
    let mut stmt = db.conn.prepare(&format!(
        "SELECT e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.content_hash IS NOT NULL,
                h.files, h.disks, s.files, s.unread
         FROM entries e JOIN dirs d ON d.dir_id = e.dir_id JOIN temp.of_size s ON s.size = e.size
         LEFT JOIN temp.on_disks h ON h.hash = e.content_hash
         WHERE {LIVE} AND COALESCE(h.disks, 1) = 1
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
         ORDER BY e.volume_id, d.path, e.name"
    ))?;
    let mut rows = stmt.query([])?;
    let mut last = (String::new(), String::new(), false);
    while let Some(r) = rows.next()? {
        let (volume, folder) = (r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?);
        if (last.0.as_str(), last.1.as_str()) != (volume, folder) {
            last = (volume.into(), folder.into(), is_junk(volume, folder));
        }
        if last.2 {
            continue;
        }
        let read: bool = r.get(5)?;
        let (same_size, unread): (i64, i64) = (r.get(8)?, r.get(9)?);
        let file = OnlyFile {
            volume_id: volume.to_string(),
            path: join(folder, r.get_ref(2)?.as_str()?),
            bytes: r.get::<_, i64>(3)?.max(0) as u64,
            changed_at: r
                .get::<_, Option<i64>>(4)?
                .map(|ns| ns.div_euclid(1_000_000_000)),
            copies: r.get::<_, Option<i64>>(6)?.unwrap_or(1).max(1) as u64,
            certain: same_size == 1 || (read && unread == 0),
        };
        if !each(file)? {
            break;
        }
    }
    Ok(())
}

pub(crate) fn work_out(db: &Db) -> Result<OnlyReport> {
    let mut out = OnlyReport::default();
    let mut folders: BTreeMap<(String, String), OnlyFolder> = BTreeMap::new();
    files(db, &mut |f| {
        let above = f.path.rsplit_once('/').map_or("", |(a, _)| a);
        let end = above.match_indices('/').nth(DEPTH - 1).map(|(i, _)| i);
        let path = above[..end.unwrap_or(above.len())].to_string();
        let row = folders
            .entry((f.volume_id.clone(), path.clone()))
            .or_insert_with(|| OnlyFolder {
                volume_id: f.volume_id.clone(),
                path,
                computer: None,
                certain: Sum::default(),
                maybe: Sum::default(),
            });
        let (one, all) = match f.certain {
            true => (&mut row.certain, &mut out.certain),
            false => (&mut row.maybe, &mut out.maybe),
        };
        for sum in [one, all] {
            sum.files += 1;
            // Two copies on the disk are one thing to back up.
            sum.bytes += f.bytes / f.copies;
        }
        Ok(true)
    })?;
    let computers: HashMap<String, Option<String>> = crate::volumes::list_against(db, &[])?
        .into_iter()
        .map(|v| (v.volume_id, v.computer))
        .collect();
    out.folders = folders.into_values().collect();
    for f in &mut out.folders {
        f.computer = computers.get(&f.volume_id).cloned().flatten();
    }
    out.folders
        .sort_by_key(|f| std::cmp::Reverse(f.certain.bytes + f.maybe.bytes));
    out.folders.truncate(FOLDERS);
    Ok(out)
}
