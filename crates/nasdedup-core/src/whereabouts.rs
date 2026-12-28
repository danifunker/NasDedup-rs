//! Where else the files of a computer are: on the hub, twice on its own disk, on another computer
//! or nowhere. The first question a user has, before any of the detailed reports.
//!
//! - **Each copy is in one group**, the first that fits in the order of [`Group`]. In [`Group::Twice`]
//!   and [`Group::OtherDrive`] the copy that would stay is not counted.
//! - **The hub** is the machine whose own index this is combined with. A computer without one
//!   may have scanned a network share: those files count as being there.
//! - **Sure or alike.** Two copies are the same for certain when both were read in full. With the same
//!   size and samples they are alike, a figure of its own.
//! - **Not known** are files that share their size with another and were not compared with it.
//!   They are never said to be the only copy.
//! - The figures are sizes on disk, and what freeing them could give at most: files
//!   may share blocks or be held by a snapshot. `duplicates` has the careful ones.
//!
//! Files are listed by folder, and by where the first other copy is. Memory grows with the number of
//! folders and not of files. Worked out after a scan and kept in `results`, and file by
//! file in `findings`, with the copy that stays when a file goes.
//!
//! What the user wants in both places (`keep_both`) is in no group: it is meant to be there.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::tree::{disk_of, join, Tree};

/// Folders named in each group; the figures are of all.
const NAMED: usize = 300;
const NAME: &str = "whereabouts";
/// Set when `findings` is filled.
const LISTED: &str = "whereabouts_listed";
/// Set when `findings` says which copy stays; of a hub's index too.
const PAIRED: &str = "whereabouts_paired";
const OUTDATED: &str = "whereabouts_outdated";
/// Set by [`mend`]: the lists are good enough to look at, and the next check makes them anew.
const MENDED: &str = "whereabouts_mended";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    /// Also on the hub.
    OnHub,
    /// Further copies on one disk of this computer.
    Twice,
    /// Once on each of several disks of this computer; one may be the backup.
    OtherDrive,
    /// Once here and on another computer, and not on the hub.
    Elsewhere,
    /// No other copy was found.
    Only,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::OnHub,
        Group::Twice,
        Group::OtherDrive,
        Group::Elsewhere,
        Group::Only,
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub files: u64,
    pub bytes: u64,
    /// The part of `bytes` whose copies are only alike.
    pub alike_bytes: u64,
}

impl Tally {
    fn add(&mut self, bytes: u64, sure: bool) {
        self.files += 1;
        self.bytes += bytes;
        if !sure {
            self.alike_bytes += bytes;
        }
    }
}

/// Where another copy is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Also {
    /// `None` when it is on this same computer.
    pub computer: Option<String>,
    pub volume_id: String,
    pub mount_point: Option<String>,
    pub filesystem: Option<String>,
    /// The folder, or the file if it is one.
    pub path: String,
}

/// Files of one folder whose other copies are in one folder too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub volume_id: String,
    /// The folder, or the file if it is one.
    pub path: String,
    pub tally: Tally,
    pub also: Option<Also>,
}

/// One group of a computer's files: the figures, and its largest folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub tally: Tally,
    pub found: Vec<Found>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whereabouts {
    pub machine_id: String,
    pub hostname: String,
    pub made_at: i64,
    /// In the order of [`Group::ALL`].
    pub parts: [Part; 5],
    pub not_known: Tally,
}

impl Whereabouts {
    /// All files it says something of.
    pub fn files(&self) -> u64 {
        let parts: u64 = self.parts.iter().map(|p| p.tally.files).sum();
        parts + self.not_known.files
    }

    pub fn part(&self, group: Group) -> &Part {
        &self.parts[group as usize]
    }
}

/// All computers of an index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overview {
    /// The hub, or the one computer whose index this is.
    pub own: String,
    pub computers: Vec<Whereabouts>,
    /// On two computers or more and not on the hub, each thing once.
    pub between: Tally,
}

impl Overview {
    pub fn of(&self, machine: &str) -> Option<&Whereabouts> {
        self.computers.iter().find(|c| c.machine_id == machine)
    }
}

/// What there is now: as it was kept, else worked out for this once.
pub fn overview(db: &Db) -> Result<Overview> {
    match stored(db, NAME)? {
        Some(kept) => Ok(kept),
        None if db.kept_only => Ok(Overview::default()),
        None => work_out(db, &|| false),
    }
}

pub(crate) fn outdated(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT (key) DO NOTHING",
        params![OUTDATED],
    )?;
    Ok(())
}

/// Work it out anew and keep it, if anything `changed` or came in. Stopped, it keeps the old one.
pub fn refresh(db: &Db, changed: bool, stopped: &dyn Fn() -> bool) -> Result<()> {
    let outdated_before = db.meta(OUTDATED)?.is_some() || db.meta(MENDED)?.is_some();
    if !changed && !outdated_before && stored::<Overview>(db, NAME)?.is_some() {
        return Ok(());
    }
    // Before the work, so that what comes in meanwhile is not forgotten.
    db.conn.execute(
        "DELETE FROM meta WHERE key IN (?1, ?2)",
        params![OUTDATED, MENDED],
    )?;
    let name = "where the copies are";
    let Some(made) = crate::steps::attempt(db, name, None, || work_out(db, stopped).map(Some))?
    else {
        return outdated(&db.conn);
    };
    if stopped() {
        return outdated(&db.conn);
    }
    keep(db, NAME, now(), &made)
}

