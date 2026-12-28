//! The hub's side: another machine's folders among its own rows.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::outgoing::entries;
use super::{
    Batch, Done, EntryState, FolderState, Hello, ListingState, Part, VolumeState, Welcome, PROTOCOL,
};
use crate::db::{Db, SCHEMA_VERSION};
use crate::store::{self, Dirs, NewEntry};
use crate::tree::join;

/// This index, for the agents to know it by.
const INDEX: &str = "index_id";

/// Sizes asked for at once, the largest first.
const WANTED: i64 = 100_000;

/// Files up to this size have no samples; see `compare`.
const SMALL: i64 = 3 * (64 << 10);

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

/// The answer to an agent that has proved who it is.
pub fn welcome(db: &Db, hello: &Hello) -> Result<Welcome> {
    if hello.protocol != PROTOCOL || hello.schema != SCHEMA_VERSION {
        let older = (hello.protocol, hello.schema) < (PROTOCOL, SCHEMA_VERSION);
        let which = if older { "this computer" } else { "the hub" };
        return Ok(Welcome::Refused(format!(
            "NasDedup on the two is of different versions; update {which}"
        )));
    }
    if db.meta("machine_id")?.as_ref() == Some(&hello.machine_id) {
        return Ok(Welcome::Refused(
            "this is the hub's own index; it needs no sync".into(),
        ));
    }
    let index = match db.meta(INDEX)? {
        Some(index) => index,
        None => {
            let index = uuid::Uuid::new_v4().to_string();
            db.set_meta(INDEX, &index)?;
            index
        }
    };
    db.conn.execute(
        "INSERT INTO machines (machine_id, hostname, os, arch, agent_version, enrolled_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (machine_id) DO UPDATE SET hostname = excluded.hostname, os = excluded.os,
             arch = excluded.arch, agent_version = excluded.agent_version",
        params![
            hello.machine_id,
            hello.hostname,
            hello.os,
            hello.arch,
            hello.version,
            now()
        ],
    )?;
    abandon(db, &hello.machine_id)?;
    let received = received(&db.conn, &hello.machine_id)?;
    Ok(Welcome::Ready { index, received })
}

fn received(conn: &Connection, machine: &str) -> Result<u64> {
    let n: Option<i64> = conn
        .query_row(
            "SELECT received FROM senders WHERE machine_id = ?1",
            params![machine],
            |r| r.get(0),
        )
        .optional()?;
    Ok(n.unwrap_or(0) as u64)
}

/// A machine's connection ended: volumes it had begun are not done.
pub fn abandon(db: &Db, machine: &str) -> Result<()> {
    db.conn.execute(
        "UPDATE scans SET status = 'interrupted' WHERE machine_id = ?1 AND status = 'running'",
        params![machine],
    )?;
    Ok(())
}

/// Store a batch, all of it or nothing. One that is stored already changes nothing.
pub fn take(db: &mut Db, machine: &str, batch: &Batch) -> Result<Done> {
    let tx = db.conn.transaction()?;
    let last = received(&tx, machine)?;
    if batch.number == last {
        return Ok(Done::default());
    }
    if batch.number != last + 1 {
        bail!("batch {} does not follow {last}; sync again", batch.number);
    }
    let mut taker = Taker {
        conn: &tx,
        machine,
        dirs: HashMap::new(),
        scans: HashMap::new(),
        tag_ids: HashMap::new(),
        tagged: store::any_tagged(&tx)?,
        changed: false,
        done: Done::default(),
    };
    for part in &batch.parts {
        taker.part(part)?;
    }
    let (done, changed) = (taker.done, taker.changed);
    if changed {
        crate::siblings::outdated(&tx)?;
        crate::alike::outdated(&tx)?;
        crate::whereabouts::outdated(&tx)?;
        crate::figures::outdated(&tx)?;
    }
    tx.execute(
        "INSERT INTO senders (machine_id, received, last_sync) VALUES (?1, ?2, ?3)
         ON CONFLICT (machine_id) DO UPDATE SET received = excluded.received,
             last_sync = excluded.last_sync",
        params![machine, batch.number as i64, now()],
    )?;
    tx.commit()?;
    Ok(done)
}

