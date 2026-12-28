//! Folders that hold mostly the same files as another.
//!
//! Every two files with the same name, size and checksum are a vote for the folders
//! they are in, and for the folders around those for as long as these have the same names too.
//! So all files of two copies of a tree vote for one pair of folders, whatever the two
//! are called. The outermost pair that has more than half of the smaller folder's files in
//! common is reported, and nothing inside it. Two that are the same in all are duplicates and
//! not siblings.
//!
//! No comparison may read more than the smaller folder: thousands of small ones may each be like one
//! that holds everything, and reading that one every time takes hours.

use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use anyhow::Result;
use rusqlite::params;

use super::{files_in, mix, note, on_disk, percent, zone, OnDisk, SiblingRow, Side, LEAST, NAMED};
use crate::db::Db;
use crate::tree::{join, Tree};

/// A file found in more places than this says nothing about any of them.
const COMMON: usize = 16;

/// Pairs of folders counted at one time, which takes about 100 MB.
const PAIRS: usize = 4_000_000;

/// One of a series of backups is like all others of it; so many are compared to find the best.
const SERIES: u32 = 4;

type Pair = (u32, u32);

/// Every pair of folders worth reporting, the best one for each folder.
pub(super) fn pairs(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Vec<SiblingRow>> {
    let tree = Tree::load(db)?;
    let files = files_below(db, &tree)?;
    let votes = votes(db, &tree, stopped)?;
    let depth = |i: usize| tree.folders[i].path.matches('/').count();
    let mut likely: Vec<(usize, usize, u32)> = votes
        .into_iter()
        .map(|((a, b), n)| (a as usize, b as usize, n))
        // Fewer than the half that counts: files that are common everywhere had no vote.
        .filter(|(a, b, n)| {
            let smaller = files[*a].min(files[*b]);
            smaller >= LEAST && *n as u64 * 3 >= smaller && apart(&tree, *a, *b)
        })
        .collect();
    likely.sort_by_cached_key(|(a, b, n)| (depth(*a) + depth(*b), Reverse(*n), *a, *b));
    let mut taken: HashSet<(usize, usize)> = HashSet::new();
    let mut found: HashMap<usize, u32> = HashMap::new();
    let mut best: HashMap<usize, SiblingRow> = HashMap::new();
    for (a, b, _) in likely {
        if stopped() {
            break;
        }
        if outward(&tree, a, b).any(|pair| taken.contains(&pair)) {
            continue;
        }
        let path = |i: usize| (files[i], tree.folders[i].path.as_str(), i);
        let (one, other) = if path(a) <= path(b) { (a, b) } else { (b, a) };
        // Those with the most votes came first.
        if found.get(&one).is_some_and(|n| *n >= SERIES) {
            taken.insert((a, b));
            continue;
        }
        let side = |i: usize| Side {
            volume_id: tree.volumes[tree.folders[i].volume].id.clone(),
            path: tree.folders[i].path.clone(),
            inside: None,
            folder: true,
            files: files[i],
        };
        let row = compare(db, side(one), side(other))?;
        if row.same < LEAST || row.same * 2 <= row.one.files {
            continue;
        }
        taken.insert((a, b));
        if row.changed + row.missing + row.added == 0 {
            continue;
        }
        *found.entry(one).or_default() += 1;
        // A series of backups is not a list of all pairs of them.
        let rank = |r: &SiblingRow| (r.same, Reverse(r.changed + r.missing + r.added));
        if best.get(&one).is_none_or(|old| rank(old) < rank(&row)) {
            best.insert(one, row);
        }
    }
    Ok(best.into_values().collect())
}

/// Neither a whole volume, nor one inside the other.
fn apart(tree: &Tree, a: usize, b: usize) -> bool {
    let (a, b) = (&tree.folders[a], &tree.folders[b]);
    let within = |inner: &str, outer: &str| {
        let rest = inner.strip_prefix(outer);
        rest.is_some_and(|r| r.is_empty() || r.starts_with('/'))
    };
    let nested = a.volume == b.volume && (within(&a.path, &b.path) || within(&b.path, &a.path));
    !a.path.is_empty() && !b.path.is_empty() && !nested
}

/// A pair of folders, and the pairs around it for as long as the two have the same name.
fn outward(tree: &Tree, a: usize, b: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    let name = |i: usize| {
        let path = &tree.folders[i].path;
        path.rsplit('/').next().unwrap_or(path)
    };
    let mut at = Some((a, b));
    std::iter::from_fn(move || {
        let (a, b) = at.filter(|(a, b)| a != b)?;
        let around = tree.folders[a].parent.zip(tree.folders[b].parent);
        at = around.filter(|_| name(a) == name(b));
        Some((a.min(b), a.max(b)))
    })
}

/// How many files of the same name and contents each pair of folders has in common.
fn votes(db: &Db, tree: &Tree, stopped: &dyn Fn() -> bool) -> Result<HashMap<Pair, u32>> {
    let twice = twice(db)?;
    // Read once from front to back: a disk takes hours to look up each file by itself.
    let mut stmt = db.conn.prepare(
        "SELECT e.size, e.crc32, e.dir_id, e.name FROM entries e NOT INDEXED
         WHERE e.kind = 'file' AND e.size > 0 AND e.crc32 IS NOT NULL
           AND e.deleted_in_scan IS NULL AND e.parent_entry IS NULL
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)",
    )?;
    // Contents, folder, and the name as a number.
    let mut files: Vec<(u64, u32, u64)> = Vec::new();
    let mut rows = stmt.query([])?;
    let mut seen = 0u64;
    while let Some(r) = rows.next()? {
        seen += 1;
        if seen.is_multiple_of(4096) && stopped() {
            return Ok(HashMap::new());
        }
        let contents = mix((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u32));
        if twice.binary_search(&contents).is_err() {
            continue;
        }
        if let Some(folder) = tree.by_id.get(&r.get(2)?) {
            let mut name = DefaultHasher::new();
            r.get_ref(3)?.as_str()?.hash(&mut name);
            files.push((contents, *folder as u32, name.finish()));
        }
    }
    drop(twice);
    files.sort_unstable();
    let mut out = Votes::new(PAIRS);
    for at in files.chunk_by(|a, b| a.0 == b.0) {
        if at.len() < 2 || at.len() > COMMON {
            continue;
        }
        if stopped() {
            break;
        }
        for (n, (_, a, name)) in at.iter().enumerate() {
            for (_, b, _) in at[n + 1..].iter().filter(|(_, _, other)| other == name) {
                for pair in outward(tree, *a as usize, *b as usize) {
                    out.add(pair);
                }
            }
        }
    }
    Ok(out.pairs)
}

