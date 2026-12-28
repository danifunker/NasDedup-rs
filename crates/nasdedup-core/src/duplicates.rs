//! Duplicates in the index: whole folders first, then the files outside them.
//! Nothing is read from disk here; what earlier runs read is compared.
//!
//! How things are counted:
//!
//! - **Confirmed** copies have the same SHA-256. **Likely** ones have the same size
//!   and the same three samples (`compare.rs`), and at least one of them has not been
//!   read in full. They are figures of their own, and never part of the low one.
//! - **Folders** are the same when everything below them has the same names and
//!   contents. A folder takes part only if all of it is known: listed in full by a scan
//!   that finished, every file hashed or sampled, nothing rolled up, no links or
//!   placeholders inside. What the rules exclude is not known and not compared.
//! - **Nothing is counted twice.** Folders are taken from the largest down, an outer
//!   one before one it holds. Copies inside a folder that is already reported as an
//!   extra copy are left out of everything after it.
//! - **One copy stays on every disk.** The figures are for the further copies on the
//!   same disk (`tree.rs` says what that is for network shares). A copy on another
//!   may be the backup, so what those hold is a figure of its own.
//! - **One file seen twice** is one copy: hard links, and a file that is reached
//!   through two shares of one server. On one volume a file without further links has one
//!   path, so two of them are two files even with one ID: every Btrfs subvolume (each
//!   share of a Synology) numbers its files from the start. A folder's hard-linked files count as freeing
//!   nothing, since a link elsewhere may keep them.
//! - **Tagged** paths ("intentional-duplicate" in the rules) are listed by reason
//!   and are never part of a group.
//! - The **high** figure is the space the extra copies take on disk. The **low** one
//!   leaves out copies whose removal may free nothing: they may share blocks with
//!   other files or be held by a snapshot, or have links the index has not seen.
//!
//! Memory grows with the number of folders, not of files.
//!
//! A `+` before a column in the statements keeps SQLite from using its index, where
//! reading the table in order is faster: nearly every row has the same
//! `parent_entry` and a size above 0, and hashes lie all over the table.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::tree::{join, may_share, Tree};

/// Copies named per item; the rest are only counted.
const COPIES_NAMED: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateQuery {
    /// Name at most this many items. The figures are always of all.
    pub limit: usize,
    /// Look only at what is in the reference set.
    pub reference_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DuplicateReport {
    /// Groups of copies, before any were left out to keep the list short.
    pub folder_groups: u64,
    pub file_groups: u64,
    /// What removing every confirmed extra copy frees, with one kept on each disk.
    pub low: u64,
    pub high: u64,
    /// On top of that: confirmed copies of something that is also on another disk.
    pub other_volumes: u64,
    /// The same two figures for copies that are only likely.
    pub likely: u64,
    pub likely_other_volumes: u64,
    pub method: String,
    /// Those that would free most, first.
    pub items: Vec<DuplicateItem>,
    /// Copies the rules tag as wanted. Not in any figure above.
    pub intentional: Vec<IntentionalRow>,
    /// Files with the size of another one, that were neither hashed nor sampled.
    pub not_compared_files: u64,
    pub not_compared_bytes: u64,
    /// Likely copies that were not read in full: what confirming them takes.
    pub unconfirmed_files: u64,
    pub unconfirmed_bytes: u64,
    /// Files in folders that are only counted as a whole.
    pub rolled_up_files: u64,
    pub rolled_up_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    Folder,
    File,
}

/// One thing that is there more than once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateItem {
    pub kind: ItemKind,
    /// Every copy has the same SHA-256. Otherwise they are only likely the same.
    pub confirmed: bool,
    /// Of one copy.
    pub bytes: u64,
    pub files: u64,
    pub low: u64,
    pub high: u64,
    pub other_volumes: u64,
    pub copies: u64,
    /// The first hundred of them, those the figures keep first.
    pub paths: Vec<CopyRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// The figures assume this one stays. Any other may as well.
    Kept,
    /// A further copy on a disk that has one.
    Extra,
    /// The only copy on its disk, of something kept on another.
    OtherVolume,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyRow {
    pub volume_id: String,
    pub path: String,
    pub role: Role,
    /// In the reference set.
    pub reference: bool,
}

/// Tagged files that are there more than once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentionalRow {
    pub reason: String,
    pub files: u64,
    pub bytes: u64,
}

/// What a folder that is a copy means for what is inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mark {
    /// The one copy of its disk, counted as being on a further one.
    OtherVolume,
    /// Counted as extra: nothing inside is looked at again.
    Extra,
}

