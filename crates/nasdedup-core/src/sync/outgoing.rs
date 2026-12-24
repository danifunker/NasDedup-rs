//! The agent's side: finding out what differs from what the hub has.

use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use super::{
    Batch, Done, EntryState, FolderState, ListingState, MemberState, Part, SpaceState, VolumeState,
};
use crate::db::Db;

/// Entries and members in one batch, more or less: some megabytes of text.
const BATCH: usize = 5000;

/// Problems of a scan that are sent; all are counted.
const ERRORS: i64 = 1000;

/// The hub's index this machine's digests are about, and the last batch it confirmed.
const HUB: &str = "sync_hub";
const CONFIRMED: &str = "sync_confirmed";

/// Volumes that are on another machine.
const SHARE: &str = "share:%";

/// What was sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Sent {
    pub folders: u64,
    pub entries: u64,
    pub listings: u64,
    /// Volumes the hub does not take from this machine, and why.
    pub refused: Vec<(String, String)>,
    /// Everything was sent anew, since the hub has another index than before.
    pub anew: bool,
}

/// Forget what the hub has.
pub fn reset(db: &Db) -> Result<()> {
    db.conn.execute_batch(
        "DELETE FROM sync_folders; DELETE FROM sync_volumes; DELETE FROM sync_listings;
         DELETE FROM wanted_sizes; DELETE FROM meta WHERE key IN ('sync_hub', 'sync_confirmed');",
    )?;
    super::others::forget_others(db)
}

/// What is to be remembered once the hub confirms a batch.
enum Remember {
    Folder(i64, Option<Vec<u8>>),
    Volume(String, Vec<u8>),
    Listing(Vec<u8>, i64),
}

/// Hands a batch over and waits until it is stored.
pub type Deliver<'a> = dyn FnMut(Batch) -> Result<Done> + 'a;

struct Sender<'a> {
    db: &'a mut Db,
    deliver: &'a mut Deliver<'a>,
    number: u64,
    parts: Vec<Part>,
    weight: usize,
    remember: Vec<Remember>,
    sent: Sent,
}

/// Send everything that differs from what the hub has: `index` and `received` are from its welcome.
pub fn send<'a>(
    db: &'a mut Db,
    index: &str,
    received: u64,
    deliver: &'a mut Deliver<'a>,
    stopped: &dyn Fn() -> bool,
) -> Result<Sent> {
    let known = db.meta(HUB)?;
    let confirmed: u64 = db
        .meta(CONFIRMED)?
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    // One more is a batch that was stored while the answer got lost: it is sent again, as another.
    let agree = known.as_deref() == Some(index)
        && (received == confirmed || Some(received) == confirmed.checked_add(1));
    if !agree {
        reset(db)?;
    }
    db.set_meta(HUB, index)?;
    db.set_meta(CONFIRMED, &received.to_string())?;
    let mut sender = Sender {
        db,
        deliver,
        number: received,
        parts: Vec::new(),
        weight: 0,
        remember: Vec::new(),
        sent: Sent {
            anew: !agree && known.is_some(),
            ..Sent::default()
        },
    };
    sender.owners()?;
    for volume in volumes(&sender.db.conn)? {
        sender.volume(&volume, stopped)?;
    }
    sender.listings(stopped)?;
    sender.flush()?;
    Ok(sender.sent)
}

/// Keep the sizes the hub asks samples of, in place of those it asked for before.
pub fn want(db: &mut Db, sizes: &[u64]) -> Result<()> {
    let tx = db.conn.transaction()?;
    tx.execute("DELETE FROM wanted_sizes", [])?;
    for size in sizes {
        tx.prepare_cached("INSERT INTO wanted_sizes (size) VALUES (?1) ON CONFLICT DO NOTHING")?
            .execute(params![*size as i64])?;
    }
    Ok(tx.commit()?)
}

