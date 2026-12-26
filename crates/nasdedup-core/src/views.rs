//! How the user looks at what is there more than once: which folder's copies stay, and lists of what
//! not to show. Neither touches a file, and a scan knows nothing of them.
//!
//! What stays is chosen for one view, such as what is twice on one computer, since a folder one wants
//! to keep there may be the one that goes elsewhere.

use anyhow::Result;
use rusqlite::params;

use crate::cleanup::Place;
use crate::db::Db;
use crate::error;

/// A named list of patterns, one on each line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaveOut {
    pub list_id: i64,
    pub name: String,
    pub patterns: String,
}

/// Whether a path is a folder or in it.
pub fn is_in(path: &str, folder: &str) -> bool {
    let rest = path.strip_prefix(folder);
    rest.is_some_and(|r| r.is_empty() || folder.is_empty() || r.starts_with('/'))
}

/// The folders whose copies stay in a view, the one that counts most first.
pub fn keeps(db: &Db, view: &str) -> Result<Vec<Place>> {
    let sql = "SELECT volume_id, path FROM view_keeps WHERE view = ?1 ORDER BY rank DESC";
    let mut stmt = db.conn.prepare(sql)?;
    let rows = stmt.query_map([view], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// From now on the copies in `folder` stay, rather than those in `over`. Counts before any choice
/// made earlier, and undoes those that said the opposite.
pub fn keep(db: &mut Db, view: &str, folder: &Place, over: Option<&Place>) -> Result<()> {
    let old = keeps(db, view)?;
    let tx = db.conn.transaction()?;
    for (volume, path) in &old {
        let has = |p: &Place| p.0 == *volume && is_in(&p.1, path);
        if over.is_some_and(has) && !has(folder) {
            tx.execute(
                "DELETE FROM view_keeps WHERE view = ?1 AND volume_id = ?2 AND path = ?3",
                params![view, volume, path],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO view_keeps (view, volume_id, path, rank)
         SELECT ?1, ?2, ?3, COALESCE(MAX(rank), 0) + 1 FROM view_keeps WHERE view = ?1
         ON CONFLICT (view, volume_id, path) DO UPDATE SET rank = excluded.rank",
        params![view, folder.0, folder.1],
    )?;
    Ok(tx.commit()?)
}

pub fn forget(db: &Db, view: &str, folder: &Place) -> Result<()> {
    db.conn.execute(
        "DELETE FROM view_keeps WHERE view = ?1 AND volume_id = ?2 AND path = ?3",
        params![view, folder.0, folder.1],
    )?;
    Ok(())
}

pub fn leave_outs(db: &Db) -> Result<Vec<LeaveOut>> {
    let sql = "SELECT list_id, name, patterns FROM leave_outs ORDER BY name, list_id";
    let mut stmt = db.conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok(LeaveOut {
            list_id: r.get(0)?,
            name: r.get(1)?,
            patterns: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Store a list; one without a number yet is new. Gives its number.
pub fn save(db: &Db, list: &LeaveOut) -> Result<i64> {
    if list.list_id == 0 {
        db.conn.execute(
            "INSERT INTO leave_outs (name, patterns) VALUES (?1, ?2)",
            params![list.name, list.patterns],
        )?;
        return Ok(db.conn.last_insert_rowid());
    }
    let sql = "UPDATE leave_outs SET name = ?2, patterns = ?3 WHERE list_id = ?1";
    let args = params![list.list_id, list.name, list.patterns];
    match db.conn.execute(sql, args)? {
        0 => Err(error::not_found("this list is gone")),
        _ => Ok(list.list_id),
    }
}

pub fn remove(db: &Db, list: i64) -> Result<()> {
    let sql = "DELETE FROM leave_outs WHERE list_id = ?1";
    db.conn.execute(sql, [list])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> Place {
        ("v".into(), path.into())
    }

    // Which copy stays is chosen for one view; the last choice counts, and undoes the opposite one.
    #[test]
    fn the_last_choice_of_what_stays_counts() {
        let mut db = Db::open_in_memory().unwrap();
        keep(&mut db, "twice", &at("Backup"), Some(&at("Photos"))).unwrap();
        keep(&mut db, "twice", &at("Music"), Some(&at("Old"))).unwrap();
        assert_eq!(keeps(&db, "twice").unwrap(), [at("Music"), at("Backup")]);
        assert!(keeps(&db, "other").unwrap().is_empty());
        keep(&mut db, "twice", &at("Photos"), Some(&at("Backup/2019"))).unwrap();
        assert_eq!(keeps(&db, "twice").unwrap(), [at("Photos"), at("Music")]);
        forget(&db, "twice", &at("Music")).unwrap();
        assert_eq!(keeps(&db, "twice").unwrap(), [at("Photos")]);
    }

    #[test]
    fn lists_of_what_is_left_out_are_stored() {
        let db = Db::open_in_memory().unwrap();
        let mut one = LeaveOut {
            name: "Small stuff".into(),
            patterns: "*.nfo".into(),
            ..LeaveOut::default()
        };
        one.list_id = save(&db, &one).unwrap();
        one.patterns.push_str("\n@eaDir");
        assert_eq!(save(&db, &one).unwrap(), one.list_id);
        assert_eq!(leave_outs(&db).unwrap(), [one.clone()]);
        remove(&db, one.list_id).unwrap();
        assert!(save(&db, &one).is_err());
    }
}