fn now() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

fn keep(db: &Db, name: &str, made_at: i64, what: &impl Serialize) -> Result<()> {
    db.conn.execute(
        "INSERT INTO results (name, made_at, body) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET made_at = excluded.made_at, body = excluded.body",
        params![name, made_at, serde_json::to_string(what)?],
    )?;
    Ok(())
}

fn stored<T: serde::de::DeserializeOwned>(db: &Db, name: &str) -> Result<Option<T>> {
    let sql = "SELECT body FROM results WHERE name = ?1";
    let body: Option<String> = db
        .conn
        .query_row(sql, params![name], |r| r.get(0))
        .optional()?;
    // One that another version wrote and this one cannot read is worked out again.
    Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
}

struct Copy {
    entry_id: i64,
    hash: Option<Vec<u8>>,
    sample: Option<Vec<u8>>,
    folder: usize,
    name: String,
    allocated: u64,
    size: i64,
    hashed: bool,
    sampled: bool,
    links: i64,
    file_id: Option<String>,
    mtime_ns: Option<i64>,
}

struct Volume {
    /// In `Work::machines`; `None` for a share a computer without a hub has scanned.
    machine: Option<usize>,
    hub: bool,
    mount_point: Option<String>,
    filesystem: Option<String>,
}

#[derive(Default)]
struct Row {
    tally: Tally,
    /// The names, while it is one file.
    one: Option<(String, Option<String>)>,
}

struct Work<'a> {
    tree: Tree,
    /// In the order of `tree.volumes`.
    volumes: Vec<Volume>,
    /// ID and name.
    machines: Vec<(String, String)>,
    /// By computer, group, folder, and the folder of the other copy.
    rows: HashMap<(usize, Group, usize, Option<usize>), Row>,
    not_known: Vec<Tally>,
    between: Tally,
    /// How many files have a size, how many of them nothing is known of, how many are only
    /// hashed and how many only sampled.
    sizes: rusqlite::CachedStatement<'a>,
    /// Copies the hub told of. `None` when there are none, or this is the hub's index.
    others: Option<rusqlite::CachedStatement<'a>>,
    kept: Vec<Kept>,
    findings: rusqlite::CachedStatement<'a>,
    /// The number of the group of same files.
    same: i64,
}

/// A copy on another machine: whether that is the hub, and whether both were read in full.
struct There {
    copy_id: i64,
    hub: bool,
    sure: bool,
}

/// Parts of `findings` besides the groups.
const STAYS: i64 = 5;
const NOT_KNOWN: i64 = 6;
const KEPT: i64 = 7;

fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Overview> {
    db.large_cache()?;
    let conn = &db.conn;
    let hub = db.meta(crate::sync::OWN)?;
    let own = match &hub {
        Some(id) => id.clone(),
        None => db.meta("machine_id")?.unwrap_or_default(),
    };
    const LIVE: &str = "e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
         AND +e.size > 0";
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.read_as; DROP TABLE IF EXISTS temp.sizes;
         CREATE TEMP TABLE read_as (sample BLOB PRIMARY KEY, hash BLOB NOT NULL) WITHOUT ROWID;
         INSERT INTO read_as SELECT s.sample, MIN(e.content_hash)
             FROM samples s JOIN entries e ON e.entry_id = s.entry_id
             WHERE {LIVE} AND e.content_hash IS NOT NULL GROUP BY s.sample;
         CREATE TEMP TABLE sizes (size INTEGER PRIMARY KEY, files INTEGER, unread INTEGER,
                                  only_hashed INTEGER, only_sampled INTEGER);
         INSERT INTO sizes SELECT e.size, COUNT(*),
                 SUM(e.content_hash IS NULL AND s.sample IS NULL),
                 SUM(e.content_hash IS NOT NULL AND s.sample IS NULL),
                 SUM(e.content_hash IS NULL AND s.sample IS NOT NULL)
             FROM entries e LEFT JOIN samples s ON s.entry_id = e.entry_id
             WHERE {LIVE} GROUP BY e.size;
         INSERT INTO sizes SELECT size, files, unread, only_hashed, only_sampled FROM other_sizes
             WHERE true ON CONFLICT (size) DO UPDATE SET files = files + excluded.files,
                 unread = unread + excluded.unread,
                 only_hashed = only_hashed + excluded.only_hashed,
                 only_sampled = only_sampled + excluded.only_sampled;"
    ))?;
    // All findings or none: a reader must not see half of them.
    let tx = conn.unchecked_transaction()?;
    conn.execute("DELETE FROM findings", [])?;
    let mut work = Work::load(db, hub.as_deref(), &own)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT COALESCE(e.content_hash, k.hash, s.sample), e.size,
                COALESCE(e.allocated_size, e.size), e.dir_id, e.name, COALESCE(e.nlink, 1),
                e.file_id, e.mtime_ns, e.content_hash, s.sample, e.entry_id
         FROM entries e LEFT JOIN samples s ON s.entry_id = e.entry_id
         LEFT JOIN temp.read_as k ON e.content_hash IS NULL AND k.sample = s.sample
         WHERE {LIVE}
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
         ORDER BY 1"
    ))?;
    let mut rows = stmt.query([])?;
    let (mut same, mut group, mut seen) = (None, Vec::new(), 0u64);
    while let Some(r) = rows.next()? {
        let key: Option<Vec<u8>> = r.get(0)?;
        // Nothing is known of what has no key, so each of those is by itself.
        if key.is_none() || key != same {
            work.group(std::mem::take(&mut group))?;
            same = key;
        }
        seen += 1;
        if seen % 4096 == 0 && stopped() {
            return Ok(Overview::default());
        }
        let Some(folder) = work.tree.by_id.get(&r.get::<_, i64>(3)?).copied() else {
            continue;
        };
        group.push(Copy {
            folder,
            name: r.get(4)?,
            allocated: r.get::<_, i64>(2)?.max(0) as u64,
            size: r.get(1)?,
            hashed: r.get_ref(8)? != rusqlite::types::ValueRef::Null,
            sampled: r.get_ref(9)? != rusqlite::types::ValueRef::Null,
            hash: r.get(8)?,
            sample: r.get(9)?,
            entry_id: r.get(10)?,
            links: r.get(5)?,
            file_id: r.get(6)?,
            mtime_ns: r.get(7)?,
        });
    }
    work.group(group)?;
    let made = work.finish(own);
    drop(rows);
    drop(stmt);
    let done = "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT DO NOTHING";
    conn.execute(done, params![PAIRED])?;
    if hub.is_none() {
        conn.execute(done, params![LISTED])?;
    }
    tx.commit()?;
    conn.execute_batch("DROP TABLE temp.read_as; DROP TABLE temp.sizes;")?;
    Ok(made)
}

