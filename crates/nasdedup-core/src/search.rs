//! Where are all my copies of something? Finds files by words of their name or folder, on every
//! computer of the index, and with each all its other copies, whatever those are called. On
//! request also what lies in archives and disk images.
//!
//! All words have to be there, in any order and case. A text that is a SHA-256 finds that content.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{params_from_iter, ToSql};
use serde::Serialize;

use crate::db::Db;
use crate::tree::join;

/// Files looked at before the list is cut off.
const MOST_HITS: usize = 2_000;
/// Copies listed of one.
const MOST_COPIES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Copy {
    pub volume_id: String,
    pub path: String,
    /// Unix seconds.
    pub changed_at: Option<i64>,
}

/// One content, or one file that was never read, and every place it is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub name: String,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub copies: Vec<Copy>,
    /// Copies in all, also those not listed.
    pub count: u64,
    /// Archives and disk images that hold it: where, and its path in there.
    pub inside: Vec<(Copy, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// There are more than are listed.
    pub more: bool,
}

/// What a word looks like to `LIKE`, which ignores case only for plain letters: any other letter
/// may be anything there, and [`holds`] looks again.
fn pattern(word: &str) -> String {
    let mut out = String::from("%");
    for c in word.chars() {
        match c {
            '%' | '_' | '\\' => out.extend(['\\', c]),
            c if c.is_ascii() => out.push(c),
            // Its other case may be longer.
            _ => out.push('%'),
        }
    }
    out.push('%');
    out
}

fn holds(text: &str, words: &[String]) -> bool {
    let text = text.to_lowercase();
    words.iter().all(|w| text.contains(w))
}

/// A condition that every pattern is in one of these columns.
fn all_in(columns: &[&str], n: usize) -> String {
    let one = |i: usize| {
        let each = columns
            .iter()
            .map(|c| format!("{c} LIKE ?{} ESCAPE '\\'", i + 1));
        format!("({})", each.collect::<Vec<_>>().join(" OR "))
    };
    (0..n).map(one).collect::<Vec<_>>().join(" AND ")
}

fn digest(text: &str) -> Option<Vec<u8>> {
    let plain = text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
    let byte = |i| u8::from_str_radix(&text[i..i + 2], 16).ok();
    plain.then(|| (0..64).step_by(2).filter_map(byte).collect())
}

const LIVE: &str = "e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL";

fn copy(r: &rusqlite::Row<'_>) -> rusqlite::Result<Copy> {
    Ok(Copy {
        volume_id: r.get(0)?,
        path: join(r.get_ref(1)?.as_str()?, r.get_ref(2)?.as_str()?),
        changed_at: r
            .get::<_, Option<i64>>(3)?
            .map(|ns| ns.div_euclid(1_000_000_000)),
    })
}

/// Everything a text finds, at most `limit`. `inside` looks into archives and disk images too.
pub fn search(db: &Db, text: &str, inside: bool, limit: usize) -> Result<Found> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() || words.len() > 20 {
        return Ok(Found::default());
    }
    let mut out = Found::default();
    let mut known: HashMap<Vec<u8>, usize> = HashMap::new();
    let wanted = words.first().filter(|_| words.len() == 1);
    if let Some(hash) = wanted.and_then(|w| digest(w)) {
        out.hits.push(Hit {
            name: String::new(),
            bytes: 0,
            sha256: Some(crate::hash::hex(&hash)),
            copies: Vec::new(),
            count: 0,
            inside: Vec::new(),
        });
        known.insert(hash, 0);
    } else {
        let patterns: Vec<String> = words.iter().map(|w| pattern(w)).collect();
        let sql = format!(
            "SELECT e.volume_id, d.path, e.name, e.mtime_ns, e.size, e.content_hash
             FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
             WHERE {LIVE} AND {}
             ORDER BY e.size DESC, e.volume_id, d.path, e.name",
            all_in(&["e.name", "d.path"], patterns.len())
        );
        let mut stmt = db.conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(&patterns))?;
        let mut seen = 0;
        while let Some(r) = rows.next()? {
            let copy = copy(r)?;
            if !holds(&copy.path, &words) {
                continue;
            }
            seen += 1;
            if out.hits.len() == limit || seen > MOST_HITS {
                out.more = true;
                break;
            }
            let hash: Option<Vec<u8>> = r.get(5)?;
            if hash.as_ref().is_some_and(|h| known.contains_key(h)) {
                continue;
            }
            let name = copy.path.rsplit('/').next().unwrap_or_default().to_string();
            out.hits.push(Hit {
                name,
                bytes: r.get::<_, i64>(4)?.max(0) as u64,
                sha256: hash.as_deref().map(crate::hash::hex),
                copies: match hash {
                    Some(_) => Vec::new(),
                    None => vec![copy],
                },
                count: 1,
                inside: Vec::new(),
            });
            if let Some(hash) = hash {
                known.insert(hash, out.hits.len() - 1);
            }
        }
        if inside {
            members(db, &words, &patterns, limit, &mut out, &mut known)?;
        }
    }
    everywhere(db, &mut out, &known)?;
    out.hits
        .retain(|h| !h.copies.is_empty() || !h.inside.is_empty());
    // What is called so comes before what only lies in a folder of that name.
    out.hits.sort_by_key(|h| !holds(&h.name, &words));
    Ok(out)
}