struct Taker<'a> {
    conn: &'a Connection,
    machine: &'a str,
    dirs: HashMap<String, Dirs>,
    /// The scan that stands for this sync of a volume.
    scans: HashMap<String, i64>,
    tag_ids: HashMap<(String, String, String), i64>,
    /// Whether any entry has a tag, so that those of a folder have to be read.
    tagged: bool,
    changed: bool,
    done: Done,
}

impl Taker<'_> {
    fn part(&mut self, part: &Part) -> Result<()> {
        match part {
            Part::Volume(state) => self.volume(state),
            Part::Folder(folder) => self.folder(folder),
            Part::VolumeDone(id) => self.volume_done(id),
            Part::Flags(volume, flags) => self.flags(volume, flags),
            Part::Listing(listing) => self.listing(listing),
            Part::Owners(owners) => {
                for (id, name) in owners {
                    store::set_owner_name(self.conn, self.machine, id, name)?;
                }
                Ok(())
            }
        }
    }

    /// The scan a volume's folders are recorded under. Only a volume this machine began has one.
    fn scan(&mut self, volume: &str) -> Result<i64> {
        if let Some(scan) = self.scans.get(volume) {
            return Ok(*scan);
        }
        let scan = self
            .conn
            .query_row(
                "SELECT scan_id FROM scans
                 WHERE machine_id = ?1 AND volume_id = ?2 AND status = 'running'
                 ORDER BY scan_id DESC LIMIT 1",
                params![self.machine, volume],
                |r| r.get(0),
            )
            .optional()?
            .with_context(|| format!("volume {volume} was not begun"))?;
        self.scans.insert(volume.to_string(), scan);
        Ok(scan)
    }

    fn volume(&mut self, v: &VolumeState) -> Result<()> {
        let other: Option<String> = self
            .conn
            .query_row(
                "SELECT COALESCE(m.hostname, v.last_machine_id) FROM volumes v
                 LEFT JOIN machines m ON m.machine_id = v.last_machine_id
                 WHERE v.volume_id = ?1 AND v.last_machine_id <> ?2",
                params![v.volume_id, self.machine],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(other) = other {
            let why = format!("it is in the index as a volume of {other}");
            self.done.refused.push((v.volume_id.clone(), why));
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO rules (version, body, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (version) DO NOTHING",
            params![v.rules_version, v.rules, now()],
        )?;
        self.conn.execute(
            "INSERT INTO scans (machine_id, volume_id, root_path, started_at, ended_at, rules_id,
                 status, completed, error_count, stats)
             VALUES (?1, ?2, ?3, ?4, ?5, (SELECT rules_id FROM rules WHERE version = ?6),
                 'running', 0, ?7, ?8)",
            params![
                self.machine,
                v.volume_id,
                v.root_path,
                v.started_at,
                v.ended_at,
                v.rules_version,
                v.error_count,
                v.stats
            ],
        )?;
        let scan = self.conn.last_insert_rowid();
        self.scans.insert(v.volume_id.clone(), scan);
        self.conn.execute(
            "INSERT INTO volumes (volume_id, identified, label, filesystem, mount_point, capacity,
                 free, last_machine_id, last_scan_id, detected_id, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (volume_id) DO UPDATE SET identified = excluded.identified,
                 label = excluded.label, filesystem = excluded.filesystem,
                 mount_point = excluded.mount_point, capacity = excluded.capacity,
                 free = excluded.free, last_scan_id = excluded.last_scan_id,
                 detected_id = excluded.detected_id, last_seen_at = excluded.last_seen_at",
            params![
                v.volume_id,
                v.identified,
                v.label,
                v.filesystem,
                v.mount_point,
                v.capacity,
                v.free,
                self.machine,
                scan,
                v.detected_id,
                v.last_seen_at
            ],
        )?;
        // What a computer marks is for its own reports; here the hub's marks count.
        let own: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1 AND value = ?2)",
            params![super::OWN, self.machine],
            |r| r.get(0),
        )?;
        if own {
            self.marks(v)?;
        }
        for (path, kind, message) in &v.errors {
            self.conn
                .prepare_cached(
                    "INSERT INTO scan_errors (scan_id, path, kind, message)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![scan, path, kind, message])?;
        }
        if let Some(s) = &v.space {
            self.conn.execute(
                "INSERT INTO space (scan_id, volume_id, taken_at, whole_volume, capacity, free,
                     scanned_bytes, scanned_allocated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    scan,
                    v.volume_id,
                    s.taken_at,
                    s.whole_volume,
                    s.capacity,
                    s.free,
                    s.scanned_bytes,
                    s.scanned_allocated
                ],
            )?;
            for (kind, detail, bytes, in_scan, method) in &s.items {
                self.conn.execute(
                    "INSERT INTO space_items (scan_id, kind, detail, bytes, in_scan, method)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![scan, kind, detail, bytes, in_scan, method],
                )?;
            }
        }
        Ok(())
    }

    fn marks(&mut self, v: &VolumeState) -> Result<()> {
        self.conn.execute(
            "UPDATE volumes SET permanent = ?2 WHERE volume_id = ?1",
            params![v.volume_id, v.permanent],
        )?;
        self.conn.execute(
            "DELETE FROM reference_marks WHERE volume_id = ?1",
            params![v.volume_id],
        )?;
        for (path, reference) in &v.marks {
            self.conn.execute(
                "INSERT INTO reference_marks (volume_id, path, is_reference) VALUES (?1, ?2, ?3)",
                params![v.volume_id, path, reference],
            )?;
        }
        Ok(())
    }

    fn flags(&mut self, volume: &str, flags: &[(String, String, String, String)]) -> Result<()> {
        let scan = self.scan(volume)?;
        for (dir, name, reason, detail) in flags {
            self.conn
                .prepare_cached(
                    "INSERT INTO expansion_flags (scan_id, entry_id, reason, detail)
                     SELECT ?1, e.entry_id, ?5, ?6 FROM dirs d
                     JOIN entries e ON e.dir_id = d.dir_id
                     WHERE d.volume_id = ?2 AND d.path = ?3 AND e.name = ?4
                       AND e.deleted_in_scan IS NULL LIMIT 1
                     ON CONFLICT DO NOTHING",
                )?
                .execute(params![scan, volume, dir, name, reason, detail])?;
        }
        Ok(())
    }

    fn volume_done(&mut self, id: &str) -> Result<()> {
        let scan = self.scan(id)?;
        // Folders that came in a sync that was cut off are as good now as those of this one.
        let cut_off: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM scans WHERE machine_id = ?1 AND volume_id = ?2
                 AND completed = 0 AND scan_id < ?3)",
            params![self.machine, id, scan],
            |r| r.get(0),
        )?;
        if cut_off {
            self.conn.execute(
                "UPDATE entries SET last_scan = ?3 WHERE volume_id = ?2 AND last_scan IN (
                     SELECT scan_id FROM scans WHERE machine_id = ?1 AND volume_id = ?2
                         AND completed = 0 AND scan_id < ?3)",
                params![self.machine, id, scan],
            )?;
        }
        // Complete, whatever the agent's own scan was: a folder it did not finish says so itself.
        self.conn.execute(
            "UPDATE scans SET status = 'completed', completed = 1 WHERE scan_id = ?1",
            params![scan],
        )?;
        self.scans.remove(id);
        Ok(())
    }

    fn folder(&mut self, f: &FolderState) -> Result<()> {
        let scan = self.scan(&f.volume_id)?;
        let dirs = self.dirs.entry(f.volume_id.clone());
        let dirs = dirs.or_insert_with(|| Dirs::new(&f.volume_id));
        let dir = dirs.id(self.conn, &f.path)?;
        let provider = f.sync_provider.as_deref();
        store::set_sync_provider(self.conn, &f.volume_id, &f.path, provider)?;
        let mut known: HashMap<String, (i64, EntryState)> =
            entries(self.conn, dir, self.tagged, false)?
                .into_iter()
                .map(|(id, e)| (e.name.clone(), (id, e)))
                .collect();
        for entry in &f.entries {
            match known.remove(&entry.name) {
                Some((_, old)) if old == *entry => {}
                Some((id, old)) if same_content(&old, entry) => {
                    self.changed = true;
                    let new = self.new_entry(&f.volume_id, dir, entry, scan);
                    store::update_entry(self.conn, id, &new)?;
                    self.rest(id, entry, scan)?;
                }
                old => {
                    self.changed = true;
                    if let Some((id, old)) = old {
                        self.end(f, id, &old, scan, "changed")?;
                    }
                    let new = self.new_entry(&f.volume_id, dir, entry, scan);
                    let id = store::insert_entry(self.conn, &new)?;
                    self.rest(id, entry, scan)?;
                }
            }
        }
        for (id, old) in known.into_values() {
            self.changed = true;
            self.end(f, id, &old, scan, "deleted")?;
        }
        Ok(())
    }

    fn end(&self, f: &FolderState, id: i64, old: &EntryState, scan: i64, why: &str) -> Result<()> {
        store::end_entry(self.conn, id, scan, why)?;
        if old.kind == "dir" && !old.name.is_empty() {
            let below = join(&f.path, &old.name);
            store::end_subtree(self.conn, &f.volume_id, &below, scan, why, id)?;
        }
        Ok(())
    }

    fn new_entry<'e>(
        &self,
        volume_id: &'e str,
        dir_id: i64,
        e: &'e EntryState,
        scan: i64,
    ) -> NewEntry<'e> {
        NewEntry {
            volume_id,
            dir_id,
            name: &e.name,
            kind: &e.kind,
            size: e.size as u64,
            allocated: e.allocated.map(|n| n as u64),
            mtime_ns: e.mtime_ns,
            // Only the machine that has the file can use it.
            ctime_ns: None,
            created_ns: e.created_ns,
            file_id: e.file_id.as_deref(),
            nlink: e.nlink.map(|n| n as u64),
            owner: e.owner.as_deref(),
            detected_type: e.detected_type.as_deref(),
            content_hash: e.content.as_deref(),
            crc32: e.crc32.map(|n| n as u32),
            scan_level: e.level as u8,
            scan,
            note: e.note.as_deref(),
        }
    }

    /// What is not in `NewEntry`.
    fn rest(&mut self, id: i64, e: &EntryState, scan: i64) -> Result<()> {
        if let Some(hash) = &e.content {
            let kind = e.detected_type.as_deref();
            store::insert_content(self.conn, hash, e.size as u64, kind, scan)?;
        }
        let rollup = e.rollup;
        self.conn
            .prepare_cached(
                "UPDATE entries SET incomplete = ?2, rollup_bytes = ?3, rollup_files = ?4,
                     rollup_allocated = ?5 WHERE entry_id = ?1",
            )?
            .execute(params![
                id,
                e.incomplete,
                rollup.map(|r| r.0),
                rollup.map(|r| r.1),
                rollup.map(|r| r.2)
            ])?;
        match &e.sample {
            Some(sample) => self
                .conn
                .prepare_cached(
                    "INSERT INTO samples (entry_id, sample) VALUES (?1, ?2)
                     ON CONFLICT (entry_id) DO UPDATE SET sample = excluded.sample",
                )?
                .execute(params![id, sample])?,
            None => self
                .conn
                .prepare_cached("DELETE FROM samples WHERE entry_id = ?1")?
                .execute(params![id])?,
        };
        if !e.tags.is_empty() || self.tagged {
            let mut ids = Vec::new();
            for tag in &e.tags {
                ids.push(self.tag(tag)?);
            }
            store::set_tags(self.conn, id, &ids)?;
            self.tagged |= !ids.is_empty();
        }
        Ok(())
    }

    fn tag(&mut self, tag: &(String, String, String)) -> Result<i64> {
        if let Some(id) = self.tag_ids.get(tag) {
            return Ok(*id);
        }
        let (glob, name, reason) = tag;
        self.conn.execute(
            "INSERT INTO tags (glob, tag, reason) VALUES (?1, ?2, ?3)
             ON CONFLICT (glob, tag, reason) DO NOTHING",
            params![glob, name, reason],
        )?;
        let id = self.conn.query_row(
            "SELECT tag_id FROM tags WHERE glob = ?1 AND tag = ?2 AND reason = ?3",
            params![glob, name, reason],
            |r| r.get(0),
        )?;
        self.tag_ids.insert(tag.clone(), id);
        Ok(id)
    }

    fn listing(&mut self, l: &ListingState) -> Result<()> {
        let hash = l.content.as_ref().context("a listing of nothing")?;
        // One the hub made itself, or has from another machine, is as good.
        let known: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT handler_version, complete FROM containers
                 WHERE content_hash = ?1 AND handler_id = ?2",
                params![hash, l.handler],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if known.is_some_and(|known| known >= (l.version, l.complete)) {
            return Ok(());
        }
        self.changed = true;
        self.conn
            .prepare_cached("DELETE FROM members WHERE container_hash = ?1")?
            .execute(params![hash])?;
        if l.look.as_ref().is_some_and(|look| !look.is_sound()) {
            bail!("a look that cannot be");
        }
        crate::store::save_look(self.conn, hash, l.look.as_ref())?;
        self.conn.execute(
            "INSERT INTO containers (content_hash, handler_id, handler_version, members,
                 expanded_bytes, complete, note, indexed_scan)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)
             ON CONFLICT (content_hash) DO UPDATE SET handler_id = excluded.handler_id,
                 handler_version = excluded.handler_version, members = excluded.members,
                 expanded_bytes = excluded.expanded_bytes, complete = excluded.complete,
                 note = excluded.note, indexed_scan = excluded.indexed_scan",
            params![
                hash,
                l.handler,
                l.version,
                l.members.len() as i64,
                l.expanded,
                l.complete,
                l.note
            ],
        )?;
        let mut insert = self.conn.prepare_cached(
            "INSERT INTO members (container_hash, path, kind, size, mtime_ns, created_ns,
                 local_time, crc32, content_hash, detected_type, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for m in &l.members {
            insert.execute(params![
                hash,
                m.path,
                m.kind,
                m.size,
                m.mtime_ns,
                m.created_ns,
                m.local_time,
                m.crc32,
                m.content,
                m.detected_type,
                m.note
            ])?;
        }
        Ok(())
    }
}