impl<'a> Work<'a> {
    fn load(db: &'a Db, hub: Option<&str>, own: &str) -> Result<Self> {
        let tree = Tree::load(db)?;
        let mut stmt = db
            .conn
            .prepare("SELECT machine_id, hostname FROM machines ORDER BY hostname, machine_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let machines: Vec<(String, String)> = rows.collect::<rusqlite::Result<_>>()?;
        let mut stmt = db.conn.prepare(
            "SELECT last_machine_id, mount_point, filesystem FROM volumes ORDER BY volume_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut volumes = Vec::new();
        for volume in &tree.volumes {
            let r = rows.next()?.expect("the volumes the tree has");
            let last: Option<String> = r.get(0)?;
            let of = last.as_deref().unwrap_or(own);
            let shared = hub.is_none() && volume.id.starts_with("share:");
            let machine = machines.iter().position(|(id, _)| id == of);
            volumes.push(Volume {
                machine: machine.filter(|_| !shared),
                hub: shared || hub == Some(of),
                mount_point: r.get(1)?,
                filesystem: r.get(2)?,
            });
        }
        let told: bool =
            db.conn
                .query_row("SELECT EXISTS (SELECT 1 FROM other_copies)", [], |r| {
                    r.get(0)
                })?;
        let others = "SELECT hash, on_hub, copy_id FROM other_copies WHERE hash = ?1
                      UNION SELECT hash, on_hub, copy_id FROM other_copies WHERE sample = ?2
                      ORDER BY 3";
        let finding = "INSERT INTO findings (entry_id, part, same, alike, stays, there)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
        Ok(Work {
            others: match told && hub.is_none() {
                true => Some(db.conn.prepare_cached(others)?),
                false => None,
            },
            findings: db.conn.prepare_cached(finding)?,
            kept: kept(db)?,
            same: 0,
            not_known: vec![Tally::default(); machines.len()],
            sizes: db.conn.prepare_cached(
                "SELECT files, unread, only_hashed, only_sampled FROM temp.sizes WHERE size = ?1",
            )?,
            tree,
            volumes,
            machines,
            rows: HashMap::new(),
            between: Tally::default(),
        })
    }

    fn volume(&self, c: &Copy) -> &Volume {
        &self.volumes[self.tree.folders[c.folder].volume]
    }

    /// Hard links, and one file that is reached through two shares of one server, are one copy.
    fn one_per_file(&self, copies: Vec<Copy>) -> Vec<Copy> {
        if copies.len() < 2 {
            return copies;
        }
        let mut seen: HashMap<(usize, String, Option<i64>), Vec<usize>> = HashMap::new();
        let mut out = Vec::new();
        for c in copies {
            if let Some(id) = &c.file_id {
                let place = self.tree.place(c.folder);
                let volume = self.tree.folders[c.folder].volume;
                let on = seen.entry((place, id.clone(), c.mtime_ns)).or_default();
                let known = !on.is_empty() && (c.links > 1 || !on.contains(&volume));
                on.push(volume);
                if known {
                    continue;
                }
            }
            out.push(c);
        }
        out
    }

    /// The copies on other machines the hub told of.
    fn there(&mut self, copies: &[Copy]) -> Result<Vec<There>> {
        let Some(others) = &mut self.others else {
            return Ok(Vec::new());
        };
        let hash = copies.iter().find_map(|c| c.hash.as_ref());
        let sample = copies.iter().find_map(|c| c.sample.as_ref());
        let mut out = Vec::new();
        let mut rows = others.query(params![hash, sample])?;
        while let Some(r) = rows.next()? {
            let theirs: Option<Vec<u8>> = r.get(0)?;
            // The same sample and another SHA-256: they differ after all.
            if hash.is_some() && theirs.is_some() && hash != theirs.as_ref() {
                continue;
            }
            out.push(There {
                hub: r.get(1)?,
                copy_id: r.get(2)?,
                sure: theirs.is_some(),
            });
        }
        Ok(out)
    }

    /// Whether the user wants this file wherever it is.
    fn is_kept(&self, c: &Copy) -> bool {
        if self.kept.is_empty() {
            return false;
        }
        let folder = &self.tree.folders[c.folder];
        let volume = &self.tree.volumes[folder.volume].id;
        let path = join(&folder.path, &c.name);
        self.kept.iter().any(|k| k.has(volume, &path))
    }

    /// `stays` is a copy of this index, `there` one the hub told of.
    fn finding(
        &mut self,
        c: &Copy,
        part: i64,
        alike: bool,
        stays: Option<i64>,
        there: Option<i64>,
    ) -> Result<()> {
        let row = params![c.entry_id, part, self.same, alike, stays, there];
        self.findings.execute(row)?;
        Ok(())
    }

    /// Files with the same contents, as far as is known.
    fn group(&mut self, copies: Vec<Copy>) -> Result<()> {
        let mut copies = self.one_per_file(copies);
        if copies.is_empty() {
            return Ok(());
        }
        let there = self.there(&copies)?;
        self.same += 1;
        // Those the user is likeliest to keep first: the reference set, then the shortest path.
        copies.sort_by_cached_key(|c| {
            let folder = &self.tree.folders[c.folder];
            let path = join(&folder.path, &c.name);
            (!folder.reference, !c.hashed, path.len(), path)
        });
        // One that both were read of is a better witness than one that is only alike.
        let witness = |of: &Copy, fits: &dyn Fn(&Copy) -> bool| -> Option<usize> {
            let found = |sure: bool| {
                let good = |c: &Copy| fits(c) && (!sure || (c.hashed && of.hashed));
                copies.iter().position(good)
            };
            found(true).or_else(|| found(false))
        };
        // With what is known of the other one, when that is not in this index.
        type Said = (usize, Group, usize, Option<usize>, Option<(bool, i64)>);
        let mut said: Vec<Said> = Vec::new();
        let mut stay: Vec<usize> = Vec::new();
        let known_there = |of: &Copy, hub: bool| {
            let all = there.iter().filter(|t| t.hub == hub);
            // Of those that are certain, or else of all, the first.
            all.map(|t| (t.sure && of.hashed, t.copy_id))
                .max_by_key(|(sure, id)| (*sure, Reverse(*id)))
        };
        let mut owners: Vec<usize> = Vec::new();
        for (at, c) in copies.iter().enumerate() {
            let volume = self.volume(c);
            let Some(machine) = volume.machine else {
                continue;
            };
            if !volume.hub && !owners.contains(&machine) {
                owners.push(machine);
            }
            if !volume.hub {
                if let Some(there) = witness(c, &|o| self.volume(o).hub) {
                    said.push((machine, Group::OnHub, at, Some(there), None));
                    continue;
                }
                if let Some(sure) = known_there(c, true) {
                    said.push((machine, Group::OnHub, at, None, Some(sure)));
                    continue;
                }
            }
            let place = self.tree.place(c.folder);
            let ours = |o: &Copy| self.volume(o).machine == Some(machine);
            let first_here = copies
                .iter()
                .position(|o| ours(o) && self.tree.place(o.folder) == place);
            let first = copies.iter().position(ours);
            if first_here != Some(at) {
                said.push((machine, Group::Twice, at, first_here, None));
            } else if first != Some(at) {
                said.push((machine, Group::OtherDrive, at, first, None));
            } else if copies.iter().filter(|o| ours(o)).count() > 1 {
                stay.push(at);
            } else if let Some(there) = witness(c, &|o| !ours(o)) {
                said.push((machine, Group::Elsewhere, at, Some(there), None));
            } else if let Some(sure) = known_there(c, false) {
                said.push((machine, Group::Elsewhere, at, None, Some(sure)));
            } else {
                said.push((machine, Group::Only, at, None, None));
            }
        }
        let on_hub = copies.iter().any(|c| self.volume(c).hub);
        if !on_hub && owners.len() > 1 {
            let sure = copies.iter().all(|c| c.hashed);
            self.between.add(copies[0].allocated, sure);
        }
        for at in stay {
            self.finding(&copies[at], STAYS, false, None, None)?;
        }
        for (machine, group, at, other, told) in said {
            let c = &copies[at];
            if group != Group::Only && self.is_kept(c) {
                self.finding(c, KEPT, false, None, None)?;
                continue;
            }
            if group == Group::Only && !self.is_alone(c)? {
                self.not_known[machine].add(c.allocated, true);
                self.finding(c, NOT_KNOWN, false, None, None)?;
                continue;
            }
            let other = other.map(|i| &copies[i]);
            let sure = told.map(|(sure, _)| sure);
            let sure = sure.unwrap_or(other.is_none_or(|o| o.hashed && c.hashed));
            let (stays, there) = (other.map(|o| o.entry_id), told.map(|(_, id)| id));
            self.finding(c, group as i64, !sure, stays, there)?;
            let key = (machine, group, c.folder, other.map(|o| o.folder));
            let row = self.rows.entry(key).or_default();
            row.one =
                (row.tally.files == 0).then(|| (c.name.clone(), other.map(|o| o.name.clone())));
            row.tally.add(c.allocated, sure);
        }
        Ok(())
    }

    /// Whether a file that has no copy is known to have none.
    fn is_alone(&mut self, c: &Copy) -> Result<bool> {
        let of_size = self.sizes.query_row([c.size], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        });
        // A file that came in since they were counted: what else has its size is not known.
        let Some(counts) = of_size.optional()? else {
            return Ok(false);
        };
        let (files, unread, only_hashed, only_sampled): (i64, i64, i64, i64) = counts;
        Ok(files < 2
            || match (c.hashed, c.sampled) {
                (false, false) => false,
                (true, false) => unread == 0 && only_sampled == 0,
                (false, true) => unread == 0 && only_hashed == 0,
                (true, true) => unread == 0,
            })
    }

    fn finish(self, own: String) -> Overview {
        let made_at = now();
        let of = |(machine_id, hostname): &(String, String)| Whereabouts {
            machine_id: machine_id.clone(),
            hostname: hostname.clone(),
            made_at,
            ..Whereabouts::default()
        };
        let mut computers: Vec<Whereabouts> = self.machines.iter().map(of).collect();
        for (computer, tally) in computers.iter_mut().zip(&self.not_known) {
            computer.not_known = *tally;
        }
        type Listed = (
            Tally,
            usize,
            Option<usize>,
            Option<(String, Option<String>)>,
        );
        let mut lists: HashMap<(usize, Group), Vec<Listed>> = HashMap::new();
        for ((machine, group, folder, other), row) in self.rows {
            let sum = &mut computers[machine].parts[group as usize].tally;
            sum.files += row.tally.files;
            sum.bytes += row.tally.bytes;
            sum.alike_bytes += row.tally.alike_bytes;
            let list = lists.entry((machine, group)).or_default();
            list.push((row.tally, folder, other, row.one));
        }
        for ((machine, group), mut list) in lists {
            let path = |folder: usize| self.tree.folders[folder].path.as_str();
            list.sort_by_key(|(t, folder, other, _)| {
                (Reverse(t.bytes), path(*folder), other.map(path))
            });
            list.truncate(NAMED);
            let found = list.into_iter().map(|(tally, folder, other, one)| {
                let (name, other_name) = one.unwrap_or_default();
                let also = other.map(|o| {
                    let volume = &self.volumes[self.tree.folders[o].volume];
                    let elsewhere = volume.machine != Some(machine);
                    let computer = volume.machine.filter(|_| elsewhere);
                    Also {
                        computer: computer.map(|m| self.machines[m].1.clone()),
                        volume_id: self.tree.volumes[self.tree.folders[o].volume].id.clone(),
                        mount_point: volume.mount_point.clone(),
                        filesystem: volume.filesystem.clone(),
                        path: join(path(o), other_name.as_deref().unwrap_or_default()),
                    }
                });
                Found {
                    volume_id: self.tree.volumes[self.tree.folders[folder].volume]
                        .id
                        .clone(),
                    path: join(path(folder), &name),
                    tally,
                    also,
                }
            });
            computers[machine].parts[group as usize].found = found.collect();
        }
        Overview {
            own,
            computers,
            between: self.between,
        }
    }
}

/// A file of a group whose copies [`mend`] goes through.
struct Mended {
    entry_id: i64,
    part: i64,
    alike: bool,
    stays: Option<i64>,
    live: bool,
    volume: String,
    path: String,
    bytes: u64,
}

/// Files with these numbers have ended: take them off the lists, and let another copy stay for those
/// that were to go because of them. What this cannot judge is off the lists until the next check.
pub(crate) fn mend(conn: &Connection, groups: &HashSet<i64>) -> Result<()> {
    let meta = |key: &str| -> Result<Option<String>> {
        let sql = "SELECT value FROM meta WHERE key = ?1";
        Ok(conn.query_row(sql, [key], |r| r.get(0)).optional()?)
    };
    let hub = meta(crate::sync::OWN)?;
    let own = match &hub {
        Some(id) => id.clone(),
        None => meta("machine_id")?.unwrap_or_default(),
    };
    // Of each volume: its computer, whether that is the hub, and its disk.
    let mut stmt = conn.prepare("SELECT volume_id, last_machine_id, capacity FROM volumes")?;
    let rows = stmt.query_map([], |r| {
        let (id, machine): (String, Option<String>) = (r.get(0)?, r.get(1)?);
        let machine = machine.unwrap_or_else(|| own.clone());
        let on_hub = hub.as_ref() == Some(&machine) || hub.is_none() && id.starts_with("share:");
        let disk = disk_of(&id, r.get(2)?);
        Ok((id, (machine, on_hub, disk)))
    })?;
    let volumes: HashMap<String, (String, bool, String)> = rows.collect::<rusqlite::Result<_>>()?;
    let body = "SELECT body FROM results WHERE name = ?1";
    let body: Option<String> = conn.query_row(body, [NAME], |r| r.get(0)).optional()?;
    let mut known: Overview = body
        .and_then(|b| serde_json::from_str(&b).ok())
        .unwrap_or_default();
    let mut less = |m: &Mended| {
        let of = volumes.get(&m.volume).map(|v| &v.0);
        let mut computers = known.computers.iter_mut();
        let computer = computers.find(|c| Some(&c.machine_id) == of);
        if let Some(part) = computer.and_then(|c| c.parts.get_mut(m.part as usize)) {
            let t = &mut part.tally;
            t.files = t.files.saturating_sub(1);
            t.bytes = t.bytes.saturating_sub(m.bytes);
            t.alike_bytes = t
                .alike_bytes
                .saturating_sub(if m.alike { m.bytes } else { 0 });
        }
    };
    let mut of_group = conn.prepare_cached(
        "SELECT f.entry_id, f.part, f.alike, f.stays, e.deleted_in_scan IS NULL, e.volume_id,
                d.path, e.name, COALESCE(e.allocated_size, e.size)
         FROM findings f JOIN entries e ON e.entry_id = f.entry_id JOIN dirs d ON d.dir_id = e.dir_id
         WHERE f.same = ?1",
    )?;
    let mut drop_it = conn.prepare_cached("DELETE FROM findings WHERE entry_id = ?1")?;
    let mut stay = conn.prepare_cached(
        "UPDATE findings SET part = ?2, stays = NULL, alike = 0 WHERE entry_id = ?1",
    )?;
    let mut point = conn.prepare_cached("UPDATE findings SET stays = ?2 WHERE entry_id = ?1")?;
    for group in groups {
        let rows = of_group.query_map([group], |r| {
            Ok(Mended {
                entry_id: r.get(0)?,
                part: r.get(1)?,
                alike: r.get(2)?,
                stays: r.get(3)?,
                live: r.get(4)?,
                volume: r.get(5)?,
                path: join(&r.get::<_, String>(6)?, &r.get::<_, String>(7)?),
                bytes: r.get::<_, i64>(8)?.max(0) as u64,
            })
        })?;
        let all: Vec<Mended> = rows.collect::<rusqlite::Result<_>>()?;
        let (mut live, gone): (Vec<Mended>, Vec<Mended>) = all.into_iter().partition(|m| m.live);
        for m in &gone {
            less(m);
            drop_it.execute([m.entry_id])?;
        }
        // As `Work::group` does: the likeliest to be kept first.
        live.sort_by_cached_key(|m| (m.part != STAYS, m.path.len(), m.path.clone()));
        for i in 0..live.len() {
            let m = &live[i];
            let dead = |id: i64| gone.iter().any(|g| g.entry_id == id);
            if !m.stays.is_some_and(dead) {
                continue;
            }
            let at = |m: &Mended| volumes.get(&m.volume);
            let group = Group::ALL.get(m.part as usize);
            let fits = |o: &&Mended| {
                let (Some(here), Some(there)) = (at(m), at(o)) else {
                    return false;
                };
                o.entry_id != m.entry_id
                    && match group {
                        Some(Group::OnHub) => there.1,
                        Some(Group::Elsewhere) => here.0 != there.0,
                        Some(Group::Twice) => here.0 == there.0 && here.2 == there.2,
                        _ => here.0 == there.0,
                    }
            };
            let staying = live.iter().filter(|o| o.part == STAYS).find(fits);
            let other = staying.or_else(|| live.iter().find(fits));
            let takes_over = matches!(group, Some(Group::Twice | Group::OtherDrive));
            match other {
                // This one is the copy that stays from now on.
                Some(o) if takes_over && o.part != STAYS => {
                    less(m);
                    stay.execute(params![m.entry_id, STAYS])?;
                    live[i].part = STAYS;
                }
                Some(o) => drop(point.execute(params![m.entry_id, o.entry_id])?),
                None => {
                    less(m);
                    drop_it.execute([m.entry_id])?;
                }
            }
        }
    }
    let kept = "UPDATE results SET body = ?2 WHERE name = ?1";
    conn.execute(kept, params![NAME, serde_json::to_string(&known)?])?;
    let mended = "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT (key) DO NOTHING";
    conn.execute(mended, params![MENDED])?;
    Ok(())
}

/// What the user wants in both places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    File {
        volume_id: String,
        path: String,
    },
    Folder {
        volume_id: String,
        path: String,
    },
    /// Every file with this ending, in small letters and without the dot.
    Type(String),
}