/// What a folder holds. Of the files directly inside until `finish` has run, then of all below.
#[derive(Default)]
struct Sum {
    /// Everything is hashed; everything is hashed or sampled.
    hashed: bool,
    known: bool,
    by_hash: Sha256,
    by_sample: Sha256,
    /// Which files these are on their disk, however they are reached.
    by_file: Sha256,
    has_ids: bool,
    /// Some file has no further links, so on one volume it is in one folder only.
    has_unlinked: bool,
    hash_sum: [u8; 32],
    sample_sum: [u8; 32],
    file_sum: [u8; 32],
    files: u64,
    bytes: u64,
    /// On disk, hard-linked files left out.
    allocated: u64,
    /// Levels of folders below.
    height: usize,
}

/// One copy of something, as the counting needs it.
struct Copy {
    folder: usize,
    path: String,
    allocated: u64,
    /// Removing it frees `allocated` for certain, as far as links go.
    certain: bool,
    /// Its SHA-256 is known.
    hashed: bool,
}

/// The duplicates in the index.
pub fn duplicates(db: &Db, query: &DuplicateQuery) -> Result<DuplicateReport> {
    db.large_cache()?;
    let mut work = Work::load(db, query)?;
    work.folders();
    work.files(db)?;
    work.likely_files(db)?;
    let mut report = work.report;
    shorten(&mut report.items, query.limit);
    report.method = "sizes on disk of copies with the same SHA-256; low leaves out copies that \
                     may share blocks, be held by a snapshot or have other links; likely ones \
                     have the same size and the same three samples"
        .into();
    report.intentional = intentional(db)?;
    let count = |sql: &str| -> Result<(u64, u64)> {
        let row: (i64, i64) = db.conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok((row.0 as u64, row.1 as u64))
    };
    // One whose size no other file has cannot be a copy, read or not.
    (report.not_compared_files, report.not_compared_bytes) = count(
        "SELECT COUNT(*), COALESCE(SUM(e.size), 0) FROM entries e
         WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
           AND +e.size > 0 AND e.content_hash IS NULL
           AND NOT EXISTS (SELECT 1 FROM samples s WHERE s.entry_id = e.entry_id)
           AND e.size IN (SELECT size FROM entries
               WHERE kind = 'file' AND deleted_in_scan IS NULL AND +parent_entry IS NULL
               GROUP BY size HAVING COUNT(*) > 1)",
    )?;
    (report.unconfirmed_files, report.unconfirmed_bytes) = crate::compare::left_to_confirm(db)?;
    (report.rolled_up_files, report.rolled_up_bytes) = count(
        "SELECT COALESCE(SUM(rollup_files), 0), COALESCE(SUM(rollup_bytes), 0) FROM entries
         WHERE kind = 'dir' AND deleted_in_scan IS NULL AND rollup_bytes IS NOT NULL",
    )?;
    Ok(report)
}

struct Work<'q> {
    query: &'q DuplicateQuery,
    tree: Tree,
    /// For each folder of `tree`.
    sums: Vec<Sum>,
    marks: Vec<Option<Mark>>,
    report: DuplicateReport,
}

