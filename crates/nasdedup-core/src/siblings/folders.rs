//! Folders that hold mostly the same files as another.
//!
//! Every two files with the same name, size and checksum are a vote for the folders
//! they are in, and for the folders around those for as long as these have the same names too.
//! So all files of two copies of a tree vote for one pair of folders, whatever the two
//! are called. The outermost pair that has more than half of the smaller folder's files in
//! common is reported, and nothing inside it. Two that are the same in all are duplicates and
//! not siblings.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use rusqlite::params;

use super::{note, percent, zone, OnDisk, SiblingRow, Side, LEAST, NAMED};
use crate::db::Db;
use crate::tree::{join, Tree};

/// A file found in more places than this says nothing about any of them.
const COMMON: i64 = 16;

type Pair = (usize, usize);

/// Every pair of folders worth reporting, the best one for each folder.
pub(super) fn pairs(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Vec<SiblingRow>> {
    let tree = Tree::load(db)?;
    let files = files_below(db, &tree)?;
    let votes = votes(db, &tree, stopped)?;
    let depth = |i: usize| tree.folders[i].path.matches('/').count();
    let mut likely: Vec<Pair> = votes
        .into_iter()
        // Fewer than the half that counts: files that are common everywhere had no vote.
        .filter(|((a, b), n)| {
            let smaller = files[*a].min(files[*b]);
            smaller >= LEAST && *n as u64 * 3 >= smaller && apart(&tree, *a, *b)
        })
        .map(|(pair, _)| pair)
        .collect();
    likely.sort_by_key(|(a, b)| (depth(*a) + depth(*b), *a, *b));
    let mut taken: HashSet<Pair> = HashSet::new();
    let mut best: HashMap<usize, SiblingRow> = HashMap::new();
    for (a, b) in likely {
        if stopped() {
            break;
        }
        if outward(&tree, a, b).any(|pair| taken.contains(&pair)) {
            continue;
        }
        let path = |i: usize| (files[i], tree.folders[i].path.as_str(), i);
        let (one, other) = if path(a) <= path(b) { (a, b) } else { (b, a) };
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
fn outward(tree: &Tree, a: usize, b: usize) -> impl Iterator<Item = Pair> + '_ {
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

fn votes(db: &Db, tree: &Tree, stopped: &dyn Fn() -> bool) -> Result<HashMap<Pair, u32>> {
    // The index alone answers this one, so only files that are there twice are looked at.
    let mut twice = db.conn.prepare(
        "SELECT size, crc32 FROM entries WHERE size > 0 AND crc32 IS NOT NULL
         GROUP BY size, crc32 HAVING COUNT(*) > 1",
    )?;
    let mut places = db.conn.prepare(
        "SELECT e.dir_id, e.name FROM entries e
         WHERE e.size = ?1 AND e.crc32 = ?2 AND e.kind = 'file' AND e.deleted_in_scan IS NULL
           AND +e.parent_entry IS NULL
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
         LIMIT ?3",
    )?;
    let mut out: HashMap<Pair, u32> = HashMap::new();
    let mut rows = twice.query([])?;
    let mut at: Vec<(usize, String)> = Vec::new();
    while let Some(r) = rows.next()? {
        if stopped() {
            break;
        }
        at.clear();
        let contents = params![r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, COMMON + 1];
        let mut found = places.query(contents)?;
        while let Some(f) = found.next()? {
            if let Some(folder) = tree.by_id.get(&f.get(0)?) {
                at.push((*folder, f.get(1)?));
            }
        }
        if at.len() as i64 > COMMON {
            continue;
        }
        for (n, (a, name)) in at.iter().enumerate() {
            for (b, _) in at[n + 1..].iter().filter(|(_, other)| other == name) {
                for pair in outward(tree, *a, *b) {
                    *out.entry(pair).or_default() += 1;
                }
            }
        }
    }
    Ok(out)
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

fn compare(db: &Db, one: Side, other: Side) -> Result<SiblingRow> {
    let mut here: HashMap<String, OnDisk> = HashMap::new();
    each_file(db, &one, &mut |path, file| {
        here.insert(path, file);
    })?;
    let mut row = SiblingRow::new(one, other, 0, 0);
    let (mut kept, mut apart) = (Vec::new(), Vec::new());
    let (mut changed, mut added) = (BTreeSet::new(), BTreeSet::new());
    let there = row.other.clone();
    each_file(db, &there, &mut |path, file| {
        let Some(old) = here.remove(&path) else {
            row.added += 1;
            first_few(&mut added, path);
            return;
        };
        let between = file.time.zip(old.time).map(|(there, here)| there - here);
        // Without a checksum neither was read, and nothing is known.
        if old.size == file.size && old.crc.is_some() && old.crc == file.crc {
            row.same += 1;
            kept.extend(between);
        } else {
            row.changed += 1;
            apart.extend(between);
            first_few(&mut changed, path);
        }
    })?;
    let mut missing: Vec<String> = here.into_keys().collect();
    missing.sort_unstable();
    for path in &missing {
        note(&mut row.missing, &mut row.missing_paths, path);
    }
    row.changed_paths = changed.into_iter().collect();
    row.added_paths = added.into_iter().collect();
    // What was rolled up is there, though not by name.
    let named = row.same + row.changed;
    row.added = row.added.max(row.other.files.saturating_sub(named));
    row.percent = percent(row.same, row.one.files);
    let zone = zone(&kept);
    row.dated = kept.len() as u64;
    row.same_date = kept.iter().filter(|d| (*d - zone).abs() <= 2).count() as u64;
    row.newer = apart.iter().filter(|d| *d - zone > 2).count() as u64;
    Ok(row)
}

fn first_few(names: &mut BTreeSet<String>, path: String) {
    names.insert(path);
    if names.len() > NAMED {
        names.pop_last();
    }
}

/// Every file that holds something below a folder, by its path in it.
fn each_file(db: &Db, side: &Side, each: &mut dyn FnMut(String, OnDisk)) -> Result<()> {
    let seconds = |ns: Option<i64>| ns.map(|ns| ns.div_euclid(1_000_000_000));
    // '0' is the character after '/'; see `Finder::files_below`.
    let (from, to) = (format!("{}/", side.path), format!("{}0", side.path));
    let ranges = [
        ("d.path = ?2 AND ?3 = ?3", side.path.as_str(), ""),
        ("d.path > ?2 AND d.path < ?3", &from, &to),
    ];
    for (which, from, to) in ranges {
        let mut stmt = db.conn.prepare_cached(&format!(
            "SELECT d.path, e.name, e.size, e.crc32, e.mtime_ns, e.created_ns
             FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
             WHERE d.volume_id = ?1 AND {which} AND e.kind = 'file' AND e.size > 0
               AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL"
        ))?;
        let mut rows = stmt.query(params![side.volume_id, from, to])?;
        while let Some(r) = rows.next()? {
            let dir = r.get_ref(0)?.as_str()?;
            let dir = dir.get(side.path.len()..).unwrap_or_default();
            let path = join(dir.trim_start_matches('/'), r.get_ref(1)?.as_str()?);
            let file = OnDisk {
                size: r.get::<_, i64>(2)? as u64,
                crc: r.get::<_, Option<i64>>(3)?.map(|c| c as u32),
                time: seconds(r.get(4)?),
                made: seconds(r.get(5)?),
            };
            each(path, file);
        }
    }
    Ok(())
}
