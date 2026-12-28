//! What is in the reference set already, for every file outside it (docs/PLAN.md,
//! D3: "on a reference volume" is what the brief calls "on the NAS").
//!
//! - **There**: a file in the reference set has the same SHA-256.
//! - **Likely there**: one has the same size and samples, and not both were read in
//!   full (`compare.rs`).
//! - **Not known**: one has the same size, and they have not been compared.
//! - **Not there**: anything else. A size that no file in the reference set has is
//!   enough to know that, without reading either.
//!
//! A folder of which every file has the same answer, and that a finished scan has
//! seen in full, is named instead of its files. Files whose folder is only counted
//! as a whole are not looked at. Empty files are left out.

use std::cmp::Reverse;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::duplicates::ItemKind;
use crate::tree::{join, may_share, Tree};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferenceQuery {
    /// Name at most this many items. The figures are always of all.
    pub limit: usize,
    /// Name what is not in the reference set, instead of what is.
    pub missing: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReferenceReport {
    /// What the user marked. Without any there is nothing to report.
    pub reference: Vec<MarkedFolder>,
    /// One per volume that has files outside the reference set.
    pub volumes: Vec<VolumeFigures>,
    pub items: Vec<ReferenceItem>,
    /// Items there are, before any were left out to keep the list short.
    pub item_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkedFolder {
    pub volume_id: String,
    /// Empty for the whole volume.
    pub path: String,
    /// False for a folder taken out of the reference set.
    pub is_reference: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    pub files: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VolumeFigures {
    pub volume_id: String,
    pub there: Amount,
    pub likely: Amount,
    pub not_known: Amount,
    pub not_there: Amount,
    /// Of those not there: a copy with the same SHA-256 exists outside the reference set.
    pub not_there_but_elsewhere: Amount,
    /// What removing everything that is there would free.
    pub low: u64,
    pub high: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    There,
    /// For a folder: at least one file is only likely there.
    Likely,
    NotKnown,
    NotThere,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReferenceItem {
    pub kind: ItemKind,
    pub volume_id: String,
    pub path: String,
    pub standing: Standing,
    pub files: u64,
    pub bytes: u64,
    /// Where the copy is, for a file. For a folder: of its largest file.
    pub example: Option<MarkedFolder>,
}

/// What the files in a folder add up to; with `finish`, of all below.
#[derive(Clone, Copy, Default)]
struct Sum {
    files: u64,
    bytes: u64,
    there: u64,
    likely: u64,
    not_known: u64,
    /// All of it was seen.
    listed: bool,
    largest: Option<(u64, i64)>,
}

impl Sum {
    fn standing(&self) -> Standing {
        match (self.not_known, self.likely) {
            _ if self.there + self.likely < self.files && self.not_known > 0 => Standing::NotKnown,
            _ if self.there + self.likely < self.files => Standing::NotThere,
            (_, 0) => Standing::There,
            _ => Standing::Likely,
        }
    }

    /// Whether every file is in the reference set, or none.
    fn uniform(&self, missing: bool) -> bool {
        let there = self.there + self.likely;
        self.listed
            && self.files > 0
            && if missing {
                there == 0
            } else {
                there == self.files
            }
    }
}

struct File {
    entry_id: i64,
    folder: usize,
    name: String,
    bytes: u64,
    allocated: u64,
    linked: bool,
    standing: Standing,
}

pub fn reference(db: &Db, query: &ReferenceQuery) -> Result<ReferenceReport> {
    let marked: Vec<MarkedFolder> = crate::tree::marks(db)?
        .into_iter()
        .map(|((volume_id, path), is_reference)| MarkedFolder {
            volume_id,
            path,
            is_reference,
        })
        .collect();
    if !marked.iter().any(|m| m.is_reference) {
        return Ok(ReferenceReport::default());
    }
    db.large_cache()?;
    let tree = Tree::load(db)?;
    summarise(&db.conn, &tree)?;

    let filesystem = |id: &str| -> Result<Option<String>> {
        let sql = "SELECT filesystem FROM volumes WHERE volume_id = ?1";
        let found = db.conn.query_row(sql, params![id], |r| r.get(0));
        Ok(found.optional()?.flatten())
    };
    let mut figures: Vec<VolumeFigures> = Vec::new();
    let mut shares = Vec::new();
    for v in &tree.volumes {
        shares.push(may_share(&v.id, filesystem(&v.id)?.as_deref()));
        figures.push(VolumeFigures {
            volume_id: v.id.clone(),
            ..VolumeFigures::default()
        });
    }
    let mut sums: Vec<Sum> = tree
        .folders
        .iter()
        .map(|f| Sum {
            listed: f.listed && !f.reference,
            ..Sum::default()
        })
        .collect();

    let mut elsewhere = db.conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM entries e JOIN entries o ON o.content_hash = e.content_hash
             AND o.entry_id <> e.entry_id AND o.kind = 'file' AND o.deleted_in_scan IS NULL
             WHERE e.entry_id = ?1)",
    )?;
    each_file(&db.conn, &tree, &mut |f| {
        let volume = tree.folders[f.folder].volume;
        let v = &mut figures[volume];
        let sum = &mut sums[f.folder];
        let amount = match f.standing {
            Standing::There => {
                sum.there += 1;
                v.high += f.allocated;
                if !shares[volume] && !f.linked {
                    v.low += f.allocated;
                }
                &mut v.there
            }
            Standing::Likely => {
                sum.likely += 1;
                &mut v.likely
            }
            Standing::NotKnown => {
                sum.not_known += 1;
                &mut v.not_known
            }
            Standing::NotThere => {
                if elsewhere.query_row(params![f.entry_id], |r| r.get(0))? {
                    v.not_there_but_elsewhere.files += 1;
                    v.not_there_but_elsewhere.bytes += f.bytes;
                }
                &mut v.not_there
            }
        };
        amount.files += 1;
        amount.bytes += f.bytes;
        sum.files += 1;
        sum.bytes += f.bytes;
        sum.largest = sum.largest.max(Some((f.bytes, f.entry_id)));
        Ok(())
    })?;
    for at in tree.deepest_first() {
        let below = sums[at];
        if let Some(parent) = tree.folders[at].parent {
            let sum = &mut sums[parent];
            sum.files += below.files;
            sum.bytes += below.bytes;
            sum.there += below.there;
            sum.likely += below.likely;
            sum.not_known += below.not_known;
            sum.listed &= below.listed;
            sum.largest = sum.largest.max(below.largest);
        }
    }

    // Folders first: those that are uniform inside one that is not. Then the files outside them.
    let mut list = List {
        items: Vec::new(),
        count: 0,
        limit: query.limit,
    };
    for (i, sum) in sums.iter().enumerate() {
        let f = &tree.folders[i];
        let inside = f.parent.is_some_and(|p| sums[p].uniform(query.missing));
        if sum.uniform(query.missing) && !inside {
            list.add(
                ReferenceItem {
                    kind: ItemKind::Folder,
                    volume_id: tree.volumes[f.volume].id.clone(),
                    path: f.path.clone(),
                    standing: sum.standing(),
                    files: sum.files,
                    bytes: sum.bytes,
                    example: None,
                },
                sum.largest.map_or(0, |(_, id)| id),
            );
        }
    }
    each_file(&db.conn, &tree, &mut |f| {
        let there = matches!(f.standing, Standing::There | Standing::Likely);
        if there != query.missing && !sums[f.folder].uniform(query.missing) {
            let folder = &tree.folders[f.folder];
            list.add(
                ReferenceItem {
                    kind: ItemKind::File,
                    volume_id: tree.volumes[folder.volume].id.clone(),
                    path: join(&folder.path, &f.name),
                    standing: f.standing,
                    files: 1,
                    bytes: f.bytes,
                    example: None,
                },
                f.entry_id,
            );
        }
        Ok(())
    })?;
    list.shorten();
    let mut items = Vec::new();
    for (mut item, entry_id) in list.items {
        if !query.missing {
            item.example = example(&db.conn, entry_id)?;
        }
        items.push(item);
    }
    figures.retain(|v| v.there.files + v.likely.files + v.not_known.files + v.not_there.files > 0);
    Ok(ReferenceReport {
        reference: marked,
        volumes: figures,
        items,
        item_count: list.count,
    })
}

/// The largest items, each with the entry its example is looked up by.
struct List {
    items: Vec<(ReferenceItem, i64)>,
    count: u64,
    limit: usize,
}

impl List {
    fn add(&mut self, item: ReferenceItem, entry_id: i64) {
        self.count += 1;
        self.items.push((item, entry_id));
        if self.items.len() >= self.limit.saturating_mul(2).max(1024) {
            self.shorten();
        }
    }

    fn shorten(&mut self) {
        self.items
            .sort_by_cached_key(|(i, _)| (Reverse(i.bytes), i.volume_id.clone(), i.path.clone()));
        self.items.truncate(self.limit);
    }
}

/// Tables that last as long as this connection: which folders are in the reference set, and
/// which hashes, samples and sizes its files have.
fn summarise(conn: &Connection, tree: &Tree) -> Result<()> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.ref_dirs;
         DROP TABLE IF EXISTS temp.ref_hashes;
         DROP TABLE IF EXISTS temp.ref_samples;
         DROP TABLE IF EXISTS temp.ref_sizes;
         CREATE TEMP TABLE ref_dirs (dir_id INTEGER PRIMARY KEY);
         CREATE TEMP TABLE ref_hashes (content_hash BLOB PRIMARY KEY);
         CREATE TEMP TABLE ref_samples (sample BLOB PRIMARY KEY, unhashed INTEGER NOT NULL);
         CREATE TEMP TABLE ref_sizes (size INTEGER PRIMARY KEY, unhashed INTEGER NOT NULL,
             unsampled INTEGER NOT NULL);
         BEGIN",
    )?;
    let mut insert = conn.prepare("INSERT INTO temp.ref_dirs (dir_id) VALUES (?1)")?;
    for (dir_id, at) in &tree.by_id {
        if tree.folders[*at].reference {
            insert.execute(params![dir_id])?;
        }
    }
    const FILES: &str = "FROM temp.ref_dirs r JOIN entries e ON e.dir_id = r.dir_id
        LEFT JOIN samples s ON s.entry_id = e.entry_id
        WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
          AND +e.size > 0";
    conn.execute_batch(&format!(
        "INSERT INTO temp.ref_hashes SELECT e.content_hash {FILES}
             AND e.content_hash IS NOT NULL GROUP BY +e.content_hash;
         INSERT INTO temp.ref_samples SELECT s.sample, COUNT(*) - COUNT(e.content_hash) {FILES}
             AND s.sample IS NOT NULL GROUP BY +s.sample;
         INSERT INTO temp.ref_sizes SELECT e.size, COUNT(*) - COUNT(e.content_hash),
             COUNT(*) - COUNT(s.sample) {FILES} GROUP BY +e.size;
         COMMIT"
    ))?;
    Ok(())
}

