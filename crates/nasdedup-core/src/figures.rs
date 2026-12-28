//! What the pages say of duplicates, unpacked archives and the reference set, kept so that opening a
//! page reads one row and not the whole index. Worked out with the other lists when a scan or a
//! comparison has ended.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::duplicates::{self, DuplicateQuery, DuplicateReport, ExtractedRow};
use crate::reference::{self, ReferenceQuery, ReferenceReport};

/// Items kept of each list.
const SHOWN: usize = 1000;
const NAME: &str = "figures";
const OUTDATED: &str = "figures_outdated";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Figures {
    pub duplicates: DuplicateReport,
    pub reference: ReferenceReport,
    pub extracted: Vec<ExtractedRow>,
}

/// As they were kept, if they were. Else, or when something changed since, worked out for this once,
/// unless the reader only looks on.
pub fn figures(db: &Db) -> Result<Option<Figures>> {
    let kept = stored(db)?;
    if db.kept_only || kept.is_some() && db.meta(OUTDATED)?.is_none() {
        return Ok(kept);
    }
    work_out(db).map(Some)
}

fn stored(db: &Db) -> Result<Option<Figures>> {
    let sql = "SELECT body FROM results WHERE name = ?1";
    let body: Option<String> = db
        .conn
        .query_row(sql, params![NAME], |r| r.get(0))
        .optional()?;
    // One that another version wrote and this one cannot read is worked out again.
    Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
}

fn work_out(db: &Db) -> Result<Figures> {
    let duplicates = DuplicateQuery {
        limit: SHOWN,
        reference_only: false,
    };
    let reference = ReferenceQuery {
        limit: SHOWN,
        missing: false,
    };
    Ok(Figures {
        duplicates: duplicates::duplicates(db, &duplicates)?,
        reference: reference::reference(db, &reference)?,
        extracted: duplicates::extracted(db)?,
    })
}

pub(crate) fn outdated(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT (key) DO NOTHING",
        params![OUTDATED],
    )?;
    Ok(())
}

/// Whether there are any to show.
pub fn is_known(db: &Db) -> Result<bool> {
    Ok(stored(db)?.is_some())
}

/// Work them out anew and keep them, if anything `changed` or came in.
pub fn refresh(db: &Db, changed: bool, stopped: &dyn Fn() -> bool) -> Result<()> {
    if stopped() || !changed && db.meta(OUTDATED)?.is_none() && stored(db)?.is_some() {
        return Ok(());
    }
    // Before the work, so that what comes in meanwhile is not forgotten.
    db.conn
        .execute("DELETE FROM meta WHERE key = ?1", params![OUTDATED])?;
    let done = crate::steps::attempt(db, "duplicates", None, || work_out(db).map(Some));
    let Ok(Some(made)) = done else {
        outdated(&db.conn)?;
        return done.map(drop);
    };
    db.conn.execute(
        "INSERT INTO results (name, made_at, body) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET made_at = excluded.made_at, body = excluded.body",
        params![NAME, crate::scan::now_secs(), serde_json::to_string(&made)?],
    )?;
    Ok(())
}