/// Members of archives with these words in their path.
fn members(
    db: &Db,
    words: &[String],
    patterns: &[String],
    limit: usize,
    out: &mut Found,
    known: &mut HashMap<Vec<u8>, usize>,
) -> Result<()> {
    let sql = format!(
        "SELECT m.path, m.size, m.content_hash, m.container_hash FROM members m
         WHERE m.kind = 'file' AND {} ORDER BY m.size DESC, m.path LIMIT {MOST_HITS}",
        all_in(&["m.path"], patterns.len())
    );
    let mut stmt = db.conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(patterns))?;
    while let Some(r) = rows.next()? {
        let path: String = r.get(0)?;
        if !holds(&path, words) {
            continue;
        }
        let hash: Option<Vec<u8>> = r.get(2)?;
        if hash.as_ref().is_some_and(|h| known.contains_key(h)) {
            continue;
        }
        if out.hits.len() >= 2 * limit {
            out.more = true;
            break;
        }
        let container: Vec<u8> = r.get(3)?;
        let mut hit = Hit {
            name: path.rsplit('/').next().unwrap_or_default().to_string(),
            bytes: r.get::<_, i64>(1)?.max(0) as u64,
            sha256: hash.as_deref().map(crate::hash::hex),
            copies: Vec::new(),
            count: 0,
            inside: Vec::new(),
        };
        match hash {
            Some(hash) => drop(known.insert(hash, out.hits.len())),
            // Nobody else can be found to be the same.
            None => {
                let all = files_of(db, &container)?;
                hit.inside
                    .extend(all.into_iter().map(|c| (c, path.clone())));
            }
        }
        out.hits.push(hit);
    }
    Ok(())
}

fn files_of(db: &Db, hash: &[u8]) -> Result<Vec<Copy>> {
    let mut stmt = db.conn.prepare_cached(&format!(
        "SELECT e.volume_id, d.path, e.name, e.mtime_ns
         FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
         WHERE e.content_hash = ?1 AND {LIVE}
         ORDER BY e.volume_id, d.path, e.name LIMIT {MOST_COPIES}"
    ))?;
    let rows = stmt.query_map([hash], copy)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every place of what was found by its contents.
fn everywhere(db: &Db, out: &mut Found, known: &HashMap<Vec<u8>, usize>) -> Result<()> {
    let mut count = db.conn.prepare(&format!(
        "SELECT COUNT(*), MAX(e.size), MAX(e.name) FROM entries e WHERE e.content_hash = ?1 AND {LIVE}"
    ))?;
    let mut holders = db.conn.prepare(&format!(
        "SELECT e.volume_id, d.path, e.name, e.mtime_ns, m.path, m.size
         FROM members m JOIN entries e ON e.content_hash = m.container_hash
         JOIN dirs d ON d.dir_id = e.dir_id
         WHERE m.content_hash = ?1 AND m.kind = 'file' AND {LIVE}
         ORDER BY e.volume_id, d.path, e.name LIMIT {MOST_COPIES}"
    ))?;
    for (hash, i) in known {
        let hit = &mut out.hits[*i];
        let (n, bytes, name): (i64, Option<i64>, Option<String>) = count
            .query_row([hash as &dyn ToSql], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        hit.count = n as u64;
        hit.copies = files_of(db, hash)?;
        let rows = holders.query_map([hash as &dyn ToSql], |r| {
            Ok((copy(r)?, r.get(4)?, r.get::<_, i64>(5)?))
        })?;
        for row in rows {
            let (at, path, size) = row?;
            hit.bytes = hit.bytes.max(size.max(0) as u64);
            hit.inside.push((at, path));
        }
        hit.bytes = hit.bytes.max(bytes.unwrap_or(0).max(0) as u64);
        if hit.name.is_empty() {
            let of_member = || hit.inside.first().map(|(_, p)| p.clone());
            let name = name.or_else(of_member).unwrap_or_default();
            hit.name = name.rsplit('/').next().unwrap_or_default().to_string();
        }
    }
    Ok(())
}
