//! Siblings: things that hold mostly the same files without being the same. They are
//! shown with what differs and never counted as copies.
//!
//! - **Two archives or disk images** are siblings when more than half of the files of
//!   the larger one are in the other. Comparing every pair would take for ever, so
//!   each gets a sketch, the [`SKETCH`] smallest hashes of its files: those that share
//!   most of their files share much of their sketches, and only they are compared.
//! - **An archive and a folder** are siblings when more than half of the archive's files
//!   lie in the folder at the paths they have in the archive. What else is in the
//!   folder does not count against it: a build adds thousands of files to an unpacked
//!   source tree. The top folder most archives have may have been renamed.
//!
//! - **Two folders** are siblings when more than half of the smaller one's files are in the
//!   other at the same paths (`folders.rs`).
//!
//! Files are the same when size and CRC32 are, which every archive stores. **Dates**
//! never make a match, they are told beside it: how many of the files that are the
//! same have kept the archive's date, how many that differ are newer, and when most of
//! them were created, which is when the archive was unpacked. Many archives have dates
//! without a time zone, and many programs ignore the one there is, so what most of the equal
//! files are apart is taken for the zone if it can be one.
//!
//! For now these are ZIP, 7z and RAR, discs (ISO, raw or in a CHD) and disk images (raw or in a
//! CHD); a CHD is an archive with the image in it, so its image is what is compared.
//!
//! Working this out takes a while in a large index, so [`refresh`] does it after a scan and keeps
//! the result, which is what [`siblings`] shows.
//!
//! Only listings that are complete count. Office documents and e-books are ZIP files too,
//! but share their parts with every other one, so they are left out.

mod folders;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::tree::join;

/// Hashes in a sketch.
const SKETCH: usize = 64;

/// Fewer files than this in common say nothing.
const LEAST: u64 = 3;

/// With more archives than this around one file, each is only compared with the next.
const CROWD: usize = 32;

/// Files of an archive that are looked for on disk to find out where it was unpacked.
const LOOKED_FOR: usize = 40;

/// When none of so many is on disk, less than half of the archive can be.
const ENOUGH: usize = 15;

/// Places looked at for each of them, and folders compared with one archive.
const PLACES: i64 = 20;
const FOLDERS: usize = 3;

/// Files asked for one by one in a folder before all of it is listed instead.
const ONE_BY_ONE: usize = 64;

/// Archives inside archives, on the way out to a file on disk.
const DEPTH: usize = 8;

/// Paths named of each kind of difference; all are counted.
const NAMED: usize = 10;

const HOUR: i64 = 3600;

/// One of two siblings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    pub volume_id: String,
    /// The file or folder on disk.
    pub path: String,
    /// Where it is inside that file, when it is not the file itself.
    pub inside: Option<String>,
    pub folder: bool,
    /// Files that hold something.
    pub files: u64,
}

/// Two that hold mostly the same.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiblingRow {
    /// An archive or disk image, or the smaller of two folders.
    pub one: Side,
    pub other: Side,
    /// Files with the same contents.
    pub same: u64,
    /// Of `one`'s files; of the larger one's when neither is a folder.
    pub percent: u8,
    /// The same path with other contents.
    pub changed: u64,
    /// Not in `other`.
    pub missing: u64,
    /// Only in `other`.
    pub added: u64,
    /// The first of them.
    pub changed_paths: Vec<String>,
    pub missing_paths: Vec<String>,
    /// Empty for an archive and a folder.
    pub added_paths: Vec<String>,
    /// Of the changed ones, those with a later date in `other`.
    pub newer: u64,
    /// Of the same ones with a date on both sides, how many there are, and have the same date.
    pub dated: u64,
    pub same_date: u64,
    /// When most of the folder's files were created, in Unix seconds.
    pub unpacked_at: Option<i64>,
    pub method: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SiblingReport {
    pub rows: Vec<SiblingRow>,
    /// Of all, also those `rows` has no room for.
    pub total: u64,
    /// When this was worked out, in Unix seconds.
    pub made_at: Option<i64>,
}