impl<'q> Work<'q> {
    fn load(db: &Db, query: &'q DuplicateQuery) -> Result<Self> {
        let tree = Tree::load(db)?;
        let sum = |f: &crate::tree::Folder| {
            let takes_part = f.listed && (f.reference || !query.reference_only);
            Sum {
                hashed: takes_part,
                known: takes_part,
                has_ids: true,
                ..Sum::default()
            }
        };
        let mut sums: Vec<Sum> = tree.folders.iter().map(sum).collect();
        // Files in order of folder and name, so that only folders are held in memory.
        let mut stmt = db.conn.prepare(
            "SELECT e.dir_id, e.name, e.kind, e.size, COALESCE(e.allocated_size, e.size),
                    e.content_hash, COALESCE(e.nlink, 1),
                    EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id),
                    s.sample, e.file_id, COALESCE(e.mtime_ns, 0)
             FROM entries e LEFT JOIN samples s ON s.entry_id = e.entry_id
             WHERE e.kind <> 'dir' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
             ORDER BY e.dir_id, e.name",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let Some(at) = tree.by_id.get(&r.get::<_, i64>(0)?) else {
                continue;
            };
            let sum = &mut sums[*at];
            if r.get_ref(2)?.as_str()? != "file" || r.get::<_, bool>(7)? {
                (sum.hashed, sum.known) = (false, false);
                continue;
            }
            let hash: Option<Vec<u8>> = r.get(5)?;
            let sample: Option<Vec<u8>> = r.get(8)?;
            let name = r.get_ref(1)?.as_str()?;
            let add = |digest: &mut Sha256, what: &[u8]| {
                digest.update((name.len() as u64).to_le_bytes());
                digest.update(name);
                digest.update((what.len() as u64).to_le_bytes());
                digest.update(what);
            };
            match &hash {
                Some(hash) => add(&mut sum.by_hash, hash),
                None => sum.hashed = false,
            }
            match sample.as_ref().or(hash.as_ref()) {
                Some(id) => add(&mut sum.by_sample, id),
                None => sum.known = false,
            }
            match r.get::<_, Option<String>>(9)? {
                Some(id) => {
                    let id = format!("{id} {}", r.get::<_, i64>(10)?);
                    add(&mut sum.by_file, id.as_bytes());
                }
                None => sum.has_ids = false,
            }
            sum.files += 1;
            sum.bytes += r.get::<_, i64>(3)? as u64;
            if r.get::<_, i64>(6)? < 2 {
                sum.has_unlinked = true;
                sum.allocated += r.get::<_, i64>(4)? as u64;
            }
        }
        let mut work = Work {
            query,
            marks: vec![None; tree.folders.len()],
            tree,
            sums,
            report: DuplicateReport::default(),
        };
        work.finish();
        Ok(work)
    }

    /// Work out what identifies each folder and all below it, deepest first.
    fn finish(&mut self) {
        let take = |digest: &mut Sha256| -> [u8; 32] { std::mem::take(digest).finalize().into() };
        for at in self.tree.deepest_first() {
            let sum = &mut self.sums[at];
            sum.hash_sum = take(&mut sum.by_hash);
            sum.sample_sum = take(&mut sum.by_sample);
            sum.file_sum = take(&mut sum.by_file);
            let Some(parent) = self.tree.folders[at].parent else {
                continue;
            };
            let sum = std::mem::take(sum);
            let path = &self.tree.folders[at].path;
            let name = path.rsplit('/').next().unwrap_or("");
            let above = &mut self.sums[parent];
            above.hashed &= sum.hashed;
            above.known &= sum.known;
            above.has_ids &= sum.has_ids;
            above.has_unlinked |= sum.has_unlinked;
            above.files += sum.files;
            above.bytes += sum.bytes;
            above.allocated += sum.allocated;
            above.height = above.height.max(sum.height + 1);
            for (digest, part) in [
                (&mut above.by_hash, &sum.hash_sum),
                (&mut above.by_sample, &sum.sample_sum),
                (&mut above.by_file, &sum.file_sum),
            ] {
                // Marks a folder: no file's name has this length.
                digest.update(u64::MAX.to_le_bytes());
                digest.update((name.len() as u64).to_le_bytes());
                digest.update(name);
                digest.update(part);
            }
            self.sums[at] = sum;
        }
    }

    /// The strongest mark on a folder or anything around it.
    fn mark_of(&self, mut at: Option<usize>) -> Option<Mark> {
        let mut found = None;
        while let Some(i) = at {
            found = found.max(self.marks[i]);
            at = self.tree.folders[i].parent;
        }
        found
    }

    fn folders(&mut self) {
        let mut confirmed: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
        let mut likely: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
        for (i, s) in self.sums.iter().enumerate().filter(|(_, s)| s.bytes > 0) {
            if s.hashed {
                confirmed.entry(s.hash_sum).or_default().push(i);
            }
            if s.known {
                likely.entry(s.sample_sum).or_default().push(i);
            }
        }
        // A likely group of nothing but confirmed folders says nothing the hashes do not.
        likely.retain(|_, g| g.iter().any(|i| !self.sums[*i].hashed));
        let groups = confirmed.into_values().map(|g| (true, g));
        let groups = groups.chain(likely.into_values().map(|g| (false, g)));
        let mut groups: Vec<(bool, Vec<usize>)> = groups.filter(|(_, g)| g.len() > 1).collect();
        // Largest first, and a folder that only holds another one before that one, which is
        // what the height is for: equal folders have equal heights, and an outer one more.
        groups.sort_by_cached_key(|(sure, g)| {
            let sum = &self.sums[g[0]];
            let paths = g.iter().map(|i| &self.tree.folders[*i].path);
            let first = paths.min().cloned().unwrap_or_default();
            (Reverse(sum.bytes), Reverse(sum.height), !sure, first)
        });
        for (sure, group) in groups {
            let (bytes, files) = (self.sums[group[0]].bytes, self.sums[group[0]].files);
            let mut seen: HashMap<_, Vec<usize>> = HashMap::new();
            let mut copies = Vec::new();
            for i in group {
                let sum = &self.sums[i];
                // The same files, reached through two shares of one server.
                if sum.has_ids {
                    let volumes = seen.entry((self.tree.place(i), sum.file_sum)).or_default();
                    let volume = self.tree.folders[i].volume;
                    if !volumes.is_empty() && !(sum.has_unlinked && volumes.contains(&volume)) {
                        continue;
                    }
                    volumes.push(volume);
                }
                copies.push(Copy {
                    folder: i,
                    path: self.tree.folders[i].path.clone(),
                    allocated: sum.allocated,
                    certain: true,
                    hashed: sum.hashed,
                });
            }
            let Some((item, marks)) = self.count(ItemKind::Folder, sure, bytes, files, copies)
            else {
                continue;
            };
            for (folder, mark) in marks {
                self.marks[folder] = self.marks[folder].max(Some(mark));
            }
            self.add(item);
        }
    }

    fn files(&mut self, db: &Db) -> Result<()> {
        self.file_groups(
            db,
            true,
            "SELECT e.content_hash, e.size, e.dir_id, e.name,
                    COALESCE(e.allocated_size, e.size), COALESCE(e.nlink, 1), e.file_id,
                    e.mtime_ns, 1
             FROM entries e
             WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
               AND +e.size > 0
               AND e.content_hash IN (
                   SELECT content_hash FROM entries
                   WHERE kind = 'file' AND deleted_in_scan IS NULL AND +parent_entry IS NULL
                     AND +size > 0 AND content_hash IS NOT NULL
                   GROUP BY +content_hash HAVING COUNT(*) > 1)
               AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
             ORDER BY e.content_hash",
        )
    }

    /// Files with the same samples as another, of which at least one was not read in full.
    fn likely_files(&mut self, db: &Db) -> Result<()> {
        self.file_groups(
            db,
            false,
            "SELECT s.sample, e.size, e.dir_id, e.name,
                    COALESCE(e.allocated_size, e.size), COALESCE(e.nlink, 1), e.file_id,
                    e.mtime_ns, e.content_hash IS NOT NULL
             FROM samples s JOIN entries e ON e.entry_id = s.entry_id
             WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL
               AND s.sample IN (
                   SELECT s.sample FROM samples s JOIN entries e ON e.entry_id = s.entry_id
                   WHERE e.deleted_in_scan IS NULL
                   GROUP BY s.sample HAVING COUNT(*) > 1 AND COUNT(e.content_hash) < COUNT(*))
               AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
             ORDER BY s.sample",
        )
    }

    fn file_groups(&mut self, db: &Db, confirmed: bool, sql: &str) -> Result<()> {
        let mut stmt = db.conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        let (mut same, mut size, mut group) = (Vec::new(), 0, Vec::new());
        loop {
            let row = rows.next()?;
            let next: Option<Vec<u8>> = row.map(|r| r.get(0)).transpose()?;
            if next.as_ref() != Some(&same) {
                let copies = self.one_per_file(std::mem::take(&mut group));
                if let Some((item, _)) = self.count(ItemKind::File, confirmed, size, 1, copies) {
                    self.add(item);
                }
            }
            let (Some(next), Some(r)) = (next, row) else {
                return Ok(());
            };
            same = next;
            size = r.get::<_, i64>(1)? as u64;
            let Some(folder) = self.tree.by_id.get(&r.get::<_, i64>(2)?).copied() else {
                continue;
            };
            if self.query.reference_only && !self.tree.folders[folder].reference {
                continue;
            }
            group.push(Found {
                links: r.get(5)?,
                file_id: r.get(6)?,
                mtime_ns: r.get(7)?,
                copy: Copy {
                    folder,
                    path: join(&self.tree.folders[folder].path, r.get_ref(3)?.as_str()?),
                    allocated: r.get::<_, i64>(4)? as u64,
                    certain: true,
                    hashed: r.get(8)?,
                },
            });
        }
    }

    /// One file seen several times becomes one copy, certain to free its space only if every
    /// link is here. Contents are the same already; with the ID and the time on one disk it is
    /// one file, as a hard link or through two shares of one server.
    fn one_per_file(&self, group: Vec<Found>) -> Vec<Copy> {
        let mut out: Vec<Copy> = Vec::new();
        // The disk, the file's ID and its time.
        type OneFile = (usize, String, Option<i64>);
        struct Seen {
            /// Where it is in `out`.
            at: usize,
            times: i64,
            links: i64,
            volumes: Vec<usize>,
        }
        let mut known: HashMap<OneFile, Vec<Seen>> = HashMap::new();
        for f in group {
            let Some(id) = f.file_id else {
                let certain = f.links < 2;
                out.push(Copy { certain, ..f.copy });
                continue;
            };
            let place = self.tree.place(f.copy.folder);
            let volume = self.tree.folders[f.copy.folder].volume;
            let files = known.entry((place, id, f.mtime_ns)).or_default();
            let same = |s: &&mut Seen| f.links > 1 || !s.volumes.contains(&volume);
            if let Some(seen) = files.iter_mut().find(same) {
                seen.times += 1;
                seen.volumes.push(volume);
                continue;
            }
            files.push(Seen {
                at: out.len(),
                times: 1,
                links: f.links,
                volumes: vec![volume],
            });
            out.push(f.copy);
        }
        for seen in known.into_values().flatten() {
            out[seen.at].certain = seen.links < 2 || seen.times >= seen.links;
        }
        out
    }

    /// Count a group of copies, unless all it would say has been said about folders around them.
    /// Also returns the marks its folders get.
    fn count(
        &self,
        kind: ItemKind,
        confirmed: bool,
        bytes: u64,
        files: u64,
        copies: Vec<Copy>,
    ) -> Option<(DuplicateItem, Vec<(usize, Mark)>)> {
        let folder = |c: &Copy| &self.tree.folders[c.folder];
        let mut places: BTreeMap<usize, Vec<(Copy, bool)>> = BTreeMap::new();
        for copy in copies {
            let around = match kind {
                ItemKind::File => Some(copy.folder),
                ItemKind::Folder => folder(&copy).parent,
            };
            let mark = self.mark_of(around);
            if mark == Some(Mark::Extra) {
                continue;
            }
            let here = places.entry(self.tree.place(copy.folder)).or_default();
            // Among likely files, those read in full were counted against each other already:
            // one of them stands for all.
            if kind == ItemKind::File && !confirmed && copy.hashed {
                if let Some(other) = here.iter_mut().find(|(c, _)| c.hashed) {
                    other.1 |= mark.is_some();
                    continue;
                }
            }
            here.push((copy, mark.is_some()));
        }
        // On each disk the first one stays: one inside a folder already counted as "on another
        // volume", one that is certain, one in the reference set, the shortest path.
        for here in places.values_mut() {
            here.sort_by_cached_key(|(c, counted)| {
                let reference = folder(c).reference;
                (
                    !counted,
                    !c.hashed,
                    !reference,
                    c.path.len(),
                    c.path.clone(),
                )
            });
        }
        // The overall one: in the reference set if possible, else on a permanent volume.
        let keeper = places
            .iter()
            .min_by_key(|(place, here)| {
                let (first, counted) = &here[0];
                let permanent = self.tree.volumes[folder(first).volume].permanent;
                (*counted, !folder(first).reference, !permanent, **place)
            })
            .map(|(place, _)| *place)?;

        let mut item = DuplicateItem {
            kind,
            confirmed,
            bytes,
            files,
            low: 0,
            high: 0,
            other_volumes: 0,
            copies: 0,
            paths: Vec::new(),
        };
        let mut marks = Vec::new();
        let mut found: Vec<CopyRow> = Vec::new();
        for (place, here) in places {
            for (i, (copy, counted)) in here.into_iter().enumerate() {
                let volume = &self.tree.volumes[folder(&copy).volume];
                let role = match i {
                    0 if place == keeper => Role::Kept,
                    0 => Role::OtherVolume,
                    _ => Role::Extra,
                };
                match role {
                    Role::Kept => {}
                    Role::OtherVolume if counted => {}
                    Role::OtherVolume => item.other_volumes += copy.allocated,
                    Role::Extra => {
                        item.high += copy.allocated;
                        if confirmed && copy.certain && !volume.may_share {
                            item.low += copy.allocated;
                        }
                    }
                }
                let mark = match role {
                    Role::Kept => None,
                    Role::OtherVolume => Some(Mark::OtherVolume),
                    Role::Extra => Some(Mark::Extra),
                };
                marks.extend(mark.map(|m| (copy.folder, m)));
                item.copies += 1;
                found.push(CopyRow {
                    volume_id: volume.id.clone(),
                    reference: folder(&copy).reference,
                    path: copy.path,
                    role,
                });
            }
        }
        found.sort_by_key(|c| c.role != Role::Kept);
        found.truncate(COPIES_NAMED);
        item.paths = found;
        // Nothing to gain: hard links, or all of it said before.
        (item.high > 0 || item.other_volumes > 0).then_some((item, marks))
    }

    fn add(&mut self, item: DuplicateItem) {
        let r = &mut self.report;
        match item.kind {
            ItemKind::Folder => r.folder_groups += 1,
            ItemKind::File => r.file_groups += 1,
        }
        if item.confirmed {
            r.low += item.low;
            r.high += item.high;
            r.other_volumes += item.other_volumes;
        } else {
            r.likely += item.high;
            r.likely_other_volumes += item.other_volumes;
        }
        r.items.push(item);
        // Now and then, so that the list stays short without sorting it each time.
        if r.items.len() >= self.query.limit.saturating_mul(2).max(1024) {
            shorten(&mut r.items, self.query.limit);
        }
    }
}