/// Whether a row stands for the same version of a file, of which more or less is known now.
fn same_content(old: &EntryState, new: &EntryState) -> bool {
    if old.kind != new.kind {
        return false;
    }
    if new.kind != "file" {
        return true;
    }
    old.size == new.size
        && match (&old.content, &new.content) {
            (Some(a), Some(b)) => a == b,
            _ => old.mtime_ns == new.mtime_ns,
        }
}

/// Sizes of which this machine has files without a sample, or small ones without a hash, and some
/// other volume has one that was not read in full. Of files hashed on both sides all is known.
pub fn wanted(db: &Db, machine: &str) -> Result<Vec<u64>> {
    db.large_cache()?;
    let mut stmt = db.conn.prepare(
        "SELECT DISTINCT e.size FROM entries e JOIN volumes v ON v.volume_id = e.volume_id
         WHERE v.last_machine_id = ?1 AND e.kind = 'file' AND e.deleted_in_scan IS NULL
           AND +e.parent_entry IS NULL AND e.size > 0
           AND (e.size > ?2 OR e.content_hash IS NULL)
           AND NOT EXISTS (SELECT 1 FROM samples s WHERE s.entry_id = e.entry_id)
           AND EXISTS (SELECT 1 FROM entries o WHERE o.size = e.size AND o.kind = 'file'
                 AND o.deleted_in_scan IS NULL AND +o.parent_entry IS NULL
                 AND o.volume_id <> e.volume_id
                 AND (o.content_hash IS NULL OR e.content_hash IS NULL))
         ORDER BY e.size DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![machine, SMALL, WANTED], |r| r.get::<_, i64>(0))?;
    let sizes: rusqlite::Result<Vec<i64>> = rows.collect();
    Ok(sizes?.into_iter().map(|n| n as u64).collect())
}