type Hash = Vec<u8>;
type Contents = (u64, u32);

struct Member {
    path: String,
    contents: Contents,
    /// Unix seconds, or by a clock of unknown zone.
    time: Option<i64>,
    local: bool,
}

/// A file in a folder; its times are Unix seconds.
#[derive(Clone, Copy)]
struct OnDisk {
    size: u64,
    crc: Option<u32>,
    time: Option<i64>,
    made: Option<i64>,
}

/// Every archive that takes part, with its sketch.
struct Sketched {
    hash: Hash,
    files: u64,
    sketch: Vec<u64>,
}

/// Rows kept of the result.
const KEPT: usize = 1000;

/// The name of the result in the index.
const NAME: &str = "siblings";

/// In `meta` while the result is older than the index.
const OUTDATED: &str = "siblings_outdated";

/// What the last scan's [`refresh`] found; worked out now if there was none yet.
pub fn siblings(db: &Db, limit: usize) -> Result<SiblingReport> {
    let mut report = match stored(db)? {
        Some(report) => report,
        None if db.kept_only => SiblingReport::default(),
        None => work_out(db, &|| false)?,
    };
    report.rows.truncate(limit);
    Ok(report)
}

fn stored(db: &Db) -> Result<Option<SiblingReport>> {
    let body: Option<String> = db
        .conn
        .query_row(
            "SELECT body FROM results WHERE name = ?1",
            params![NAME],
            |r| r.get(0),
        )
        .optional()?;
    // One that an older version wrote and this one cannot read is worked out again.
    Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
}

/// Another machine's files came in, so the next [`refresh`] has something to do whatever a scan says.
pub(crate) fn outdated(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT (key) DO NOTHING",
        params![OUTDATED],
    )?;
    Ok(())
}

/// Work the siblings out anew and keep them. For whoever has the right to fill the database, when
/// a scan has ended. `changed` is whether it found anything new. Stopped, it keeps the old ones.
pub fn refresh(db: &Db, changed: bool, stopped: &dyn Fn() -> bool) -> Result<()> {
    let outdated = db.meta(OUTDATED)?.is_some();
    if !changed && !outdated && stored(db)?.is_some() {
        return Ok(());
    }
    // Before the work, so that what comes in meanwhile is not forgotten.
    let done = "DELETE FROM meta WHERE key = ?1";
    db.conn.execute(done, params![OUTDATED])?;
    let Some(report) =
        crate::steps::attempt(db, "siblings", None, || work_out(db, stopped).map(Some))?
    else {
        return outdated_again(db);
    };
    if stopped() {
        return outdated_again(db);
    }
    db.conn.execute(
        "INSERT INTO results (name, made_at, body) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET made_at = excluded.made_at, body = excluded.body",
        params![NAME, report.made_at, serde_json::to_string(&report)?],
    )?;
    Ok(())
}

fn outdated_again(db: &Db) -> Result<()> {
    outdated(&db.conn)
}

fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<SiblingReport> {
    db.large_cache()?;
    let all = sketches(db, stopped)?;
    let mut finder = Finder {
        db,
        on_disk: on_disk_at_all(db)?,
        places: HashMap::new(),
        nowhere: HashMap::new(),
        folder_files: HashMap::new(),
    };
    let mut rows = Vec::new();
    for (one, other) in pairs(&all) {
        if stopped() {
            break;
        }
        rows.extend(finder.archives(&all[one], &all[other])?);
    }
    for archive in &all {
        if stopped() {
            break;
        }
        rows.extend(finder.folders(archive)?);
    }
    rows.extend(folders::pairs(db, stopped)?);
    // Those with the most in common first; of equal ones, those that differ least.
    rows.sort_by_cached_key(|r: &SiblingRow| {
        let differ = r.changed + r.missing;
        let names = (r.one.path.clone(), r.other.path.clone());
        (Reverse(r.percent), differ, Reverse(r.same), names)
    });
    let total = rows.len() as u64;
    rows.truncate(KEPT);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    Ok(SiblingReport {
        rows,
        total,
        made_at: now.ok().map(|d| d.as_secs() as i64),
    })
}