/// A file of a group, before one that is seen twice is made one.
struct Found {
    copy: Copy,
    links: i64,
    file_id: Option<String>,
    mtime_ns: Option<i64>,
}

fn shorten(items: &mut Vec<DuplicateItem>, limit: usize) {
    items.sort_by(|a, b| {
        let key = |i: &DuplicateItem| (i.high, i.other_volumes);
        key(b)
            .cmp(&key(a))
            .then_with(|| a.paths[0].path.cmp(&b.paths[0].path))
    });
    items.truncate(limit);
}

fn intentional(db: &Db) -> Result<Vec<IntentionalRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT t.reason, e.entry_id, COALESCE(e.allocated_size, e.size)
         FROM entry_tags et JOIN tags t ON t.tag_id = et.tag_id
         JOIN entries e ON e.entry_id = et.entry_id
         WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND e.size > 0
           AND EXISTS (SELECT 1 FROM entries o
               WHERE o.content_hash = e.content_hash AND o.entry_id <> e.entry_id
                 AND o.kind = 'file' AND o.deleted_in_scan IS NULL)
         ORDER BY t.reason",
    )?;
    let mut rows = stmt.query(params![])?;
    let mut out: BTreeMap<String, IntentionalRow> = BTreeMap::new();
    let mut seen = HashSet::new();
    while let Some(r) = rows.next()? {
        // Two tags on one file count it once, under the first reason.
        if !seen.insert(r.get::<_, i64>(1)?) {
            continue;
        }
        let reason: String = r.get(0)?;
        let row = out.entry(reason.clone()).or_insert(IntentionalRow {
            reason,
            files: 0,
            bytes: 0,
        });
        row.files += 1;
        row.bytes += r.get::<_, i64>(2)? as u64;
    }
    Ok(out.into_values().collect())
}