/// The contents that are there more than once, in order. The index alone answers this.
fn twice(db: &Db) -> Result<Vec<u64>> {
    let mut stmt = db.conn.prepare(
        "SELECT size, crc32 FROM entries WHERE size > 0 AND crc32 IS NOT NULL
         GROUP BY size, crc32 HAVING COUNT(*) > 1",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(mix((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, i64>(1)? as u32,
        )))
    })?;
    let mut out: Vec<u64> = rows.collect::<rusqlite::Result<_>>()?;
    out.sort_unstable();
    Ok(out)
}

/// Counts pairs in bounded memory: when there are too many, those with the fewest votes go.
struct Votes {
    pairs: HashMap<Pair, u32>,
    most: usize,
    /// Pairs with no more than this were given up last.
    few: u32,
}

impl Votes {
    fn new(most: usize) -> Self {
        Votes {
            pairs: HashMap::new(),
            most,
            few: 0,
        }
    }

    fn add(&mut self, (a, b): (usize, usize)) {
        *self.pairs.entry((a as u32, b as u32)).or_default() += 1;
        while self.pairs.len() > self.most {
            self.few += 1;
            let few = self.few;
            self.pairs.retain(|_, n| *n > few);
        }
    }
}

/// Files that hold something, in each folder and all below it, rolled-up ones included.
fn files_below(db: &Db, tree: &Tree) -> Result<Vec<u64>> {
    let mut out = vec![0; tree.folders.len()];
    let mut stmt = db.conn.prepare(
        "SELECT dir_id, SUM(CASE WHEN kind = 'file' THEN size > 0
                                 ELSE COALESCE(rollup_files, 0) END)
         FROM entries WHERE deleted_in_scan IS NULL AND +parent_entry IS NULL GROUP BY dir_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(folder) = tree.by_id.get(&r.get(0)?) {
            out[*folder] += r.get::<_, i64>(1)? as u64;
        }
    }
    for folder in tree.deepest_first() {
        if let Some(parent) = tree.folders[folder].parent {
            out[parent] += out[folder];
        }
    }
    Ok(out)
}