/// Every file outside the reference set, with where it stands.
fn each_file(
    conn: &Connection,
    tree: &Tree,
    each: &mut dyn FnMut(File) -> Result<()>,
) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT e.entry_id, e.dir_id, e.name, e.size, COALESCE(e.allocated_size, e.size),
                COALESCE(e.nlink, 1) > 1,
                h.content_hash IS NOT NULL,
                p.sample IS NOT NULL AND (e.content_hash IS NULL OR p.unhashed > 0),
                z.size IS NOT NULL
                    AND NOT (e.content_hash IS NOT NULL AND z.unhashed = 0)
                    AND NOT (s.sample IS NOT NULL AND z.unsampled = 0)
         FROM entries e LEFT JOIN samples s ON s.entry_id = e.entry_id
         LEFT JOIN temp.ref_hashes h ON h.content_hash = e.content_hash
         LEFT JOIN temp.ref_samples p ON p.sample = s.sample
         LEFT JOIN temp.ref_sizes z ON z.size = e.size
         WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
           AND +e.size > 0",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let Some(folder) = tree.by_id.get(&r.get::<_, i64>(1)?).copied() else {
            continue;
        };
        if tree.folders[folder].reference {
            continue;
        }
        each(File {
            entry_id: r.get(0)?,
            folder,
            name: r.get(2)?,
            bytes: r.get::<_, i64>(3)? as u64,
            allocated: r.get::<_, i64>(4)? as u64,
            linked: r.get(5)?,
            standing: if r.get(6)? {
                Standing::There
            } else if r.get(7)? {
                Standing::Likely
            } else if r.get(8)? {
                Standing::NotKnown
            } else {
                Standing::NotThere
            },
        })?;
    }
    Ok(())
}

/// One file in the reference set that is the same as this one, certain ones first.
fn example(conn: &Connection, entry_id: i64) -> Result<Option<MarkedFolder>> {
    let same_hash = "o.content_hash = (SELECT content_hash FROM entries WHERE entry_id = ?1)";
    let same_sample = "o.entry_id IN (SELECT entry_id FROM samples
        WHERE sample = (SELECT sample FROM samples WHERE entry_id = ?1))";
    for same in [same_hash, same_sample] {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT o.volume_id, d.path, o.name FROM entries o
             JOIN temp.ref_dirs r ON r.dir_id = o.dir_id JOIN dirs d ON d.dir_id = o.dir_id
             WHERE {same} AND o.kind = 'file' AND o.deleted_in_scan IS NULL
             ORDER BY o.entry_id LIMIT 1"
        ))?;
        let mut rows = stmt.query(params![entry_id])?;
        if let Some(r) = rows.next()? {
            return Ok(Some(MarkedFolder {
                volume_id: r.get(0)?,
                path: join(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?),
                is_reference: true,
            }));
        }
    }
    Ok(None)
}