// --- archives that are unpacked already --------------------------------------

/// An archive whose files all lie on disk as well.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedRow {
    pub volume_id: String,
    pub path: String,
    /// Files in it, inner archives opened up. Empty ones are not looked for.
    pub files: u64,
    /// Their size, which is what removing the unpacked copy would free instead.
    pub unpacked_bytes: u64,
    /// What removing this archive frees.
    pub low: u64,
    pub high: u64,
    /// Where they lie, if that is one folder; `None` when they are spread about.
    pub extracted_to: Option<Place>,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub volume_id: String,
    pub path: String,
}

/// Folders tried as the place an archive was unpacked to.
const PLACES_TRIED: i64 = 50;

/// The members to look for: files that hold something. A size of 0 with neither a hash nor the
/// checksum of nothing stands for one the archive did not state, and no file on disk matches it.
const LOOKED_FOR: &str = "m.kind = 'file' AND (m.size > 0
    OR (m.content_hash IS NULL AND COALESCE(m.crc32, 1) <> 0))";

/// Matches a member against a live file by contents, or by size and stored checksum. The
/// file's own checksum was made while reading all of it.
const SAME_FILE: &str = "f.kind = 'file' AND f.deleted_in_scan IS NULL AND +f.parent_entry IS NULL
    AND ((m.content_hash IS NOT NULL AND f.content_hash = m.content_hash)
        OR (m.content_hash IS NULL AND f.size = m.size AND f.crc32 = m.crc32))";