/// The ending of a file's name in small letters, without the dot.
pub fn ending(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((before, end)) if !before.is_empty() => end.to_lowercase(),
        _ => String::new(),
    }
}

impl Kept {
    fn has(&self, volume: &str, file: &str) -> bool {
        match self {
            Kept::File { volume_id, path } => volume_id == volume && path == file,
            Kept::Folder { volume_id, path } => {
                let inside = file.strip_prefix(path.as_str());
                let below = |rest: &str| path.is_empty() || rest.starts_with('/');
                volume_id == volume && inside.is_some_and(below)
            }
            Kept::Type(end) => ending(file) == *end,
        }
    }

    fn row(&self) -> (&'static str, &str, &str) {
        match self {
            Kept::File { volume_id, path } => ("file", volume_id, path),
            Kept::Folder { volume_id, path } => ("folder", volume_id, path),
            Kept::Type(end) => ("type", "", end),
        }
    }
}

pub fn kept(db: &Db) -> Result<Vec<Kept>> {
    let sql = "SELECT kind, volume_id, path FROM keep_both ORDER BY kind, volume_id, path";
    let mut stmt = db.conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        let (kind, volume_id, path): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok(match kind.as_str() {
            "file" => Kept::File { volume_id, path },
            "folder" => Kept::Folder { volume_id, path },
            _ => Kept::Type(path),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Keep these in both places from now on, or no more. [`refresh`] then has something to do.
pub fn set_kept(db: &Db, which: &[Kept], on: bool) -> Result<()> {
    let sql = match on {
        true => {
            "INSERT INTO keep_both (kind, volume_id, path) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING"
        }
        false => "DELETE FROM keep_both WHERE kind = ?1 AND volume_id = ?2 AND path = ?3",
    };
    for one in which {
        let (kind, volume, path) = one.row();
        db.conn.execute(sql, params![kind, volume, path])?;
    }
    outdated(&db.conn)
}

/// The copy that stays when a file goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staying {
    /// `None` for one that only the hub knows.
    pub entry_id: Option<i64>,
    /// Its folder.
    pub folder: Arc<Also>,
    pub name: String,
    pub bytes: u64,
    /// The user wants it wherever it is, so it stays whatever else is chosen.
    pub kept: bool,
}

/// One file of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    pub entry_id: i64,
    pub volume_id: Arc<str>,
    /// Its folder, and its name.
    pub folder: Arc<str>,
    pub name: String,
    pub bytes: u64,
    /// Its copies have the same size and samples, and were not all read in full.
    pub alike: bool,
    /// Files with the same number are the same.
    pub same: i64,
    /// `None` when there is no other, or it is gone since.
    pub stays: Option<Staying>,
}

impl FileRow {
    pub fn path(&self) -> String {
        join(&self.folder, &self.name)
    }
}

/// Whether [`files_of`] has something to say: not after an update that came with other lists.
pub fn is_listed(db: &Db) -> Result<bool> {
    Ok(db.meta(PAIRED)?.is_some())
}

/// The files of a group on this computer, largest first, at most `limit`. Not for a hub's index.
pub fn files(db: &Db, group: Group, limit: usize) -> Result<Vec<FileRow>> {
    let missing = |name| Ok::<_, anyhow::Error>(db.meta(name)?.is_none());
    if missing(LISTED)? || missing(PAIRED)? || db.meta(OUTDATED)?.is_some() {
        refresh(db, true, &|| false)?;
    }
    Ok(files_of(db, None, group, limit)?.unwrap_or_default())
}

/// The same for one computer of an index, or for all but the hub, only reading what is kept. `None`
/// while it was not worked out yet.
pub fn files_of(
    db: &Db,
    machine: Option<&str>,
    group: Group,
    limit: usize,
) -> Result<Option<Vec<FileRow>>> {
    if !is_listed(db)? {
        return Ok(None);
    }
    let hub = db.meta(crate::sync::OWN)?;
    let own = match &hub {
        Some(id) => Some(id.clone()),
        None => db.meta("machine_id")?,
    };
    let mut stmt = db.conn.prepare(
        "SELECT e.entry_id, e.volume_id, d.path, e.name, COALESCE(e.allocated_size, e.size),
                f.alike, f.same, o.entry_id, o.volume_id, od.path, o.name,
                COALESCE(o.allocated_size, o.size), c.computer, c.volume_id, c.mount_point,
                c.filesystem, c.path, c.size
         FROM findings f JOIN entries e ON e.entry_id = f.entry_id
         JOIN dirs d ON d.dir_id = e.dir_id
         LEFT JOIN entries o ON o.entry_id = f.stays AND o.deleted_in_scan IS NULL
         LEFT JOIN dirs od ON od.dir_id = o.dir_id
         LEFT JOIN other_copies c ON c.copy_id = f.there
         WHERE f.part = ?1 AND e.deleted_in_scan IS NULL AND e.volume_id IN (
             SELECT volume_id FROM volumes
             WHERE COALESCE(last_machine_id, ?4) = COALESCE(?3, last_machine_id, ?4)
               AND (?3 IS NOT NULL OR ?5 IS NULL OR COALESCE(last_machine_id, ?4) <> ?5))
         ORDER BY 5 DESC, e.volume_id, d.path, e.name LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![group as i64, limit as i64, machine, own, hub])?;
    // Most files are in a folder with others; its path is kept once.
    let mut texts: HashMap<String, Arc<str>> = HashMap::new();
    let mut text = |t: &str| match texts.get(t) {
        Some(known) => known.clone(),
        None => {
            let new: Arc<str> = t.into();
            texts.insert(t.to_string(), new.clone());
            new
        }
    };
    let mut folders: HashMap<(String, Option<String>, String), Arc<Also>> = HashMap::new();
    let mut folder = |also: Also| {
        let key = (
            also.volume_id.clone(),
            also.computer.clone(),
            also.path.clone(),
        );
        let new = || Arc::new(also);
        folders.entry(key).or_insert_with(new).clone()
    };
    let size = |n: i64| n.max(0) as u64;
    let both = kept(db)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let stays = if let Some(entry_id) = r.get::<_, Option<i64>>(7)? {
            let folder = folder(Also {
                computer: None,
                volume_id: r.get(8)?,
                mount_point: None,
                filesystem: None,
                path: r.get(9)?,
            });
            let name: String = r.get(10)?;
            let path = || join(&folder.path, &name);
            Some(Staying {
                entry_id: Some(entry_id),
                kept: both.iter().any(|k| k.has(&folder.volume_id, &path())),
                folder,
                name,
                bytes: size(r.get(11)?),
            })
        } else if let Some(path) = r.get::<_, Option<String>>(16)? {
            let (above, name) = path.rsplit_once('/').unwrap_or(("", &path));
            Some(Staying {
                entry_id: None,
                folder: folder(Also {
                    computer: r.get(12)?,
                    volume_id: r.get(13)?,
                    mount_point: r.get(14)?,
                    filesystem: r.get(15)?,
                    path: above.to_string(),
                }),
                name: name.to_string(),
                bytes: size(r.get(17)?),
                kept: false,
            })
        } else {
            None
        };
        out.push(FileRow {
            entry_id: r.get(0)?,
            volume_id: text(r.get_ref(1)?.as_str()?),
            folder: text(r.get_ref(2)?.as_str()?),
            name: r.get(3)?,
            bytes: size(r.get(4)?),
            alike: r.get(5)?,
            same: r.get(6)?,
            stays,
        });
    }
    Ok(Some(out))
}

