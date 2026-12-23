//! Where else a machine's files are, told by the hub: every copy on other machines of what that
//! machine has, and nothing it has no copy of.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::tree::join;

/// Copies told of one file; there may be thousands of a small one.
const TOLD: u32 = 10;

const LIVE: &str =
    "kind = 'file' AND deleted_in_scan IS NULL AND +parent_entry IS NULL AND +size > 0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherCopy {
    #[serde(with = "super::hash")]
    pub hash: Option<Vec<u8>>,
    #[serde(with = "super::hash")]
    pub sample: Option<Vec<u8>>,
    pub size: i64,
    pub mtime_ns: Option<i64>,
    pub computer: String,
    pub on_hub: bool,
    pub volume_id: String,
    pub mount_point: Option<String>,
    pub filesystem: Option<String>,
    pub path: String,
}

/// Files of one size on other machines: all, those nothing is known of, those only hashed and
/// those only sampled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherSize(pub i64, pub i64, pub i64, pub i64, pub i64);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Others {
    pub copies: Vec<OtherCopy>,
    pub sizes: Vec<OtherSize>,
}

impl Others {
    /// The same for the same contents.
    pub fn digest(&self) -> Result<String> {
        let mut sha = Sha256::new();
        for c in &self.copies {
            sha.update(serde_json::to_vec(c)?);
        }
        sha.update(serde_json::to_vec(&self.sizes)?);
        Ok(crate::hash::hex(&sha.finalize()))
    }
}

/// In the combined index: what to tell `machine`.
pub fn others(db: &Db, machine: &str) -> Result<Others> {
    db.large_cache()?;
    let own = db.meta(super::OWN)?.unwrap_or_default();
    db.conn.execute_batch(
        "DROP TABLE IF EXISTS temp.my_volumes; DROP TABLE IF EXISTS temp.my_hashes;
         DROP TABLE IF EXISTS temp.my_samples; DROP TABLE IF EXISTS temp.my_sizes;
         DROP TABLE IF EXISTS temp.told;
         CREATE TEMP TABLE my_volumes (volume_id TEXT PRIMARY KEY);
         CREATE TEMP TABLE my_hashes (hash BLOB PRIMARY KEY) WITHOUT ROWID;
         CREATE TEMP TABLE my_samples (sample BLOB PRIMARY KEY) WITHOUT ROWID;
         CREATE TEMP TABLE my_sizes (size INTEGER PRIMARY KEY);
         CREATE TEMP TABLE told (entry_id INTEGER PRIMARY KEY);",
    )?;
    db.conn.execute(
        "INSERT INTO my_volumes SELECT volume_id FROM volumes WHERE last_machine_id = ?1",
        params![machine],
    )?;
    const MINE: &str = "volume_id IN (SELECT volume_id FROM temp.my_volumes)";
    db.conn.execute_batch(&format!(
        "INSERT INTO my_hashes SELECT DISTINCT content_hash FROM entries
             WHERE {LIVE} AND {MINE} AND content_hash IS NOT NULL;
         INSERT INTO my_samples SELECT DISTINCT s.sample FROM samples s
             JOIN entries e ON e.entry_id = s.entry_id
             WHERE e.deleted_in_scan IS NULL AND e.{MINE};
         INSERT INTO my_sizes SELECT DISTINCT size FROM entries WHERE {LIVE} AND {MINE};
         INSERT INTO told SELECT entry_id FROM entries
             WHERE content_hash IN (SELECT hash FROM my_hashes) AND {LIVE} AND NOT {MINE};
         INSERT INTO told SELECT e.entry_id FROM samples s JOIN entries e ON e.entry_id = s.entry_id
             WHERE s.sample IN (SELECT sample FROM my_samples)
               AND e.deleted_in_scan IS NULL AND NOT e.{MINE}
             ON CONFLICT DO NOTHING;"
    ))?;
    let mut out = Others::default();
    let mut stmt = db.conn.prepare(
        "SELECT e.content_hash, s.sample, e.size, e.mtime_ns, m.hostname, m.machine_id,
                e.volume_id, v.mount_point, v.filesystem, d.path, e.name
         FROM temp.told t JOIN entries e ON e.entry_id = t.entry_id
         JOIN volumes v ON v.volume_id = e.volume_id
         JOIN machines m ON m.machine_id = v.last_machine_id
         JOIN dirs d ON d.dir_id = e.dir_id LEFT JOIN samples s ON s.entry_id = e.entry_id
         ORDER BY m.machine_id <> ?1, e.volume_id, d.path, e.name",
    )?;
    let mut rows = stmt.query(params![own])?;
    let mut told: HashMap<Vec<u8>, u32> = HashMap::new();
    while let Some(r) = rows.next()? {
        let (hash, sample): (Option<Vec<u8>>, Option<Vec<u8>>) = (r.get(0)?, r.get(1)?);
        let Some(key) = hash.as_ref().or(sample.as_ref()) else {
            continue;
        };
        let times = told.entry(key.clone()).or_default();
        *times += 1;
        if *times > TOLD {
            continue;
        }
        out.copies.push(OtherCopy {
            hash,
            sample,
            size: r.get(2)?,
            mtime_ns: r.get(3)?,
            computer: r.get(4)?,
            on_hub: r.get::<_, String>(5)? == own,
            volume_id: r.get(6)?,
            mount_point: r.get(7)?,
            filesystem: r.get(8)?,
            path: join(r.get_ref(9)?.as_str()?, r.get_ref(10)?.as_str()?),
        });
    }
    let mut stmt = db.conn.prepare(&format!(
        "SELECT e.size, COUNT(*), SUM(e.content_hash IS NULL AND s.sample IS NULL),
                SUM(e.content_hash IS NOT NULL AND s.sample IS NULL),
                SUM(e.content_hash IS NULL AND s.sample IS NOT NULL)
         FROM temp.my_sizes z CROSS JOIN entries e ON e.size = z.size
         LEFT JOIN samples s ON s.entry_id = e.entry_id
         WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL
           AND NOT e.{MINE} GROUP BY e.size"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(OtherSize(
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
        ))
    })?;
    out.sizes = rows.collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// On the agent: which of the hub's answers is kept.