/// Every archive whose files all exist unpacked, largest first. One listed only in part is
/// never among them. Links inside an archive are not looked for.
pub fn extracted(db: &Db) -> Result<Vec<ExtractedRow>> {
    db.large_cache()?;
    let mut stmt = db.conn.prepare(
        "SELECT e.volume_id, d.path, e.name, COALESCE(e.allocated_size, e.size), c.content_hash,
                v.filesystem, COALESCE(e.nlink, 1)
         FROM containers c JOIN entries e ON e.content_hash = c.content_hash
         JOIN dirs d ON d.dir_id = e.dir_id JOIN volumes v ON v.volume_id = e.volume_id
         WHERE c.handler_id NOT IN ('none', 'music', 'document', 'video', 'photo') AND c.complete = 1 AND e.kind = 'file'
           AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
         ORDER BY e.volume_id, d.path, e.name",
    )?;
    let mut rows = stmt.query([])?;
    let mut known: HashMap<Vec<u8>, Option<Unpacked>> = HashMap::new();
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let hash: Vec<u8> = r.get(4)?;
        let found = match known.get(&hash) {
            Some(found) => found.clone(),
            None => {
                let found = unpacked(db, &hash, &mut Vec::new())?;
                known.insert(hash, found.clone());
                found
            }
        };
        let Some(found) = found.filter(|f| f.files > 0) else {
            continue;
        };
        let volume_id: String = r.get(0)?;
        let filesystem: Option<String> = r.get(5)?;
        let certain = !may_share(&volume_id, filesystem.as_deref()) && r.get::<_, i64>(6)? < 2;
        let high = r.get::<_, i64>(3)? as u64;
        out.push(ExtractedRow {
            path: join(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?),
            volume_id,
            files: found.files,
            unpacked_bytes: found.bytes,
            low: if certain { high } else { 0 },
            high,
            extracted_to: found.place,
            method: if found.by_checksum {
                "every file matched by size and stored CRC32".into()
            } else {
                "every file matched by SHA-256".into()
            },
        });
    }
    // Stable, so equal ones stay in order of path.
    out.sort_by_key(|r| Reverse(r.high));
    Ok(out)
}