/// Another machine that sends its index here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SenderRow {
    pub machine_id: String,
    pub hostname: String,
    pub os: String,
    pub last_sync: i64,
    pub files: u64,
    pub bytes: u64,
}

pub fn senders(db: &Db) -> Result<Vec<SenderRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT s.machine_id, COALESCE(m.hostname, s.machine_id), COALESCE(m.os, ''), s.last_sync,
                (SELECT COUNT(*) FROM volumes v JOIN entries e ON e.volume_id = v.volume_id
                 WHERE v.last_machine_id = s.machine_id AND e.kind = 'file'
                   AND e.deleted_in_scan IS NULL),
                (SELECT COALESCE(SUM(e.size), 0) FROM volumes v
                 JOIN entries e ON e.volume_id = v.volume_id
                 WHERE v.last_machine_id = s.machine_id AND e.kind = 'file'
                   AND e.deleted_in_scan IS NULL)
         FROM senders s LEFT JOIN machines m ON m.machine_id = s.machine_id
         WHERE s.machine_id <> COALESCE((SELECT value FROM meta WHERE key = 'own_machine'), '')
         ORDER BY 2",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SenderRow {
            machine_id: r.get(0)?,
            hostname: r.get(1)?,
            os: r.get(2)?,
            last_sync: r.get(3)?,
            files: r.get::<_, i64>(4)? as u64,
            bytes: r.get::<_, i64>(5)? as u64,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Take everything a machine sent out of the combined index, history and all. The only place where