const DIGEST: &str = "others_digest";

pub fn others_known(db: &Db) -> Result<String> {
    Ok(db.meta(DIGEST)?.unwrap_or_default())
}

/// Keep what the hub said, in place of what it said before.
pub fn keep_others(db: &mut Db, others: &Others) -> Result<()> {
    let digest = others.digest()?;
    let tx = db.conn.transaction()?;
    tx.execute_batch("DELETE FROM other_copies; DELETE FROM other_sizes;")?;
    for c in &others.copies {
        tx.prepare_cached(
            "INSERT INTO other_copies (hash, sample, size, mtime_ns, computer, on_hub, volume_id,
                 mount_point, filesystem, path) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            c.hash,
            c.sample,
            c.size,
            c.mtime_ns,
            c.computer,
            c.on_hub,
            c.volume_id,
            c.mount_point,
            c.filesystem,
            c.path
        ])?;
    }
    for OtherSize(size, files, unread, only_hashed, only_sampled) in &others.sizes {
        tx.prepare_cached(
            "INSERT INTO other_sizes (size, files, unread, only_hashed, only_sampled)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
        )?
        .execute(params![size, files, unread, only_hashed, only_sampled])?;
    }
    crate::whereabouts::outdated(&tx)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![DIGEST, digest],
    )?;
    Ok(tx.commit()?)
}

/// The hub is left: what it said counts no more.
pub(super) fn forget_others(db: &Db) -> Result<()> {
    db.conn
        .execute_batch("DELETE FROM other_copies; DELETE FROM other_sizes;")?;
    db.conn
        .execute("DELETE FROM meta WHERE key = ?1", params![DIGEST])?;
    crate::whereabouts::outdated(&db.conn)
}
