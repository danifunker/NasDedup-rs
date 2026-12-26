//! The combined index of the hub as a file that other computers can have a copy of. What travels and
//! how it is put together there is in `nasdedup_controller::share`.

use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::db::{Db, SCHEMA_VERSION};
use crate::hash::hex;

/// What the index is now, in a word that is another once anything changed.
pub fn stamp(db: &Db) -> Result<String> {
    let mut sha = Sha256::new();
    sha.update(SCHEMA_VERSION.to_le_bytes());
    for sql in [
        "SELECT machine_id, received FROM senders ORDER BY machine_id",
        "SELECT name, made_at FROM results ORDER BY name",
    ] {
        let mut stmt = db.conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            sha.update(r.get_ref(0)?.as_str()?);
            sha.update(r.get::<_, i64>(1)?.to_le_bytes());
        }
    }
    Ok(hex(&sha.finalize()[..16]))
}

/// Copy an index into a file of its own. Nobody writes to `db` meanwhile.
pub fn snapshot(db: &Db, to: &Path) -> Result<()> {
    // A file of the hub's own, in its data folder.
    #[allow(clippy::disallowed_methods)]
    let mut into = Connection::open(to)?;
    {
        let copy = rusqlite::backup::Backup::new(&db.conn, &mut into)?;
        copy.run_to_completion(4096, std::time::Duration::ZERO, None)?;
    }
    // Made anew each time and of use to the hub alone. Zeroes are the same in every copy.
    into.execute_batch(
        "PRAGMA secure_delete = ON; DELETE FROM findings;
         DELETE FROM meta WHERE key = 'whereabouts_paired';",
    )?;
    // All of it in the one file.
    into.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))?;
    Ok(())
}

/// Say in a copy whose it is, so that its own files are told as its own.
pub fn belongs_to(copy: &Db, machine_id: &str) -> Result<()> {
    copy.set_meta(super::VIEWER, machine_id)
}
