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
//! folders and not of files. Worked out after a scan and kept in `results`.

use std::cmp::Reverse;
use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::tree::{join, Tree};

/// Folders named in each group; the figures are of all.
const NAMED: usize = 300;
const NAME: &str = "whereabouts";
/// What the hub said of this computer's files.
const ANSWER: &str = "whereabouts-from-hub";
const OUTDATED: &str = "whereabouts_outdated";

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
        None => work_out(db, &|| false),
    }
}

/// Keep what the hub said of this computer.
pub fn keep_answer(db: &Db, answer: &Whereabouts) -> Result<()> {
    keep(db, ANSWER, answer.made_at, answer)
}

pub fn answer(db: &Db) -> Result<Option<Whereabouts>> {
    stored(db, ANSWER)
}

pub(crate) fn forget_answer(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM results WHERE name = ?1", params![ANSWER])?;
    Ok(())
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
    let outdated_before = db.meta(OUTDATED)?.is_some();
    if !changed && !outdated_before && stored::<Overview>(db, NAME)?.is_some() {
        return Ok(());
    }
    // Before the work, so that what comes in meanwhile is not forgotten.
    db.conn
        .execute("DELETE FROM meta WHERE key = ?1", params![OUTDATED])?;
    let made = work_out(db, stopped)?;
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
}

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
             WHERE {LIVE} GROUP BY e.size;"
    ))?;
    let mut work = Work::load(db, hub.as_deref(), &own)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT COALESCE(e.content_hash, k.hash, s.sample), e.size,
                COALESCE(e.allocated_size, e.size), e.dir_id, e.name, COALESCE(e.nlink, 1),
                e.file_id, e.mtime_ns, e.content_hash IS NOT NULL, s.sample IS NOT NULL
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
            hashed: r.get(8)?,
            sampled: r.get(9)?,
            links: r.get(5)?,
            file_id: r.get(6)?,
            mtime_ns: r.get(7)?,
        });
    }
    work.group(group)?;
    let made = work.finish(own);
    drop(rows);
    drop(stmt);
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
        Ok(Work {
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

    /// Files with the same contents, as far as is known.
    fn group(&mut self, copies: Vec<Copy>) -> Result<()> {
        let mut copies = self.one_per_file(copies);
        if copies.is_empty() {
            return Ok(());
        }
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
        let mut said: Vec<(usize, Group, usize, Option<usize>)> = Vec::new();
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
                    said.push((machine, Group::OnHub, at, Some(there)));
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
                said.push((machine, Group::Twice, at, first_here));
            } else if first != Some(at) {
                said.push((machine, Group::OtherDrive, at, first));
            } else if copies.iter().filter(|o| ours(o)).count() > 1 {
                // This is the one that stays.
            } else if let Some(there) = witness(c, &|o| !ours(o)) {
                said.push((machine, Group::Elsewhere, at, Some(there)));
            } else {
                said.push((machine, Group::Only, at, None));
            }
        }
        let on_hub = copies.iter().any(|c| self.volume(c).hub);
        if !on_hub && owners.len() > 1 {
            let sure = copies.iter().all(|c| c.hashed);
            self.between.add(copies[0].allocated, sure);
        }
        for (machine, group, at, other) in said {
            let c = &copies[at];
            if group == Group::Only && !self.is_alone(c)? {
                self.not_known[machine].add(c.allocated, true);
                continue;
            }
            let other = other.map(|i| &copies[i]);
            let sure = other.is_none_or(|o| o.hashed && c.hashed);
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
        let (files, unread, only_hashed, only_sampled): (i64, i64, i64, i64) =
            self.sizes.query_row([c.size], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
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