#[derive(Clone)]
struct Unpacked {
    files: u64,
    bytes: u64,
    /// At least one file only by size and CRC32.
    by_checksum: bool,
    place: Option<Place>,
}

/// Look for an archive's files on disk; `None` as soon as one is missing. `around` holds the
/// archives this one is inside of.
fn unpacked(db: &Db, hash: &[u8], around: &mut Vec<Vec<u8>>) -> Result<Option<Unpacked>> {
    // Those not on disk themselves. Only an inner archive that is itself unpacked may be.
    let missing: Vec<Option<Vec<u8>>> = {
        let mut stmt = db.conn.prepare_cached(&format!(
            "SELECT CASE WHEN c.content_hash IS NOT NULL THEN m.content_hash END
             FROM members m LEFT JOIN containers c ON c.content_hash = m.content_hash
                 AND c.handler_id NOT IN ('none', 'music', 'document', 'video', 'photo') AND c.complete = 1
             WHERE m.container_hash = ?1 AND {LOOKED_FOR}
               AND NOT EXISTS (SELECT 1 FROM entries f WHERE {SAME_FILE})
             ORDER BY c.content_hash IS NOT NULL"
        ))?;
        let mut rows = stmt.query(params![hash])?;
        let mut missing = Vec::new();
        while let Some(r) = rows.next()? {
            let inner: Option<Vec<u8>> = r.get(0)?;
            // A plain file that is nowhere settles it.
            if inner.is_none() {
                return Ok(None);
            }
            missing.push(inner);
        }
        missing
    };
    let mut out = db
        .conn
        .prepare_cached(
            "SELECT COUNT(*), COALESCE(SUM(size), 0),
                    COALESCE(SUM(content_hash IS NULL), 0)
             FROM members WHERE container_hash = ?1 AND kind = 'file' AND size > 0",
        )?
        .query_row(params![hash], |r| {
            Ok(Unpacked {
                files: r.get::<_, i64>(0)? as u64,
                bytes: r.get::<_, i64>(1)? as u64,
                by_checksum: r.get::<_, i64>(2)? > 0,
                place: None,
            })
        })?;
    if missing.is_empty() {
        out.place = place(db, hash)?;
        return Ok(Some(out));
    }
    around.push(hash.to_vec());
    for inner in missing.into_iter().flatten() {
        let found = match around.contains(&inner) {
            true => None,
            false => unpacked(db, &inner, around)?,
        };
        let Some(found) = found.filter(|f| f.files > 0) else {
            around.pop();
            return Ok(None);
        };
        // The inner archive's files stand in for it; its own size is among the bytes above.
        let own = db.conn.query_row(
            "SELECT size FROM members WHERE container_hash = ?1 AND content_hash = ?2 LIMIT 1",
            params![hash, inner],
            |r| r.get(0),
        );
        // It may have been listed anew since; the next look sees all of it.
        let Some(own): Option<i64> = own.optional()? else {
            around.pop();
            return Ok(None);
        };
        out.files = out.files - 1 + found.files;
        out.bytes = out.bytes.saturating_sub(own as u64) + found.bytes;
        out.by_checksum |= found.by_checksum;
    }
    around.pop();
    Ok(Some(out))
}