fn volumes(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT volume_id FROM volumes
         WHERE last_scan_id IS NOT NULL AND volume_id NOT LIKE ?1 ORDER BY volume_id",
    )?;
    let rows = stmt.query_map(params![SHARE], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn digest(of: &impl serde::Serialize) -> Result<Vec<u8>> {
    Ok(Sha256::digest(serde_json::to_vec(of)?).to_vec())
}

impl Sender<'_> {
    fn add(&mut self, part: Part, weight: usize) -> Result<()> {
        self.parts.push(part);
        self.weight += weight + 1;
        if self.weight >= BATCH {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<Vec<(String, String)>> {
        if self.parts.is_empty() {
            return Ok(Vec::new());
        }
        self.weight = 0;
        let batch = Batch {
            number: self.number + 1,
            parts: std::mem::take(&mut self.parts),
        };
        let done = (self.deliver)(batch)?;
        self.number += 1;
        let tx = self.db.conn.transaction()?;
        for what in self.remember.drain(..) {
            match what {
                Remember::Folder(dir, Some(digest)) => tx
                    .prepare_cached(
                        "INSERT INTO sync_folders (dir_id, digest) VALUES (?1, ?2)
                         ON CONFLICT (dir_id) DO UPDATE SET digest = excluded.digest",
                    )?
                    .execute(params![dir, digest])?,
                Remember::Folder(dir, None) => tx
                    .prepare_cached("DELETE FROM sync_folders WHERE dir_id = ?1")?
                    .execute(params![dir])?,
                Remember::Volume(id, digest) => tx.execute(
                    "INSERT INTO sync_volumes (volume_id, digest) VALUES (?1, ?2)
                     ON CONFLICT (volume_id) DO UPDATE SET digest = excluded.digest",
                    params![id, digest],
                )?,
                Remember::Listing(hash, version) => tx
                    .prepare_cached(
                        "INSERT INTO sync_listings (content_hash, handler_version) VALUES (?1, ?2)
                         ON CONFLICT (content_hash) DO UPDATE SET
                             handler_version = excluded.handler_version",
                    )?
                    .execute(params![hash, version])?,
            };
        }
        tx.execute(
            "UPDATE meta SET value = ?2 WHERE key = ?1",
            params![CONFIRMED, self.number.to_string()],
        )?;
        tx.commit()?;
        self.sent.refused.extend(done.refused.iter().cloned());
        Ok(done.refused)
    }

    fn owners(&mut self) -> Result<()> {
        let owners: Vec<(String, String)> = {
            let conn = &self.db.conn;
            let mut stmt = conn.prepare("SELECT owner_id, name FROM owners ORDER BY owner_id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        // Under a name no volume has.
        self.once("owners", &owners.clone(), Part::Owners(owners))
    }

    /// Send a part unless it is as it was.
    fn once(&mut self, name: &str, state: &impl serde::Serialize, part: Part) -> Result<()> {
        let now = digest(state)?;
        if self.volume_digest(name)?.as_ref() != Some(&now) {
            self.remember.push(Remember::Volume(name.into(), now));
            self.add(part, 0)?;
        }
        Ok(())
    }

    fn volume_digest(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let mut stmt = self
            .db
            .conn
            .prepare_cached("SELECT digest FROM sync_volumes WHERE volume_id = ?1")?;
        Ok(stmt.query_row(params![name], |r| r.get(0)).optional()?)
    }

    fn volume(&mut self, id: &str, stopped: &dyn Fn() -> bool) -> Result<()> {
        let Some(state) = volume_state(&self.db.conn, id)? else {
            return Ok(());
        };
        let now = digest(&state)?;
        let mut begun = false;
        if self.volume_digest(id)?.as_ref() != Some(&now) {
            if !self.begin(&state)? {
                return Ok(());
            }
            begun = true;
        }
        let tagged = crate::store::any_tagged(&self.db.conn)?;
        for (dir, path, provider, before) in folders(&self.db.conn, id)? {
            if stopped() {
                bail!("stopped; what was sent stays with the hub");
            }
            let folder = FolderState {
                volume_id: id.to_string(),
                path,
                sync_provider: provider,
                entries: entries(&self.db.conn, dir, tagged, true)?
                    .into_iter()
                    .map(|(_, e)| e)
                    .collect(),
            };
            let gone = folder.entries.is_empty();
            // What never had anything in it need not be told about.
            let digest = (!gone).then(|| digest(&folder)).transpose()?;
            if digest == before {
                continue;
            }
            if !begun {
                if !self.begin(&state)? {
                    return Ok(());
                }
                begun = true;
            }
            self.sent.folders += 1;
            self.sent.entries += folder.entries.len() as u64;
            self.remember.push(Remember::Folder(dir, digest));
            let weight = folder.entries.len();
            self.add(Part::Folder(folder), weight)?;
        }
        if begun {
            let flags = flags(&self.db.conn, id)?;
            self.add(Part::Flags(id.into(), flags), 0)?;
            // Last, so that a volume that was cut off is begun again.
            self.remember.push(Remember::Volume(id.into(), now));
            self.add(Part::VolumeDone(id.into()), 0)?;
        }
        Ok(())
    }

    /// Whether the hub takes the volume.
    fn begin(&mut self, state: &VolumeState) -> Result<bool> {
        self.parts.push(Part::Volume(Box::new(state.clone())));
        let refused = self.flush()?;
        Ok(!refused.iter().any(|(id, _)| *id == state.volume_id))
    }

    fn listings(&mut self, stopped: &dyn Fn() -> bool) -> Result<()> {
        let new: Vec<(Vec<u8>, i64)> = {
            let mut stmt = self.db.conn.prepare(
                "SELECT c.content_hash, c.handler_version FROM containers c
                 LEFT JOIN sync_listings s ON s.content_hash = c.content_hash
                 WHERE c.handler_id <> 'none'
                   AND (s.handler_version IS NULL OR s.handler_version <> c.handler_version)
                 ORDER BY c.content_hash",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (hash, version) in new {
            if stopped() {
                bail!("stopped; what was sent stays with the hub");
            }
            let listing = listing(&self.db.conn, &hash)?;
            self.sent.listings += 1;
            self.remember.push(Remember::Listing(hash, version));
            let weight = listing.members.len()
                + listing.look.as_ref().map_or(0, |l| 20 + l.print.len() / 20);
            self.add(Part::Listing(listing), weight)?;
        }
        Ok(())
    }
}

/// Every folder of a volume, with the digest the hub has of it.
#[allow(clippy::type_complexity)]
fn folders(
    conn: &Connection,
    volume: &str,
) -> Result<Vec<(i64, String, Option<String>, Option<Vec<u8>>)>> {
    let mut stmt = conn.prepare(
        "SELECT d.dir_id, d.path, d.sync_provider, s.digest FROM dirs d
         LEFT JOIN sync_folders s ON s.dir_id = d.dir_id
         WHERE d.volume_id = ?1 ORDER BY d.path",
    )?;
    let rows = stmt.query_map(params![volume], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What is directly in a folder, by name. With `judge`, a folder whose last scan did not finish
/// counts as incomplete; else what is stored is told as it is.
pub(super) fn entries(
    conn: &Connection,
    dir: i64,
    tagged: bool,
    judge: bool,
) -> Result<Vec<(i64, EntryState)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.entry_id, e.name, e.kind, e.size, e.allocated_size, e.mtime_ns, e.created_ns,
                e.file_id, e.nlink, e.owner, e.detected_type, e.content_hash, e.crc32,
                e.scan_level, e.incomplete, e.note, e.rollup_bytes, e.rollup_files,
                e.rollup_allocated, p.sample, COALESCE(s.completed, 0)
         FROM entries e LEFT JOIN samples p ON p.entry_id = e.entry_id
         LEFT JOIN scans s ON s.scan_id = e.last_scan
         WHERE e.dir_id = ?1 AND e.deleted_in_scan IS NULL AND e.parent_entry IS NULL
         ORDER BY e.name",
    )?;
    let rows = stmt.query_map(params![dir], |r| {
        let kind: String = r.get(2)?;
        let cut_short = judge && kind == "dir" && !r.get::<_, bool>(20)?;
        let rollup: Option<i64> = r.get(16)?;
        let entry = EntryState {
            name: r.get(1)?,
            size: r.get(3)?,
            allocated: r.get(4)?,
            mtime_ns: r.get(5)?,
            created_ns: r.get(6)?,
            file_id: r.get(7)?,
            nlink: r.get(8)?,
            owner: r.get(9)?,
            detected_type: r.get(10)?,
            content: r.get(11)?,
            crc32: r.get(12)?,
            level: r.get(13)?,
            incomplete: r.get::<_, bool>(14)? || cut_short,
            note: r.get(15)?,
            rollup: match rollup {
                Some(bytes) => {
                    let or_none = |v: Option<i64>| v.unwrap_or(0);
                    Some((bytes, or_none(r.get(17)?), or_none(r.get(18)?)))
                }
                None => None,
            },
            sample: r.get(19)?,
            tags: Vec::new(),
            kind,
        };
        Ok((r.get(0)?, entry))
    })?;
    let mut out: Vec<(i64, EntryState)> = rows.collect::<rusqlite::Result<_>>()?;
    if tagged {
        let mut stmt = conn.prepare_cached(
            "SELECT t.glob, t.tag, t.reason FROM entry_tags e JOIN tags t ON t.tag_id = e.tag_id
             WHERE e.entry_id = ?1 ORDER BY t.glob, t.tag, t.reason",
        )?;
        for (id, entry) in &mut out {
            let rows = stmt.query_map(params![*id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            entry.tags = rows.collect::<rusqlite::Result<_>>()?;
        }
    }
    Ok(out)
}

fn volume_state(conn: &Connection, id: &str) -> Result<Option<VolumeState>> {
    let scan: Option<i64> = conn
        .query_row(
            "SELECT MAX(scan_id) FROM scans WHERE volume_id = ?1 AND status <> 'running'",
            params![id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(scan) = scan else {
        return Ok(None);
    };
    let mut state = conn.query_row(
        "SELECT v.identified, v.label, v.filesystem, v.mount_point, v.capacity, v.free,
                v.detected_id, v.last_seen_at, s.root_path, s.started_at, s.ended_at, s.status,
                s.stats, s.error_count, r.version, r.body, v.permanent
         FROM volumes v JOIN scans s ON s.scan_id = ?2 JOIN rules r ON r.rules_id = s.rules_id
         WHERE v.volume_id = ?1",
        params![id, scan],
        |r| {
            Ok(VolumeState {
                volume_id: id.to_string(),
                identified: r.get(0)?,
                label: r.get(1)?,
                filesystem: r.get(2)?,
                mount_point: r.get(3)?,
                capacity: r.get(4)?,
                free: r.get(5)?,
                detected_id: r.get(6)?,
                last_seen_at: r.get(7)?,
                root_path: r.get(8)?,
                started_at: r.get(9)?,
                ended_at: r.get(10)?,
                status: r.get(11)?,
                stats: r.get(12)?,
                error_count: r.get(13)?,
                errors: Vec::new(),
                rules_version: r.get(14)?,
                rules: r.get(15)?,
                space: None,
                permanent: r.get(16)?,
                marks: Vec::new(),
            })
        },
    )?;
    let mut stmt = conn.prepare(
        "SELECT path, kind, message FROM scan_errors WHERE scan_id = ?1 ORDER BY path LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![scan, ERRORS], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    state.errors = rows.collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare(
        "SELECT path, is_reference FROM reference_marks WHERE volume_id = ?1 ORDER BY path",
    )?;
    let rows = stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    state.marks = rows.collect::<rusqlite::Result<_>>()?;
    // Of the volume's last scan as a whole, which may be an earlier one.
    let space: Option<(i64, SpaceState)> = conn
        .query_row(
            "SELECT scan_id, taken_at, whole_volume, capacity, free, scanned_bytes,
                    scanned_allocated
             FROM space WHERE volume_id = ?1 ORDER BY whole_volume DESC, scan_id DESC LIMIT 1",
            params![id],
            |r| {
                let space = SpaceState {
                    taken_at: r.get(1)?,
                    whole_volume: r.get(2)?,
                    capacity: r.get(3)?,
                    free: r.get(4)?,
                    scanned_bytes: r.get(5)?,
                    scanned_allocated: r.get(6)?,
                    items: Vec::new(),
                };
                Ok((r.get(0)?, space))
            },
        )
        .optional()?;
    if let Some((of, mut space)) = space {
        let mut stmt = conn.prepare(
            "SELECT kind, detail, bytes, in_scan, method FROM space_items WHERE scan_id = ?1
             ORDER BY kind, detail",
        )?;
        let rows = stmt.query_map(params![of], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        space.items = rows.collect::<rusqlite::Result<_>>()?;
        state.space = Some(space);
    }
    Ok(Some(state))
}

/// Why folders stand out, as the volume's last completed scan found.
fn flags(conn: &Connection, volume: &str) -> Result<Vec<(String, String, String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT d.path, e.name, f.reason, f.detail FROM expansion_flags f
         JOIN entries e ON e.entry_id = f.entry_id JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.volume_id = ?1 AND e.deleted_in_scan IS NULL AND f.scan_id = (
             SELECT MAX(scan_id) FROM scans WHERE volume_id = ?1 AND completed = 1)
         ORDER BY d.path, e.name, f.reason",
    )?;
    let rows = stmt.query_map(params![volume], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn listing(conn: &Connection, hash: &[u8]) -> Result<ListingState> {
    let mut out = conn.query_row(
        "SELECT handler_id, handler_version, expanded_bytes, complete, note FROM containers
         WHERE content_hash = ?1",
        params![hash],
        |r| {
            Ok(ListingState {
                content: Some(hash.to_vec()),
                handler: r.get(0)?,
                version: r.get(1)?,
                expanded: r.get(2)?,
                complete: r.get(3)?,
                note: r.get(4)?,
                members: Vec::new(),
                look: None,
            })
        },
    )?;
    let mut stmt = conn.prepare_cached(
        "SELECT path, kind, size, mtime_ns, created_ns, local_time, crc32, content_hash,
                detected_type, note
         FROM members WHERE container_hash = ?1 ORDER BY member_id",
    )?;
    let rows = stmt.query_map(params![hash], |r| {
        Ok(MemberState {
            path: r.get(0)?,
            kind: r.get(1)?,
            size: r.get(2)?,
            mtime_ns: r.get(3)?,
            created_ns: r.get(4)?,
            local_time: r.get(5)?,
            crc32: r.get(6)?,
            content: r.get(7)?,
            detected_type: r.get(8)?,
            note: r.get(9)?,
        })
    })?;
    out.members = rows.collect::<rusqlite::Result<_>>()?;
    out.look = crate::store::look_of(conn, hash)?;
    Ok(out)
}
