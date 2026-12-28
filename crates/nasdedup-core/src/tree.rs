//! The folders of the index as reports need them: which disk each is on, which
//! folder is around it, whether it was seen in full, and whether it belongs to
//! the reference set.
//!
//! **Places.** Copies on one disk are waste; a copy on another may be the backup.
//! Every volume is a place of its own, except that shares of one server that report
//! the same capacity are one: they are folders of the same disk there. A drive
//! plugged into that server has another capacity and stays apart.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use crate::db::Db;

pub(crate) struct Volume {
    pub id: String,
    pub permanent: bool,
    /// Files may share blocks, or snapshots may hold them.
    pub may_share: bool,
    /// Equal for volumes on one disk.
    pub place: usize,
}

pub(crate) struct Folder {
    pub volume: usize,
    pub path: String,
    pub parent: Option<usize>,
    /// It and all folders in it were listed in full by a scan that finished, none is
    /// rolled up or tagged. Only direct subfolders are taken into account here.
    pub listed: bool,
    pub reference: bool,
}

pub(crate) struct Tree {
    pub volumes: Vec<Volume>,
    pub folders: Vec<Folder>,
    /// `dir_id` to a place in `folders`.
    pub by_id: HashMap<i64, usize>,
}

/// The file systems where files may share blocks. Over the network it cannot be known.
pub(crate) fn may_share(volume_id: &str, filesystem: Option<&str>) -> bool {
    const SHARING: [&str; 6] = ["btrfs", "apfs", "refs", "xfs", "zfs", "bcachefs"];
    let fs = filesystem.unwrap_or_default().to_lowercase();
    volume_id.starts_with("share:") || SHARING.contains(&fs.as_str())
}

/// What two volumes have in common when they are on one disk.
pub(crate) fn disk_of(volume_id: &str, capacity: Option<i64>) -> String {
    let server = volume_id
        .strip_prefix("share:")
        .and_then(|s| s.split('/').next());
    match (server, capacity) {
        (Some(server), Some(capacity)) => format!("share:{server}:{capacity}"),
        _ => volume_id.to_string(),
    }
}

/// The user's marks: volume, folder, and whether it is part of the reference set.
pub(crate) fn marks(db: &Db) -> Result<BTreeMap<(String, String), bool>> {
    let mut stmt = db
        .conn
        .prepare("SELECT volume_id, path, is_reference FROM reference_marks")?;
    let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether a stored path is in the reference set: the nearest mark at or above it decides.
pub(crate) fn is_reference(
    marks: &BTreeMap<(String, String), bool>,
    volume_id: &str,
    path: &str,
) -> bool {
    let mut at = path;
    loop {
        if let Some(mark) = marks.get(&(volume_id.to_string(), at.to_string())) {
            return *mark;
        }
        match at.rsplit_once('/') {
            Some((above, _)) => at = above,
            None if !at.is_empty() => at = "",
            None => return false,
        }
    }
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    match (dir, name) {
        ("", name) => name.to_string(),
        (dir, "") => dir.to_string(),
        (dir, name) => format!("{dir}/{name}"),
    }
}

impl Tree {
    pub fn load(db: &Db) -> Result<Self> {
        let marks = marks(db)?;
        let mut volumes = Vec::new();
        let mut volume_at = HashMap::new();
        let mut places: HashMap<String, usize> = HashMap::new();
        let mut stmt = db.conn.prepare(
            "SELECT volume_id, permanent, filesystem, capacity FROM volumes ORDER BY volume_id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (id, filesystem): (String, Option<String>) = (r.get(0)?, r.get(2)?);
            volume_at.insert(id.clone(), volumes.len());
            let next = places.len();
            volumes.push(Volume {
                may_share: may_share(&id, filesystem.as_deref()),
                permanent: r.get(1)?,
                place: *places.entry(disk_of(&id, r.get(3)?)).or_insert(next),
                id,
            });
        }

        let mut folders = Vec::new();
        let mut by_id = HashMap::new();
        let mut by_path: HashMap<(usize, String), usize> = HashMap::new();
        let mut stmt = db
            .conn
            .prepare("SELECT dir_id, volume_id, path FROM dirs")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let volume_id: String = r.get(1)?;
            let Some(volume) = volume_at.get(&volume_id) else {
                continue;
            };
            let path: String = r.get(2)?;
            by_id.insert(r.get(0)?, folders.len());
            by_path.insert((*volume, path.clone()), folders.len());
            folders.push(Folder {
                volume: *volume,
                parent: None,
                listed: false,
                reference: !marks.is_empty() && is_reference(&marks, &volume_id, &path),
                path,
            });
        }

        // A folder counts only through its own live row. One that was seen in its parent and
        // never listed has a row and no `dirs` entry, which makes the parent unknown.
        let mut stmt = db.conn.prepare(
            "SELECT e.dir_id, e.name,
                    e.incomplete = 0 AND e.rollup_bytes IS NULL AND e.note IS NULL
                        AND s.completed = 1
                        AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
             FROM entries e LEFT JOIN scans s ON s.scan_id = e.last_scan
             WHERE e.kind = 'dir' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL",
        )?;
        let mut rows = stmt.query([])?;
        let mut unlisted = Vec::new();
        while let Some(r) = rows.next()? {
            let Some(parent) = by_id.get(&r.get::<_, i64>(0)?).copied() else {
                continue;
            };
            let name: String = r.get(1)?;
            let listed: Option<bool> = r.get(2)?;
            let path = join(&folders[parent].path, &name);
            match by_path.get(&(folders[parent].volume, path)) {
                Some(&at) => {
                    folders[at].listed = listed.unwrap_or(false);
                    folders[at].parent = (at != parent).then_some(parent);
                }
                None => unlisted.push(parent),
            }
        }
        for parent in unlisted {
            folders[parent].listed = false;
        }
        Ok(Tree {
            volumes,
            folders,
            by_id,
        })
    }

    /// Every folder, those inside others first, and in order of name within one folder.
    pub fn deepest_first(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.folders.len()).collect();
        let depth = |path: &str| match path {
            "" => 0,
            p => 1 + p.matches('/').count(),
        };
        order.sort_by_cached_key(|i| {
            let path = &self.folders[*i].path;
            (std::cmp::Reverse(depth(path)), path.clone())
        });
        order
    }

    pub fn place(&self, folder: usize) -> usize {
        self.volumes[self.folders[folder].volume].place
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_mark_decides() {
        let mark = |path: &str, on| (("v".to_string(), path.to_string()), on);
        let marks = [mark("", true), mark("a/b", false), mark("a/b/c", true)];
        let marks = marks.into_iter().collect();
        let is = |path| is_reference(&marks, "v", path);
        assert!(is("") && is("a") && is("a/bb") && is("a/b/c/d"));
        assert!(!is("a/b") && !is("a/b/x"));
        assert!(!is_reference(&marks, "other", ""));
    }

    #[test]
    fn shares_of_one_server_are_one_disk_only_with_the_same_capacity() {
        let nas = |share, size| disk_of(share, Some(size));
        assert_eq!(nas("share:nas/media", 9), nas("share:nas/games", 9));
        assert_ne!(nas("share:nas/media", 9), nas("share:nas/usb", 2));
        assert_ne!(nas("share:nas/media", 9), nas("share:nas2/media", 9));
        assert_ne!(disk_of("ntfs:1", Some(9)), disk_of("ntfs:2", Some(9)));
        assert_ne!(disk_of("share:n/a", None), disk_of("share:n/b", None));
    }
}
