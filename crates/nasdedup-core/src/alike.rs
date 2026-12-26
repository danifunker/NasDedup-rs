//! What is worked out after a scan about songs ([`crate::songs`]), documents
//! ([`crate::documents`]), videos ([`crate::videos`]), pictures ([`crate::photos`]) and what may be tidied up ([`crate::junk`]), and kept in `results`
//! until the index changes. They share how they are kept and how files are read.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::db::Db;
use crate::handler::print_from;
use crate::tree::join;
use crate::{documents, junk, only, photos, songs, steps, videos};

/// In `meta` while the results are older than the index.
const OUTDATED: &str = "alike_outdated";

/// A file on some volume.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Place {
    pub volume_id: String,
    pub path: String,
    pub bytes: u64,
    /// Unix seconds.
    pub changed_at: Option<i64>,
    /// One film of several on a disc image, counted from one; zero for the whole file.
    #[serde(default)]
    pub title: u32,
}

impl Place {
    /// Its path, and which film on the disc it is.
    pub fn shown(&self) -> String {
        match self.title {
            0 => self.path.clone(),
            n => format!("{} (title {n})", self.path),
        }
    }
}

/// Other files came in than a scan of this machine finds.
pub(crate) fn outdated(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT (key) DO NOTHING",
        params![OUTDATED],
    )?;
    Ok(())
}

pub(crate) fn stored<T: DeserializeOwned>(db: &Db, name: &str) -> Result<Option<T>> {
    let sql = "SELECT body FROM results WHERE name = ?1";
    let body: Option<String> = db.conn.query_row(sql, [name], |r| r.get(0)).optional()?;
    // One that another version wrote and this one cannot read is worked out again.
    Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
}

pub(crate) fn keep(db: &Db, name: &str, of: &impl Serialize) -> Result<()> {
    db.conn.execute(
        "INSERT INTO results (name, body, made_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET body = excluded.body, made_at = excluded.made_at",
        params![name, serde_json::to_string(of)?, crate::scan::now_secs()],
    )?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Done {
    Kept,
    Stopped,
    LeftOut,
}

/// Work them all out anew, for whoever has the right to fill the database, when a scan has ended.
/// `changed` is whether it found anything new. Stopped, it keeps what was there.
pub fn refresh(db: &Db, changed: bool, stopped: &dyn Fn() -> bool) -> Result<()> {
    let known = stored::<only::OnlyReport>(db, only::NAME)?.is_some()
        && stored::<songs::SongReport>(db, songs::NAME)?.is_some()
        && stored::<documents::DocumentReport>(db, documents::NAME)?.is_some()
        && stored::<videos::VideoReport>(db, videos::NAME)?.is_some()
        && stored::<photos::PhotoReport>(db, photos::NAME)?.is_some()
        && stored::<junk::JunkReport>(db, junk::NAME)?.is_some();
    if !changed && known && db.meta(OUTDATED)?.is_none() {
        return Ok(());
    }
    // Before the work, so that what comes in meanwhile is not forgotten.
    db.conn
        .execute("DELETE FROM meta WHERE key = ?1", [OUTDATED])?;
    /// What a step came to: `None` when it was stopped or is left out, and `left_out` says which.
    fn step<T: Serialize>(
        db: &Db,
        name: &'static str,
        said: &str,
        work: impl FnOnce() -> Result<Option<T>>,
    ) -> Result<Done> {
        steps::attempt(db, said, Done::LeftOut, || {
            Ok(match work()? {
                Some(found) => {
                    keep(db, name, &found)?;
                    Done::Kept
                }
                None => Done::Stopped,
            })
        })
    }
    let done = (|| {
        let mut all = true;
        let mut go_on = |done: Done| {
            all &= done == Done::Kept;
            done != Done::Stopped
        };
        if !(go_on(step(db, songs::NAME, "songs", || {
            songs::work_out(db, stopped)
        })?) && go_on(step(db, documents::NAME, "documents", || {
            documents::work_out(db, stopped)
        })?) && go_on(step(db, videos::NAME, "videos", || {
            videos::work_out(db, stopped)
        })?) && go_on(step(db, photos::NAME, "pictures", || {
            photos::work_out(db, stopped)
        })?) && go_on(step(db, junk::NAME, "potential cleanup", || {
            junk::work_out(db).map(Some)
        })?)) {
            return Ok(false);
        }
        // Last: that it is there says that all are. It leaves out what is junk.
        go_on(step(db, only::NAME, "what is on one disk only", || {
            only::work_out(db).map(Some)
        })?);
        anyhow::Ok(all)
    })();
    if !matches!(done, Ok(true)) {
        outdated(&db.conn)?;
    }
    done.map(drop)
}

/// The contents of one or more files that are songs or documents.
pub(crate) struct Known<F> {
    pub hash: Vec<u8>,
    pub facts: F,
    pub print: Vec<u32>,
    pub files: Vec<Place>,
}

/// Every song or document of the index, by its contents. `prints` says whether to
/// read the fingerprints too, since those of a large collection of music take much memory.
pub(crate) fn known<F: DeserializeOwned>(
    conn: &Connection,
    kind: &str,
    prints: bool,
) -> Result<Vec<Known<F>>> {
    let mut stmt = conn.prepare(
        "SELECT l.content_hash, l.facts, CASE WHEN ?2 THEN l.print ELSE x'' END, e.volume_id, d.path, e.name, e.size, e.mtime_ns
         FROM looks l JOIN entries e ON e.content_hash = l.content_hash
         JOIN dirs d ON d.dir_id = e.dir_id
         WHERE l.kind = ?1 AND e.kind = 'file' AND e.deleted_in_scan IS NULL
           AND +e.parent_entry IS NULL
           AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
         ORDER BY e.volume_id, d.path, e.name",
    )?;
    let mut rows = stmt.query(params![kind, prints])?;
    let mut out: Vec<Known<F>> = Vec::new();
    let mut places: HashMap<Vec<u8>, usize> = HashMap::new();
    while let Some(r) = rows.next()? {
        let file = Place {
            volume_id: r.get(3)?,
            path: join(r.get_ref(4)?.as_str()?, r.get_ref(5)?.as_str()?),
            bytes: r.get::<_, i64>(6)?.max(0) as u64,
            changed_at: r
                .get::<_, Option<i64>>(7)?
                .map(|ns| ns.div_euclid(1_000_000_000)),
            title: 0,
        };
        let hash: Vec<u8> = r.get(0)?;
        if let Some(i) = places.get(&hash) {
            out[*i].files.push(file);
            continue;
        }
        // Stored by another version with other facts; its handler will read it again.
        let Ok(facts) = serde_json::from_str(r.get_ref(1)?.as_str()?) else {
            continue;
        };
        places.insert(hash.clone(), out.len());
        out.push(Known {
            hash,
            facts,
            print: print_from(r.get_ref(2)?.as_blob()?),
            files: vec![file],
        });
    }
    Ok(out)
}

/// Which belong together, joined two at a time.
pub(crate) struct Groups(Vec<usize>);

impl Groups {
    pub fn new(n: usize) -> Self {
        Groups((0..n).collect())
    }

    pub fn of(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }

    pub fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.of(a), self.of(b));
        self.0[a.max(b)] = a.min(b);
    }

    /// Those with more than one, each in order.
    pub fn all(mut self) -> Vec<Vec<usize>> {
        let mut out: Vec<Vec<usize>> = vec![Vec::new(); self.0.len()];
        for i in 0..self.0.len() {
            let group = self.of(i);
            out[group].push(i);
        }
        out
    }
}