/// rows are deleted: the user shut the computer out, and its own index is elsewhere.
pub fn purge(db: &mut Db, machine: &str) -> Result<()> {
    if db.meta(super::OWN)?.as_deref() == Some(machine) {
        bail!("this is the hub itself");
    }
    let tx = db.conn.transaction()?;
    let volumes: Vec<String> = {
        let mut stmt = tx.prepare("SELECT volume_id FROM volumes WHERE last_machine_id = ?1")?;
        let rows = stmt.query_map(params![machine], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    const ENTRIES: &str = "entry_id IN (SELECT entry_id FROM entries WHERE volume_id = ?1)";
    for volume in &volumes {
        for table in ["samples", "entry_tags", "rollups", "expansion_flags"] {
            let sql = format!("DELETE FROM {table} WHERE {ENTRIES}");
            tx.execute(&sql, params![volume])?;
        }
        for table in ["entries", "dirs", "reference_marks", "volumes"] {
            let sql = format!("DELETE FROM {table} WHERE volume_id = ?1");
            tx.execute(&sql, params![volume])?;
        }
    }
    for table in ["scan_errors", "space", "space_items"] {
        let of = "scan_id IN (SELECT scan_id FROM scans WHERE machine_id = ?1)";
        tx.execute(&format!("DELETE FROM {table} WHERE {of}"), params![machine])?;
    }
    for table in ["scans", "owners", "senders", "machines"] {
        let sql = format!("DELETE FROM {table} WHERE machine_id = ?1");
        tx.execute(&sql, params![machine])?;
    }
    // Archives only it had, and then those that were only inside of them.
    loop {
        let gone = tx.execute(
            "DELETE FROM containers WHERE NOT EXISTS (
                 SELECT 1 FROM entries e WHERE e.content_hash = containers.content_hash)
               AND NOT EXISTS (
                 SELECT 1 FROM members m WHERE m.content_hash = containers.content_hash)",
            [],
        )?;
        tx.execute(
            "DELETE FROM members WHERE NOT EXISTS (
                 SELECT 1 FROM containers c WHERE c.content_hash = members.container_hash)",
            [],
        )?;
        if gone == 0 {
            break;
        }
    }
    tx.execute(
        "DELETE FROM looks WHERE NOT EXISTS (
             SELECT 1 FROM containers c WHERE c.content_hash = looks.content_hash)",
        [],
    )?;
    tx.execute(
        "DELETE FROM content WHERE NOT EXISTS (
             SELECT 1 FROM entries e WHERE e.content_hash = content.sha256)",
        [],
    )?;
    tx.execute("DELETE FROM results", [])?;
    Ok(tx.commit()?)
}