/// Spreads the bits, so that the smallest hashes are a fair choice of files.
fn mix((size, crc): Contents) -> u64 {
    let mut x = size.rotate_left(32) ^ crc as u64;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The contents of all files on disk that were read, in order.
fn on_disk_at_all(db: &Db) -> Result<Vec<u64>> {
    let mut stmt = db
        .conn
        .prepare("SELECT DISTINCT size, crc32 FROM entries WHERE size > 0 AND crc32 IS NOT NULL")?;
    let rows = stmt.query_map([], |r| {
        Ok(mix((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, i64>(1)? as u32,
        )))
    })?;
    let mut out: Vec<u64> = rows.collect::<rusqlite::Result<_>>()?;
    out.sort_unstable();
    Ok(out)
}

/// A file as four columns from `at` on have it: size, checksum, and when it was changed and made.
fn on_disk(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<OnDisk> {
    let seconds = |ns: Option<i64>| ns.map(|ns| ns.div_euclid(1_000_000_000));
    Ok(OnDisk {
        size: r.get::<_, i64>(at)? as u64,
        crc: r.get::<_, Option<i64>>(at + 1)?.map(|c| c as u32),
        time: seconds(r.get(at + 2)?),
        made: seconds(r.get(at + 3)?),
    })
}

/// Those of the named files that are directly in a folder.
fn files_in(
    db: &Db,
    volume_id: &str,
    path: &str,
    names: &[&str],
) -> Result<HashMap<String, OnDisk>> {
    let dir: Option<i64> = db
        .conn
        .prepare_cached("SELECT dir_id FROM dirs WHERE volume_id = ?1 AND path = ?2")?
        .query_row(params![volume_id, path], |r| r.get(0))
        .optional()?;
    let Some(dir) = dir else {
        return Ok(HashMap::new());
    };
    const LIVE: &str = "e.kind = 'file' AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL";
    const WHAT: &str = "SELECT e.name, e.size, e.crc32, e.mtime_ns, e.created_ns FROM entries e";
    let mut out = HashMap::new();
    let mut take = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
        out.insert(r.get(0)?, on_disk(r, 1)?);
        Ok(())
    };
    // One listing is quicker than many questions, unless the folder has far more than is asked for.
    if names.len() > ONE_BY_ONE {
        let sql = "SELECT COUNT(*) FROM (SELECT 1 FROM entries WHERE dir_id = ?1 LIMIT ?2)";
        let enough = names.len() as i64 * 8;
        let there: i64 = db
            .conn
            .prepare_cached(sql)?
            .query_row(params![dir, enough], |r| r.get(0))?;
        if there < enough {
            let mut stmt = db
                .conn
                .prepare_cached(&format!("{WHAT} WHERE e.dir_id = ?1 AND {LIVE}"))?;
            let mut rows = stmt.query(params![dir])?;
            while let Some(r) = rows.next()? {
                take(r)?;
            }
            return Ok(out);
        }
    }
    let sql = format!("{WHAT} WHERE e.dir_id = ?1 AND e.name = ?2 AND {LIVE}");
    let mut stmt = db.conn.prepare_cached(&sql)?;
    for name in names {
        let mut rows = stmt.query(params![dir, name])?;
        while let Some(r) = rows.next()? {
            take(r)?;
        }
    }
    Ok(out)
}

fn sketches(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Vec<Sketched>> {
    let mut stmt = db.conn.prepare(
        "SELECT m.container_hash, m.path, m.size, m.crc32
         FROM containers c JOIN members m ON m.container_hash = c.content_hash
         WHERE c.handler_id IN ('zip', '7z', 'rar', 'iso9660', 'raw-disc', 'disk')
           AND c.complete = 1 AND c.members >= ?1
           AND m.kind IN ('file', 'fork', 'partition')
         ORDER BY c.content_hash",
    )?;
    let mut rows = stmt.query(params![LEAST as i64])?;
    let mut out: Vec<Sketched> = Vec::new();
    let mut smallest: BinaryHeap<u64> = BinaryHeap::new();
    let mut document = false;
    let finish = |out: &mut Vec<Sketched>, smallest: &mut BinaryHeap<u64>, document: bool| {
        let sketch = std::mem::take(smallest).into_sorted_vec();
        match out.last_mut() {
            Some(last) if !document && last.files >= LEAST => last.sketch = sketch,
            _ => drop(out.pop()),
        }
    };
    while let Some(r) = rows.next()? {
        let hash = r.get_ref(0)?.as_blob()?;
        if out.last().is_none_or(|last| last.hash != hash) {
            if stopped() {
                return Ok(Vec::new());
            }
            finish(&mut out, &mut smallest, document);
            document = false;
            out.push(Sketched {
                hash: hash.to_vec(),
                files: 0,
                sketch: Vec::new(),
            });
        }
        document |= matches!(r.get_ref(1)?.as_str()?, "[Content_Types].xml" | "mimetype");
        let (size, crc): (i64, Option<i64>) = (r.get(2)?, r.get(3)?);
        let (Some(crc), true) = (crc, size > 0) else {
            continue;
        };
        if let Some(last) = out.last_mut() {
            last.files += 1;
        }
        let hash = mix((size as u64, crc as u32));
        let room = smallest.len() < SKETCH;
        if (room || smallest.peek().is_some_and(|top| hash < *top))
            && !smallest.iter().any(|h| *h == hash)
        {
            smallest.push(hash);
            if !room {
                smallest.pop();
            }
        }
    }
    finish(&mut out, &mut smallest, document);
    Ok(out)
}

/// Those whose sketches have enough in common to be worth comparing, the larger one first. Each
/// is paired with the largest like it, so that a series of backups is not a list of all pairs.
fn pairs(all: &[Sketched]) -> Vec<(usize, usize)> {
    let mut around: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, s) in all.iter().enumerate() {
        for hash in &s.sketch {
            around.entry(*hash).or_default().push(i);
        }
    }
    let mut shared: HashMap<(usize, usize), usize> = HashMap::new();
    for group in around.values() {
        let reach = if group.len() > CROWD { 1 } else { CROWD };
        for (n, a) in group.iter().enumerate() {
            for b in group.iter().skip(n + 1).take(reach) {
                *shared.entry((*a, *b)).or_default() += 1;
            }
        }
    }
    let order = |i: usize| (Reverse(all[i].files), &all[i].hash);
    let mut like: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for ((a, b), n) in shared {
        let smaller = all[a].sketch.len().min(all[b].sketch.len());
        // Less than half, since a sketch is only a sample.
        if n * 4 >= smaller {
            let (large, small) = if order(a) <= order(b) { (a, b) } else { (b, a) };
            like.entry(small).or_default().push(large);
        }
    }
    let mut out = Vec::new();
    for (small, mut larger) in like {
        larger.sort_by_key(|i| order(*i));
        // One that is itself like a larger one comes second: that one is compared with.
        out.extend(larger.first().map(|large| (*large, small)));
    }
    out
}

struct Finder<'a> {
    db: &'a Db,
    /// What [`on_disk_at_all`] says.
    on_disk: Vec<u64>,
    /// Contents that were found nowhere, and from how deep they were looked for.
    nowhere: HashMap<Hash, usize>,
    places: HashMap<Hash, Option<(String, String, Option<String>)>>,
    /// Files below a folder, by volume and path.
    folder_files: HashMap<(String, String), u64>,
}