/// What `one`, the smaller, has in common with the other. Of the other no more is read than that.
fn compare(db: &Db, one: Side, other: Side) -> Result<SiblingRow> {
    let mut here: BTreeMap<String, BTreeMap<String, OnDisk>> = BTreeMap::new();
    each_file(db, &one, &mut |dir, name, file| {
        let files = here.entry(dir.to_string()).or_default();
        files.insert(name.to_string(), file);
        true
    })?;
    let mut row = SiblingRow::new(one, other, 0, 0);
    let (mut kept, mut apart) = (Vec::new(), Vec::new());
    for (dir, files) in &here {
        let names: Vec<&str> = files.keys().map(String::as_str).collect();
        let full = join(&row.other.path, dir);
        let there = files_in(db, &row.other.volume_id, &full, &names)?;
        for (name, old) in files {
            let path = || join(dir, name);
            let Some(file) = there.get(name).filter(|f| f.size > 0) else {
                note(&mut row.missing, &mut row.missing_paths, &path());
                continue;
            };
            let between = file.time.zip(old.time).map(|(there, here)| there - here);
            // Without a checksum neither was read, and nothing is known.
            if old.size == file.size && old.crc.is_some() && old.crc == file.crc {
                row.same += 1;
                kept.extend(between);
            } else {
                note(&mut row.changed, &mut row.changed_paths, &path());
                apart.extend(between);
            }
        }
    }
    // What was rolled up is there, though not by name.
    row.added = row.other.files.saturating_sub(row.same + row.changed);
    row.percent = percent(row.same, row.one.files);
    let counts = row.same >= LEAST && row.same * 2 > row.one.files;
    if counts && row.added > 0 {
        let there = row.other.clone();
        each_file(db, &there, &mut |dir, name, _| {
            if !here.get(dir).is_some_and(|files| files.contains_key(name)) {
                row.added_paths.push(join(dir, name));
            }
            row.added_paths.len() < NAMED
        })?;
    }
    let zone = zone(&kept);
    row.dated = kept.len() as u64;
    row.same_date = kept.iter().filter(|d| (*d - zone).abs() <= 2).count() as u64;
    row.newer = apart.iter().filter(|d| *d - zone > 2).count() as u64;
    Ok(row)
}

/// Every file that holds something below a folder, by its folder in it and its name, folder by
/// folder in order, until `each` has seen enough.
fn each_file(db: &Db, side: &Side, each: &mut dyn FnMut(&str, &str, OnDisk) -> bool) -> Result<()> {
    // '0' is the character after '/'; see `Finder::files_below`.
    let (from, to) = (format!("{}/", side.path), format!("{}0", side.path));
    let ranges = [
        ("d.path = ?2 AND ?3 = ?3", side.path.as_str(), ""),
        ("d.path > ?2 AND d.path < ?3", &from, &to),
    ];
    for (which, from, to) in ranges {
        // Not sorted by the database, which would read all before the first.
        let mut stmt = db.conn.prepare_cached(&format!(
            "SELECT d.path, e.name, e.size, e.crc32, e.mtime_ns, e.created_ns
             FROM dirs d CROSS JOIN entries e INDEXED BY entries_dir_name ON e.dir_id = d.dir_id
             WHERE d.volume_id = ?1 AND {which} AND e.kind = 'file' AND e.size > 0
               AND e.deleted_in_scan IS NULL AND e.parent_entry IS NULL
             ORDER BY d.path"
        ))?;
        let mut rows = stmt.query(params![side.volume_id, from, to])?;
        while let Some(r) = rows.next()? {
            let dir = r.get_ref(0)?.as_str()?;
            let dir = dir.get(side.path.len()..).unwrap_or_default();
            let file = on_disk(r, 2)?;
            if !each(dir.trim_start_matches('/'), r.get_ref(1)?.as_str()?, file) {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two million pairs of one file each must not push out one that has thousands in common.
    #[test]
    fn votes_stay_within_their_memory_and_keep_what_counts() {
        let mut votes = Votes::new(100);
        for n in 0..5000 {
            votes.add((1, 2));
            votes.add((3 + n, 4 + n));
            assert!(votes.pairs.len() <= 100);
        }
        assert_eq!(votes.pairs[&(1, 2)], 5000);
    }
}