/// One place of a file, on this computer or another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileCopy {
    /// `None` when it is on this computer.
    pub also: Option<Also>,
    pub on_hub: bool,
    pub volume_id: String,
    pub path: String,
    pub size: u64,
    pub mtime_ns: Option<i64>,
    pub hash: Option<Vec<u8>>,
    pub sample: Option<Vec<u8>>,
    pub entry_id: Option<i64>,
}

/// Whether [`copies`] can tell the places of single files; an index of several computers has them
/// in its entries instead.
pub(crate) fn has_findings(db: &Db) -> Result<bool> {
    Ok(db.meta(LISTED)?.is_some())
}

/// Every known place of a file, itself first, then the hub's.
pub fn copies(db: &Db, entry_id: i64) -> Result<Vec<FileCopy>> {
    let mut stmt = db.conn.prepare(
        "SELECT e.volume_id, d.path, e.name, e.size, e.mtime_ns, e.content_hash, s.sample, e.entry_id
         FROM findings f JOIN findings o ON o.same = f.same JOIN entries e ON e.entry_id = o.entry_id
         JOIN dirs d ON d.dir_id = e.dir_id LEFT JOIN samples s ON s.entry_id = e.entry_id
         WHERE f.entry_id = ?1 AND e.deleted_in_scan IS NULL
         ORDER BY e.entry_id <> ?1, e.volume_id, d.path, e.name LIMIT 200",
    )?;
    let rows = stmt.query_map([entry_id], |r| {
        let folder: String = r.get(1)?;
        let name: String = r.get(2)?;
        Ok(FileCopy {
            also: None,
            on_hub: false,
            volume_id: r.get(0)?,
            path: join(&folder, &name),
            size: r.get::<_, i64>(3)? as u64,
            mtime_ns: r.get(4)?,
            hash: r.get(5)?,
            sample: r.get(6)?,
            entry_id: r.get(7)?,
        })
    })?;
    let own: Vec<FileCopy> = rows.collect::<rusqlite::Result<_>>()?;
    let hash = own.iter().find_map(|c| c.hash.clone());
    let sample = own.iter().find_map(|c| c.sample.clone());
    let mut stmt = db.conn.prepare(
        "SELECT computer, volume_id, mount_point, filesystem, path, on_hub, size, mtime_ns, hash,
                sample
         FROM other_copies WHERE hash = ?1 OR sample = ?2 ORDER BY on_hub DESC, computer, path",
    )?;
    let rows = stmt.query_map(params![hash, sample], |r| {
        let also = Also {
            computer: Some(r.get(0)?),
            volume_id: r.get(1)?,
            mount_point: r.get(2)?,
            filesystem: r.get(3)?,
            path: r.get(4)?,
        };
        Ok(FileCopy {
            volume_id: also.volume_id.clone(),
            path: also.path.clone(),
            also: Some(also),
            on_hub: r.get(5)?,
            size: r.get::<_, i64>(6)? as u64,
            mtime_ns: r.get(7)?,
            hash: r.get(8)?,
            sample: r.get(9)?,
            entry_id: None,
        })
    })?;
    let mut others: Vec<FileCopy> = rows.collect::<rusqlite::Result<_>>()?;
    others.retain(|c| hash.is_none() || c.hash.is_none() || c.hash == hash);
    let mut own = own.into_iter();
    let mut out: Vec<FileCopy> = own.next().into_iter().collect();
    out.append(&mut others);
    out.extend(own);
    Ok(out)
}

/// The samples of these entries that the hub has files of it did not read in full.
pub fn samples_to_confirm(db: &Db, entries: &[i64]) -> Result<Vec<Vec<u8>>> {
    let mut stmt = db.conn.prepare(
        "SELECT s.sample FROM samples s WHERE s.entry_id = ?1 AND EXISTS (
             SELECT 1 FROM other_copies o
             WHERE o.sample = s.sample AND o.on_hub = 1 AND o.hash IS NULL)",
    )?;
    let mut out = Vec::new();
    for id in entries {
        let found: Option<Vec<u8>> = stmt.query_row([id], |r| r.get(0)).optional()?;
        out.extend(found);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Files whose copies on the hub are only alike.
pub fn alike_on_hub(db: &Db) -> Result<Vec<i64>> {
    let sql = "SELECT entry_id FROM findings WHERE part = ?1 AND alike = 1";
    let mut stmt = db.conn.prepare(sql)?;
    let rows = stmt.query_map([Group::OnHub as i64], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