impl Finder<'_> {
    fn members(&self, hash: &[u8]) -> Result<Vec<Member>> {
        let mut stmt = self.db.conn.prepare_cached(
            "SELECT path, size, crc32, mtime_ns, local_time FROM members
             WHERE container_hash = ?1 AND kind IN ('file', 'fork', 'partition') AND size > 0
             ORDER BY path",
        )?;
        let rows = stmt.query_map(params![hash], |r| {
            Ok(Member {
                path: r.get(0)?,
                // One without a checksum is like no other.
                contents: (
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u32,
                ),
                time: r
                    .get::<_, Option<i64>>(3)?
                    .map(|ns| ns.div_euclid(1_000_000_000)),
                local: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Where a file with these contents lies on disk, in an archive there if need be.
    fn place(&mut self, hash: &[u8], depth: usize) -> Result<Option<Side>> {
        if let Some(known) = self.places.get(hash) {
            return Ok(known.as_ref().map(side));
        }
        if self.nowhere.get(hash).is_some_and(|from| depth >= *from) {
            return Ok(None);
        }
        let direct = self
            .db
            .conn
            .prepare_cached(
                "SELECT e.volume_id, d.path, e.name FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
                 WHERE e.content_hash = ?1 AND e.kind = 'file' AND e.deleted_in_scan IS NULL
                   AND +e.parent_entry IS NULL
                   AND NOT EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = e.entry_id)
                 ORDER BY e.volume_id, d.path, e.name LIMIT 1",
            )?
            .query_row(params![hash], |r| {
                let path = join(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?);
                Ok((r.get(0)?, path, None))
            })
            .optional()?;
        let mut found = direct;
        if found.is_none() && depth < DEPTH {
            let outer: Vec<(Hash, String)> = self
                .db
                .conn
                .prepare_cached(
                    "SELECT container_hash, path FROM members WHERE content_hash = ?1
                     ORDER BY container_hash, path LIMIT 10",
                )?
                .query_map(params![hash], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (outer, path) in outer {
                if let Some(at) = self.place(&outer, depth + 1)? {
                    let inside = match at.inside {
                        Some(above) => format!("{above}/{path}"),
                        None => path,
                    };
                    found = Some((at.volume_id, at.path, Some(inside)));
                    break;
                }
            }
        }
        // Not from a place deeper in: an archive may have been left out only for the depth.
        if depth == 0 || found.is_some() {
            self.places.insert(hash.to_vec(), found.clone());
        } else {
            self.nowhere.insert(hash.to_vec(), depth);
        }
        Ok(found.as_ref().map(side))
    }

    fn archives(&mut self, one: &Sketched, other: &Sketched) -> Result<Option<SiblingRow>> {
        let (Some(mut a), Some(mut b)) = (self.place(&one.hash, 0)?, self.place(&other.hash, 0)?)
        else {
            return Ok(None);
        };
        (a.files, b.files) = (one.files, other.files);
        let (left, right) = (self.members(&one.hash)?, self.members(&other.hash)?);
        // Compared as sets with counts, so that a file moved to another folder is the same.
        let mut there: HashMap<Contents, u64> = HashMap::new();
        right
            .iter()
            .for_each(|m| *there.entry(m.contents).or_default() += 1);
        let mut only_left: BTreeMap<&str, &Member> = BTreeMap::new();
        let mut same = 0;
        for m in &left {
            match there.get_mut(&m.contents).filter(|n| **n > 0) {
                Some(n) => {
                    *n -= 1;
                    same += 1;
                }
                None => drop(only_left.insert(&m.path, m)),
            }
        }
        let percent = percent(same, a.files.max(b.files));
        if same < LEAST || same * 2 <= a.files.max(b.files) {
            return Ok(None);
        }
        let mut row = SiblingRow::new(a, b, same, percent);
        let at_right: HashMap<&str, &Member> = right.iter().map(|m| (m.path.as_str(), m)).collect();
        for m in &right {
            let left_over = there.get_mut(&m.contents).filter(|n| **n > 0);
            let Some(n) = left_over else { continue };
            *n -= 1;
            match only_left.remove(m.path.as_str()) {
                Some(old) => {
                    note(&mut row.changed, &mut row.changed_paths, &m.path);
                    let later = m.time > old.time && old.time.is_some();
                    row.newer += u64::from(later && m.local == old.local);
                }
                None => note(&mut row.added, &mut row.added_paths, &m.path),
            }
        }
        for path in only_left.keys() {
            note(&mut row.missing, &mut row.missing_paths, path);
        }
        for m in &left {
            let twin = at_right
                .get(m.path.as_str())
                .filter(|t| t.contents == m.contents);
            let times = twin.and_then(|t| Some((m.time?, t.time?, t.local)));
            if let Some((x, y, _)) = times.filter(|t| t.2 == m.local) {
                row.dated += 1;
                row.same_date += u64::from((x - y).abs() <= 2);
            }
        }
        Ok(Some(row))
    }

    /// The folders an archive was unpacked to, unless they hold what it does and no more.
    fn folders(&mut self, archive: &Sketched) -> Result<Vec<SiblingRow>> {
        let members = self.members(&archive.hash)?;
        let top = common_folder(&members);
        let below = |m: &Member| m.path[top..].to_string();
        let mut votes: HashMap<(String, String), usize> = HashMap::new();
        // Spread over the archive, so that a changed part of it does not hide the rest.
        let step = members.len().div_ceil(LOOKED_FOR).max(1);
        let mut asked = 0;
        for m in members.iter().step_by(step) {
            if asked == ENOUGH && votes.is_empty() {
                break;
            }
            asked += 1;
            if self.on_disk.binary_search(&mix(m.contents)).is_err() {
                continue;
            }
            let rel = below(m);
            let mut stmt = self.db.conn.prepare_cached(
                "SELECT e.volume_id, d.path, e.name FROM entries e
                 JOIN dirs d ON d.dir_id = e.dir_id
                 WHERE e.size = ?1 AND e.crc32 = ?2 AND e.kind = 'file'
                   AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL LIMIT ?3",
            )?;
            let (size, crc) = m.contents;
            let mut rows = stmt.query(params![size as i64, crc, PLACES])?;
            while let Some(r) = rows.next()? {
                let file = join(r.get_ref(1)?.as_str()?, r.get_ref(2)?.as_str()?);
                let folder = file.strip_suffix(&rel).and_then(|f| f.strip_suffix('/'));
                // Not a whole volume: nobody keeps an unpacked archive beside all else.
                if let Some(folder) = folder.filter(|f| !f.is_empty()) {
                    *votes.entry((r.get(0)?, folder.to_string())).or_default() += 1;
                }
            }
        }
        let mut votes: Vec<_> = votes.into_iter().filter(|(_, n)| n * 3 >= asked).collect();
        votes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if votes.is_empty() {
            return Ok(Vec::new());
        }
        let Some(mut one) = self.place(&archive.hash, 0)? else {
            return Ok(Vec::new());
        };
        one.files = archive.files;
        let mut out = Vec::new();
        for ((volume_id, path), _) in votes.into_iter().take(FOLDERS) {
            let other = Side {
                volume_id,
                path,
                inside: None,
                folder: true,
                files: 0,
            };
            let members = members.iter().map(|m| (below(m), m));
            out.extend(self.folder(one.clone(), other, members.collect())?);
        }
        Ok(out)
    }

    fn folder(
        &mut self,
        one: Side,
        mut other: Side,
        members: Vec<(String, &Member)>,
    ) -> Result<Option<SiblingRow>> {
        other.files = self.files_below(&other.volume_id, &other.path)?;
        let mut wanted: HashMap<&str, Vec<&str>> = HashMap::new();
        for (rel, _) in &members {
            let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
            wanted.entry(dir).or_default().push(name);
        }
        let mut listings: HashMap<&str, HashMap<String, OnDisk>> = HashMap::new();
        let mut row = SiblingRow::new(one, other, 0, 0);
        let (mut found, mut created) = (0, Vec::new());
        // Date on disk less the archive's, of files that are the same and of those that are not.
        let (mut kept, mut changed) = (Vec::new(), Vec::new());
        let mut seen = HashSet::new();
        for (rel, m) in &members {
            if !seen.insert(rel) {
                continue;
            }
            let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
            if !listings.contains_key(dir) {
                let full = join(&row.other.path, dir);
                let names = wanted.get(dir).map_or(&[][..], Vec::as_slice);
                let files = files_in(self.db, &row.other.volume_id, &full, names)?;
                listings.insert(dir, files);
            }
            let Some(there) = listings.get(dir).and_then(|l| l.get(name)) else {
                note(&mut row.missing, &mut row.missing_paths, rel);
                continue;
            };
            let OnDisk {
                size,
                crc,
                time,
                made,
            } = *there;
            found += u64::from(size > 0);
            let apart = time.zip(m.time).map(|(disk, archive)| disk - archive);
            if size == m.contents.0 && crc == Some(m.contents.1) {
                row.same += 1;
                kept.extend(apart);
                created.extend(made);
            } else {
                note(&mut row.changed, &mut row.changed_paths, rel);
                changed.extend(apart);
            }
        }
        row.added = row.other.files.saturating_sub(found);
        row.percent = percent(row.same, row.one.files);
        let as_it_was = row.changed + row.missing + row.added == 0;
        if row.same < LEAST || row.same * 2 <= row.one.files || as_it_was {
            return Ok(None);
        }
        let zone = zone(&kept);
        row.dated = kept.len() as u64;
        row.same_date = kept.iter().filter(|d| (*d - zone).abs() <= 2).count() as u64;
        row.newer = changed.iter().filter(|d| *d - zone > 2).count() as u64;
        row.unpacked_at = most_at_once(created);
        Ok(Some(row))
    }

    /// Files that hold something, in a folder and all below it, rolled-up ones included.
    fn files_below(&mut self, volume_id: &str, path: &str) -> Result<u64> {
        let key = (volume_id.to_string(), path.to_string());
        if let Some(n) = self.folder_files.get(&key) {
            return Ok(*n);
        }
        // '0' is the character after '/', so the second is everything that begins with the path. In
        // one query with OR, the database would go through the whole volume.
        let (from, to) = (format!("{path}/"), format!("{path}0"));
        let mut n = 0;
        for (which, from, to) in [
            ("d.path = ?2 AND ?3 = ?3", path, ""),
            ("d.path > ?2 AND d.path < ?3", &from, &to),
        ] {
            n += self
                .db
                .conn
                .prepare_cached(&format!(
                    "SELECT COALESCE(SUM(CASE WHEN e.kind = 'file' THEN e.size > 0
                                              ELSE COALESCE(e.rollup_files, 0) END), 0)
                     FROM dirs d JOIN entries e ON e.dir_id = d.dir_id
                     WHERE d.volume_id = ?1 AND {which}
                       AND e.deleted_in_scan IS NULL AND +e.parent_entry IS NULL"
                ))?
                .query_row(params![volume_id, from, to], |r| r.get::<_, i64>(0))?;
        }
        self.folder_files.insert(key, n as u64);
        Ok(n as u64)
    }
}

impl SiblingRow {
    fn new(one: Side, other: Side, same: u64, percent: u8) -> Self {
        SiblingRow {
            one,
            other,
            same,
            percent,
            changed: 0,
            missing: 0,
            added: 0,
            changed_paths: Vec::new(),
            missing_paths: Vec::new(),
            added_paths: Vec::new(),
            newer: 0,
            dated: 0,
            same_date: 0,
            unpacked_at: None,
            method: "files matched by size and CRC32".into(),
        }
    }
}

fn side((volume_id, path, inside): &(String, String, Option<String>)) -> Side {
    Side {
        volume_id: volume_id.clone(),
        path: path.clone(),
        inside: inside.clone(),
        folder: false,
        files: 0,
    }
}

/// Rounded down, so that only what is all the same is 100 percent.
fn percent(part: u64, whole: u64) -> u8 {
    (part * 100 / whole.max(1)).min(100) as u8
}

fn note(count: &mut u64, names: &mut Vec<String>, path: &str) {
    *count += 1;
    if names.len() < NAMED {
        names.push(path.to_string());
    }
}

/// How much of every path is the folder all of them are in, with its slash.
fn common_folder(members: &[Member]) -> usize {
    let Some(first) = members.first().map(|m| m.path.as_str()) else {
        return 0;
    };
    let mut common = first.rfind('/').map_or(0, |at| at + 1);
    for m in members {
        while !m.path.starts_with(&first[..common]) {
            common = first[..common - 1].rfind('/').map_or(0, |at| at + 1);
        }
    }
    common
}

/// Seconds the clock of an archive was behind, as most of its dates have it. Not only of those
/// without a time zone: many programs ignore the one an archive states when they unpack it.
fn zone(kept: &[i64]) -> i64 {
    let mut votes: BTreeMap<i64, u64> = BTreeMap::new();
    for apart in kept {
        // Every zone is a multiple of a quarter of an hour, at most 14 hours away.
        let nearest = (apart + HOUR / 8).div_euclid(HOUR / 4) * (HOUR / 4);
        if (apart - nearest).abs() <= 2 && nearest.abs() <= 14 * HOUR {
            *votes.entry(nearest).or_default() += 1;
        }
    }
    let most = votes.into_iter().max_by_key(|(_, n)| *n);
    most.map_or(0, |(zone, _)| zone)
}

/// The start of the hour in which most were created, if that is more than half of them.
fn most_at_once(mut created: Vec<i64>) -> Option<i64> {
    created.sort_unstable();
    let middle = *created.get(created.len() / 2)?;
    let near: Vec<i64> = created
        .iter()
        .copied()
        .filter(|t| (t - middle).abs() <= HOUR)
        .collect();
    (near.len() * 2 > created.len()).then(|| near[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(path: &str) -> Member {
        Member {
            path: path.into(),
            contents: (1, 1),
            time: None,
            local: false,
        }
    }

    #[test]
    fn the_folder_around_all_files_is_found() {
        let of = |paths: &[&str]| {
            let members: Vec<Member> = paths.iter().map(|p| member(p)).collect();
            common_folder(&members)
        };
        assert_eq!(of(&["app-1/a", "app-1/src/b"]), 6);
        assert_eq!(of(&["app-1/src/a", "app-10/src/b"]), 0);
        assert_eq!(of(&["a", "b/c"]), 0);
        assert_eq!(of(&[]), 0);
    }

    // Asked for one by one, listed at once, or in a folder with far more in it: the same answer.
    #[test]
    fn files_are_found_in_small_and_in_very_large_folders() {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO dirs (dir_id, volume_id, path) VALUES (1, 'v', 'a');
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
                 INSERT INTO entries (volume_id, dir_id, name, kind, size, crc32, scan_level,
                                      first_scan, last_scan)
                 SELECT 'v', 1, 'f' || i, 'file', i, i, 2, 1, 1 FROM n;",
            )
            .unwrap();
        for wanted in [1, ONE_BY_ONE, 100, 500] {
            let names: Vec<String> = (0..wanted).map(|i| format!("f{}", i * 3)).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).chain(["no"]).collect();
            let found = files_in(&db, "v", "a", &names).unwrap();
            assert!(!found.contains_key("no"));
            for (i, name) in names[..wanted].iter().enumerate() {
                assert_eq!(found[*name].crc, Some(i as u32 * 3), "{wanted}");
            }
        }
        assert!(files_in(&db, "v", "b", &["f1"]).unwrap().is_empty());
    }

    #[test]
    fn the_time_zone_is_what_most_files_say() {
        let five = -5 * HOUR;
        let kept = [five, five + 2, 77_777_777, 0];
        assert_eq!(zone(&kept), five);
        assert_eq!(zone(&[1234]), 0);
    }

    #[test]
    fn when_it_was_unpacked_needs_a_majority() {
        assert_eq!(most_at_once(vec![100, 110, 120, 99_999]), Some(100));
        assert_eq!(most_at_once(vec![0, 50_000, 100_000]), None);
        assert_eq!(most_at_once(Vec::new()), None);
    }
}