/// The one folder in which every file of an archive lies at the path it has in the archive; else
/// one that has all of them under other names, as the tracks of a disc.
fn place(db: &Db, hash: &[u8]) -> Result<Option<Place>> {
    // The largest file, since there are the fewest others like it.
    let mut stmt = db.conn.prepare_cached(&format!(
        "SELECT m.path, f.volume_id, d.path, f.name
         FROM (SELECT * FROM members WHERE container_hash = ?1 AND kind = 'file' AND size > 0
               ORDER BY size DESC, member_id LIMIT 1) m
         JOIN entries f ON {SAME_FILE} JOIN dirs d ON d.dir_id = f.dir_id
         ORDER BY f.volume_id, d.path LIMIT ?2"
    ))?;
    let mut rows = stmt.query(params![hash, PLACES_TRIED])?;
    let mut renamed = None;
    while let Some(r) = rows.next()? {
        let member: String = r.get(0)?;
        if renamed.is_none() && !member.contains('/') {
            let folder = Place {
                volume_id: r.get(1)?,
                path: r.get(2)?,
            };
            renamed = all_in(db, hash, &folder)?.then_some(folder);
        }
        let file = join(&r.get::<_, String>(2)?, &r.get::<_, String>(3)?);
        let Some(top) = file.strip_suffix(&member) else {
            continue;
        };
        if !(top.is_empty() || top.ends_with('/')) {
            continue;
        }
        let candidate = Place {
            volume_id: r.get(1)?,
            path: top.trim_end_matches('/').to_string(),
        };
        if all_below(db, hash, &candidate)? {
            return Ok(Some(candidate));
        }
    }
    Ok(renamed)
}

/// Whether a folder has every file of an archive directly in it, by whatever name.
fn all_in(db: &Db, hash: &[u8], at: &Place) -> Result<bool> {
    let sql = format!(
        "SELECT NOT EXISTS (SELECT 1 FROM members m
             WHERE m.container_hash = ?1 AND m.kind = 'file' AND m.size > 0
               AND NOT EXISTS (SELECT 1 FROM entries f JOIN dirs d ON d.dir_id = f.dir_id
                               WHERE d.volume_id = ?2 AND d.path = ?3 AND {SAME_FILE}))"
    );
    let mut stmt = db.conn.prepare_cached(&sql)?;
    Ok(stmt.query_row(params![hash, at.volume_id, at.path], |r| r.get(0))?)
}

fn all_below(db: &Db, hash: &[u8], at: &Place) -> Result<bool> {
    let mut members = db.conn.prepare_cached(
        "SELECT member_id, path FROM members
         WHERE container_hash = ?1 AND kind = 'file' AND size > 0",
    )?;
    let mut there = db.conn.prepare_cached(&format!(
        "SELECT EXISTS (SELECT 1 FROM members m JOIN dirs d ON d.volume_id = ?2 AND d.path = ?3
             JOIN entries f ON f.dir_id = d.dir_id AND f.name = ?4 AND {SAME_FILE}
             WHERE m.member_id = ?1)"
    ))?;
    let mut rows = members.query(params![hash])?;
    while let Some(r) = rows.next()? {
        let full = join(&at.path, r.get_ref(1)?.as_str()?);
        let (dir, name) = full.rsplit_once('/').unwrap_or(("", &full));
        let id: i64 = r.get(0)?;
        if !there.query_row(params![id, at.volume_id, dir, name], |r| r.get(0))? {
            return Ok(false);
        }
    }
    Ok(true)
}
