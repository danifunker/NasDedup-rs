//! The same picture in several files: smaller, saved again, in another format, or sent by a messenger.
//!
//! Versions are found by a very small copy of each (`photos/small.rs`), also when one lies on its
//! side. Two photos that were taken at **different moments** are never one, however alike:
//! the next shot of a series can look like a copy. A picture that does not say when it
//! was taken is only joined to one moment.
//!
//! What a messenger sends has lost when and where it was taken, so a file that still says so is
//! no extra copy of one that does not. Pictures with other brightness or colours, or cut to
//! another shape, are **edited** and listed apart, as are series and what is not certain
//! ([`PhotoReport::related`]). The user's answers are kept with those about songs.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::alike::{known, stored, Groups, Known, Place};
use crate::db::Db;
use crate::songs::{answers, key_of, Answers};
use crate::sorting::{sorted, Akin, Folder, FolderRow, Folders, Graded, Media, SortedRow};

mod small;
pub use small::Small;
use small::{Likeness, Sketch};

pub(crate) const NAME: &str = "photos";

/// What a handler finds out about a picture.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub format: String,
    /// As it is to be shown.
    pub width: u32,
    pub height: u32,
    /// Seconds by the camera's clock, whose time zone is not known, and the part of a second.
    pub taken: Option<i64>,
    pub taken_ms: Option<u32>,
    pub camera: Option<String>,
    /// Whether it says where it was taken.
    pub place: bool,
    pub edited_with: Option<String>,
    /// Of a JPEG, from 1 to 100.
    pub quality: Option<u32>,
    pub grey: bool,
    /// Bytes for a thousand pixels; worked out here, since a handler does not know the size.
    pub density: u32,
}

impl Facts {
    pub fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// `2022-02-15 14:07`, as the camera's clock showed it.
    pub fn taken_at(&self) -> Option<String> {
        let taken = self.taken?;
        let (days, second) = (taken.div_euclid(86_400), taken.rem_euclid(86_400));
        // Years counted from March, in eras of 400.
        let days = days + 719_468;
        let day_of_era = days.rem_euclid(146_097);
        let year =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day = day_of_era - (365 * year + year / 4 - year / 100);
        let month = (5 * day + 2) / 153;
        let (day, month) = (day - (153 * month + 2) / 5 + 1, (month + 2) % 12 + 1);
        let year = year + days.div_euclid(146_097) * 400 + i64::from(month <= 2);
        let (hour, minute) = (second / 3600, second / 60 % 60);
        Some(format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"
        ))
    }

    /// What its bytes are worth: newer formats need fewer for the same picture.
    fn worth(&self) -> u64 {
        let factor = match self.format.as_str() {
            // Without loss, which takes far more of them.
            "PNG" => 4,
            "HEIC" => 20,
            "WebP" => 14,
            _ => 10,
        };
        // Of the whole picture: one with more pixels may have fewer bytes for each.
        self.density as u64 * self.pixels() / 1000 * factor
    }

    /// What this one has and another has not, apart from the picture.
    pub fn has_beside(&self, other: &Facts) -> Vec<String> {
        let mut out = Vec::new();
        if self.taken.is_some() && other.taken.is_none() {
            out.push("when it was taken".to_string());
        }
        if self.place && !other.place {
            out.push("where it was taken".to_string());
        }
        out
    }

    /// `None` when one does not say; else whether both are of one moment.
    fn same_moment(&self, other: &Facts) -> Option<bool> {
        let same = self.taken? == other.taken?;
        let parts = self
            .taken_ms
            .zip(other.taken_ms)
            .is_none_or(|(a, b)| a == b);
        Some(same && parts)
    }

    fn same_camera(&self, other: &Facts) -> bool {
        self.camera == other.camera
    }

    /// Whether they have the same shape, lying or standing.
    fn same_shape(&self, other: &Facts) -> bool {
        let sides = |f: &Facts| {
            (
                f.width.max(f.height) as f64,
                f.width.min(f.height).max(1) as f64,
            )
        };
        let ((a, b), (c, d)) = (sides(self), sides(other));
        ((a / b) / (c / d) - 1.0).abs() < 0.03
    }
}

impl Graded for Facts {
    fn rank(&self) -> (u64, u64) {
        (self.pixels(), self.worth())
    }

    fn as_good_as(&self, other: &Facts) -> bool {
        // A few rows cut off, or a bitrate not far below, make no difference one can be sure of.
        self.pixels() * 100 >= other.pixels() * 95
            && self.worth() * 100 >= other.worth() * 60
            && other.has_beside(self).is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub file: Place,
    pub facts: Facts,
    /// Byte for byte one that is listed before it.
    pub copy: bool,
    /// Another file here is as good and says as much.
    pub extra: bool,
    /// What the best one does not say.
    pub own: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhotoRow {
    pub title: String,
    /// The best first.
    pub versions: Vec<Version>,
    pub extra_bytes: u64,
}

/// What two pictures have to do with each other that are not taken for the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kin {
    Unsure,
    /// The same shot, with other colours or cut to another shape.
    Edited,
    /// Taken within seconds of each other, of much the same.
    NextShot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Related {
    /// What [`crate::songs::answer`] knows it by.
    pub key: String,
    pub facts: Facts,
    /// Every file with this version, the best first.
    pub files: Vec<Place>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelatedRow {
    pub kin: Kin,
    pub one: Related,
    pub other: Related,
    /// How alike they are, in percent.
    pub alike: u8,
    /// Whether the user was asked and has not answered yet.
    pub open: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhotoReport {
    pub rows: Vec<PhotoRow>,
    pub related: Vec<RelatedRow>,
    pub folders: Vec<FolderRow>,
    /// Pictures in the index that were looked at, and those with more than one file.
    pub files: u64,
    pub pictures: u64,
    pub extra_bytes: u64,
}

/// Rows kept.
const PICTURES: usize = 50_000;
/// From here on the detail of two is the same, and from here on it may be.
const SAME: f32 = 0.96;
const MAYBE: f32 = 0.92;
/// A copy that was only saved again is at most 2 and 3.5 apart; more contrast by half was 14 and 9.
const TONE: f32 = 5.0;
const COLOUR: f32 = 5.0;
/// Shots of one camera this close together are a series when they show much the same.
const SERIES_SECONDS: i64 = 10;
const SERIES: f32 = 0.75;
/// Pictures compared in one go.
const BATCH: usize = 512;
/// More likenesses than this mean a picture that says nothing, such as a blank form.
const CROWD: usize = 200;

/// What the last scan's refresh found.
pub fn photos(db: &Db) -> Result<PhotoReport> {
    let Some(mut report) = stored::<PhotoReport>(db, NAME)? else {
        if db.kept_only {
            return Ok(PhotoReport::default());
        }
        return Ok(work_out(db, &|| false)?.unwrap_or_default());
    };
    let given = answers(db)?;
    for row in report.related.iter_mut().filter(|r| r.open) {
        let (one, other) = (key_of(&row.one.key)?, key_of(&row.other.key)?);
        row.open = !given.contains_key(&(one.clone(), other.clone()))
            && !given.contains_key(&(other, one));
    }
    Ok(report)
}

fn all_known(db: &Db) -> Result<Vec<Known<Facts>>> {
    let mut all: Vec<Known<Facts>> = known(&db.conn, "photo", false)?;
    for k in &mut all {
        let bytes = k.files.first().map_or(0, |f| f.bytes);
        k.facts.density = (bytes * 1000 / k.facts.pixels().max(1)).min(u32::MAX as u64) as u32;
    }
    Ok(all)
}

/// `None` when stopped.
pub(crate) fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Option<PhotoReport>> {
    let all = all_known(db)?;
    if !compare_new(db, &all, stopped)? {
        return Ok(None);
    }
    let (groups, related) = group(&all, pairs(db, &all)?, &answers(db)?);
    let mut report = PhotoReport {
        files: all.iter().map(|k| k.files.len() as u64).sum(),
        related,
        ..PhotoReport::default()
    };
    let mut folders = Folders::default();
    folders.media = Media::Photos;
    for group in &groups {
        folders.add(&all, group);
        if group.len() < 2 && all[group[0]].files.len() < 2 {
            continue;
        }
        let row = picture(&all, group);
        report.pictures += 1;
        report.extra_bytes += row.extra_bytes;
        report.rows.push(row);
    }
    report
        .rows
        .sort_by_key(|r| std::cmp::Reverse(r.extra_bytes));
    report.rows.truncate(PICTURES);
    report.related.truncate(PICTURES);
    report.folders = folders.rows();
    Ok(Some(report))
}

pub(crate) fn tiny_bmp(print: &[u32]) -> Option<Vec<u8>> {
    Small::from_print(print).map(|s| s.bmp())
}

fn small_of(db: &Db, hash: &[u8]) -> Result<Option<Small>> {
    let sql = "SELECT print FROM looks WHERE content_hash = ?1";
    let mut stmt = db.conn.prepare_cached(sql)?;
    // It may have been read anew since it was listed.
    let print: Option<Vec<u8>> = stmt.query_row([hash], |r| r.get(0)).optional()?;
    Ok(print.and_then(|p| Small::from_print(&crate::handler::print_from(&p))))
}

/// Compare what was not seen before with everything. False when stopped; what was done until
/// then is kept.
fn compare_new(db: &Db, all: &[Known<Facts>], stopped: &dyn Fn() -> bool) -> Result<bool> {
    let mut seen: Vec<bool> = {
        let sql = "SELECT EXISTS (SELECT 1 FROM photo_seen WHERE content_hash = ?1)";
        let mut stmt = db.conn.prepare(sql)?;
        let is = |k: &Known<Facts>| stmt.query_row([&k.hash], |r| r.get(0));
        all.iter().map(is).collect::<rusqlite::Result<_>>()?
    };
    if seen.iter().all(|s| *s) {
        return Ok(true);
    }
    let mut sketches: Vec<Option<Sketch>> = Vec::with_capacity(all.len());
    for k in all {
        sketches.push(small_of(db, &k.hash)?.map(|s| s.sketch()));
    }
    // By the camera's clock, to find other versions of a shot and the ones next to it.
    let mut shots: HashMap<&str, Vec<(i64, usize)>> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        if let (Some(camera), Some(taken)) = (&k.facts.camera, k.facts.taken) {
            shots.entry(camera).or_default().push((taken, i));
        }
    }
    shots.values_mut().for_each(|s| s.sort());
    let new: Vec<usize> = (0..all.len()).filter(|i| !seen[*i]).collect();
    for batch in new.chunks(BATCH) {
        if stopped() {
            return Ok(false);
        }
        let mut turned = Vec::with_capacity(batch.len());
        for i in batch {
            let small = small_of(db, &all[*i].hash)?;
            turned.push(small.map(|s| [1, 6, 3, 8].map(|t| s.turned(t).sketch())));
        }
        let first = batch[0];
        let is_new = |b: usize| !seen[b];
        let found: Vec<Vec<(usize, u32)>> = batch
            .par_iter()
            .zip(&turned)
            .map(|(a, ways)| {
                let Some(ways) = ways else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                for (b, sketch) in sketches.iter().enumerate() {
                    // Of two new ones, the later looks for the earlier.
                    let Some(sketch) = sketch.as_ref().filter(|_| b < *a || !is_new(b)) else {
                        continue;
                    };
                    let way = ways.iter().position(|w| w.may_match(sketch));
                    if let Some(way) = way.filter(|_| b != *a) {
                        out.push((b, [1, 6, 3, 8][way]));
                    }
                }
                out
            })
            .collect();
        let tx = db.conn.unchecked_transaction()?;
        for (a, mut with) in batch.iter().zip(found) {
            if with.len() > CROWD {
                with.clear();
            }
            let facts = &all[*a].facts;
            if let (Some(camera), Some(taken)) = (&facts.camera, facts.taken) {
                let series = &shots[camera.as_str()];
                let from = series.partition_point(|s| s.0 < taken - SERIES_SECONDS);
                let near = series[from..].iter();
                let near = near
                    .take_while(|s| s.0 <= taken + SERIES_SECONDS)
                    .take(CROWD);
                for (_, b) in near.filter(|s| s.1 != *a && (s.1 < *a || seen[s.1])) {
                    if !with.iter().any(|w| w.0 == *b) {
                        with.push((*b, 1));
                    }
                }
            }
            let Some(one) = small_of(db, &all[*a].hash)?.filter(|_| !with.is_empty()) else {
                continue;
            };
            for (b, way) in with {
                let Some(other) = small_of(db, &all[b].hash)? else {
                    continue;
                };
                let l = one.turned(way).likeness(&other);
                let other = &all[b].facts;
                let shot = match other.same_moment(facts) {
                    Some(true) => other.same_camera(facts),
                    Some(false) => l.whole >= SERIES,
                    None => false,
                };
                if l.detail < MAYBE && !shot {
                    continue;
                }
                let mut stmt = db.conn.prepare_cached(
                    "INSERT INTO photo_pairs (one, other, detail, whole, tone, colour)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (one, other) DO UPDATE SET
                         detail = excluded.detail, whole = excluded.whole,
                         tone = excluded.tone, colour = excluded.colour",
                )?;
                let numbers = [l.detail, l.whole, l.tone, l.colour].map(f64::from);
                let (x, y, [d, w, t, c]) = (&all[*a].hash, &all[b].hash, numbers);
                stmt.execute(params![x, y, d, w, t, c])?;
            }
        }
        for a in batch {
            let sql = "INSERT INTO photo_seen (content_hash) VALUES (?1) ON CONFLICT DO NOTHING";
            db.conn.prepare_cached(sql)?.execute([&all[*a].hash])?;
        }
        tx.commit()?;
        debug_assert!(batch.iter().all(|a| *a >= first));
        batch.iter().for_each(|a| seen[*a] = true);
    }
    Ok(true)
}

type Pairs = Vec<(usize, usize, Likeness)>;

/// The surest first.
fn pairs(db: &Db, all: &[Known<Facts>]) -> Result<Pairs> {
    let known = all.iter().enumerate().map(|(i, k)| (&k.hash[..], i));
    let by_hash: HashMap<&[u8], usize> = known.collect();
    let sql = "SELECT one, other, detail, whole, tone, colour FROM photo_pairs";
    let mut stmt = db.conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let one = by_hash.get(r.get_ref(0)?.as_blob()?);
        if let (Some(a), Some(b)) = (one, by_hash.get(r.get_ref(1)?.as_blob()?)) {
            let number = |i| r.get::<_, f64>(i).map(|n| n as f32);
            let found = Likeness {
                detail: number(2)?,
                whole: number(3)?,
                tone: number(4)?,
                colour: number(5)?,
            };
            out.push((*a, *b, found));
        }
    }
    out.sort_by(|x, y| {
        y.2.detail
            .total_cmp(&x.2.detail)
            .then((x.0, x.1).cmp(&(y.0, y.1)))
    });
    Ok(out)
}

/// `Ok` is the same; `None` when they have nothing to do with each other.
fn judge(a: &Facts, b: &Facts, l: &Likeness) -> Option<std::result::Result<(), Kin>> {
    let fine = l.detail >= SAME && l.whole >= 0.97;
    let alike = (fine || (l.detail >= 0.93 && l.whole >= 0.99)) && a.same_shape(b);
    let touched = l.tone > TONE || l.colour > COLOUR || a.grey != b.grey;
    match a.same_moment(b) {
        // Of one moment, whatever became of it.
        Some(true) if a.same_camera(b) => Some(match alike && !touched {
            true => Ok(()),
            false => Err(Kin::Edited),
        }),
        Some(_) => {
            let apart = a.taken.unwrap_or(0).abs_diff(b.taken.unwrap_or(0));
            if a.same_camera(b) && apart <= SERIES_SECONDS as u64 && l.whole >= SERIES {
                Some(Err(Kin::NextShot))
            } else {
                // A clock that was set later, or something photographed twice.
                (alike && l.detail >= 0.985).then_some(Err(Kin::Unsure))
            }
        }
        None if alike && touched => Some(Err(Kin::Edited)),
        None if alike => Some(Ok(())),
        None => (l.detail >= MAYBE && l.whole >= 0.9).then_some(Err(Kin::Unsure)),
    }
}

/// Groups that are of one moment at most.
struct Moments {
    groups: Groups,
    /// One of the group that says when it was taken.
    dated: HashMap<usize, usize>,
    apart: Vec<(usize, usize)>,
}

impl Moments {
    /// Join two unless that would make two moments one, or the user said no.
    fn join(&mut self, all: &[Known<Facts>], a: usize, b: usize) -> bool {
        let (a, b) = (self.groups.of(a), self.groups.of(b));
        if a == b {
            return true;
        }
        let (one, other) = (self.dated.get(&a).copied(), self.dated.get(&b).copied());
        let differ = |x: usize, y: usize| all[x].facts.same_moment(&all[y].facts) == Some(false);
        if one.zip(other).is_some_and(|(x, y)| differ(x, y)) || self.told_apart(a, b) {
            return false;
        }
        self.groups.join(a, b);
        if let Some(dated) = one.or(other) {
            self.dated.insert(self.groups.of(a), dated);
        }
        true
    }

    /// Whether their groups are of two moments, which the two themselves do not say.
    fn known_apart(&mut self, all: &[Known<Facts>], a: usize, b: usize) -> bool {
        let moment = |x: usize, y: usize| all[x].facts.same_moment(&all[y].facts);
        let (one, other) = (self.groups.of(a), self.groups.of(b));
        let dated = self.dated.get(&one).zip(self.dated.get(&other));
        moment(a, b).is_none() && dated.is_some_and(|(x, y)| moment(*x, *y) == Some(false))
    }

    fn told_apart(&mut self, a: usize, b: usize) -> bool {
        let (a, b) = (self.groups.of(a), self.groups.of(b));
        let groups = &mut self.groups;
        self.apart.iter().any(|(x, y)| {
            let (x, y) = (groups.of(*x), groups.of(*y));
            (x, y) == (a, b) || (y, x) == (a, b)
        })
    }
}

fn group(
    all: &[Known<Facts>],
    found: Pairs,
    answers: &Answers,
) -> (Vec<Vec<usize>>, Vec<RelatedRow>) {
    let by_hash = all.iter().enumerate().map(|(i, k)| (&k.hash[..], i));
    let by_hash: HashMap<&[u8], usize> = by_hash.collect();
    let dated = (0..all.len()).filter(|i| all[*i].facts.taken.is_some());
    let mut moments = Moments {
        groups: Groups::new(all.len()),
        dated: dated.map(|i| (i, i)).collect(),
        apart: Vec::new(),
    };
    let mut joined = Vec::new();
    for ((one, other), same) in answers {
        if let (Some(a), Some(b)) = (by_hash.get(&one[..]), by_hash.get(&other[..])) {
            match same {
                true => joined.push((*a, *b)),
                false => moments.apart.push((*a, *b)),
            }
        }
    }
    // The user's word counts more than a clock.
    joined.iter().for_each(|(a, b)| moments.groups.join(*a, *b));
    let mut open = Vec::new();
    for (a, b, l) in found {
        match judge(&all[a].facts, &all[b].facts, &l) {
            Some(Ok(())) if moments.join(all, a, b) => {}
            Some(Ok(())) => open.push((a, b, l, Kin::Unsure)),
            Some(Err(kin)) => open.push((a, b, l, kin)),
            None => {}
        }
    }
    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..all.len() {
        members.entry(moments.groups.of(i)).or_default().push(i);
    }
    for same in members.values_mut() {
        same.sort_by_key(|n| std::cmp::Reverse(all[*n].facts.rank()));
    }
    let mut seen = HashSet::new();
    let mut related = Vec::new();
    // What is certain of two answers the question about them.
    open.sort_by_key(|(_, _, _, kin)| (*kin == Kin::Unsure, *kin));
    for (a, b, l, kin) in open {
        let (ga, gb) = (moments.groups.of(a), moments.groups.of(b));
        let told = kin == Kin::Unsure && moments.told_apart(a, b);
        let told = told || moments.known_apart(all, a, b);
        if ga == gb || told || !seen.insert((ga.min(gb), ga.max(gb))) {
            continue;
        }
        let side = |i: usize, group: usize| Related {
            key: crate::hash::hex(&all[i].hash),
            facts: all[i].facts.clone(),
            files: {
                let others = members[&group].iter().filter(|n| **n != i);
                let same = std::iter::once(&i).chain(others);
                same.flat_map(|n| all[*n].files.clone()).collect()
            },
        };
        related.push(RelatedRow {
            kin,
            one: side(a, ga),
            other: side(b, gb),
            alike: (l.detail.max(l.whole).clamp(0.0, 1.0) * 100.0) as u8,
            open: kin == Kin::Unsure,
        });
    }
    related.sort_by(|a, b| {
        let key = |r: &RelatedRow| (r.kin, r.one.files.first().map(|f| f.path.clone()));
        key(a).cmp(&key(b))
    });
    (members.into_values().collect(), related)
}

fn picture(all: &[Known<Facts>], group: &[usize]) -> PhotoRow {
    let mut order = group.to_vec();
    let replaces = |i: usize| {
        let others = group.iter().filter(|j| **j != i);
        let facts = &all[i].facts;
        others.filter(|j| facts.as_good_as(&all[**j].facts)).count()
    };
    // The one that replaces most of the others comes first, else the largest.
    order.sort_by_cached_key(|i| std::cmp::Reverse((replaces(*i), all[*i].facts.rank())));
    let mut versions: Vec<Version> = Vec::new();
    for i in order {
        let k = &all[i];
        for (n, file) in k.files.iter().enumerate() {
            let better = |v: &Version| !v.extra && v.facts.as_good_as(&k.facts);
            let covered = versions.iter().any(better);
            let first = versions.first();
            versions.push(Version {
                own: first.map_or(Vec::new(), |v| k.facts.has_beside(&v.facts)),
                file: file.clone(),
                facts: k.facts.clone(),
                copy: n > 0,
                extra: n > 0 || covered,
            });
        }
    }
    let path = &versions[0].file.path;
    let extra = versions.iter().filter(|v| v.extra);
    PhotoRow {
        title: path.rsplit('/').next().unwrap_or(path).to_string(),
        extra_bytes: extra.map(|v| v.file.bytes).sum(),
        versions,
    }
}

/// Go through all pictures in some folders: are they in the others, and as good there? With no
/// other folders they are compared with everything outside them.
pub fn sort_out(db: &Db, messy: &[Folder], tidy: &[Folder]) -> Result<Vec<SortedRow<Facts>>> {
    let report = photos(db)?;
    let all = all_known(db)?;
    let rows = report.rows.iter();
    let groups: Vec<_> = rows
        .map(|r| r.versions.iter().map(|v| (&v.file, &v.facts)).collect())
        .collect();
    // The next shot of a series is another picture.
    let akin = report.related.iter().filter(|r| r.kin != Kin::NextShot);
    let akin = akin.map(|r| Akin {
        unsure: r.open,
        one: (&r.one.files[..], &r.one.facts),
        other: (&r.other.files[..], &r.other.facts),
    });
    Ok(sorted(
        &groups,
        &akin.collect::<Vec<_>>(),
        &all,
        messy,
        tidy,
    ))
}

#[cfg(test)]
mod tests {
    use super::small::tests::scene;
    use super::*;
    use crate::handler::{Look, LookKind};

    fn facts(width: u32, height: u32, taken: Option<i64>, place: bool) -> Facts {
        Facts {
            format: "JPEG".into(),
            width,
            height,
            taken,
            camera: taken.map(|_| "Camera".to_string()),
            place,
            ..Facts::default()
        }
    }

    /// An index with these pictures, each a path, its bytes, facts and small copy.
    fn index(files: &[(&str, i64, Facts, Small)]) -> Db {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO machines (machine_id, hostname, os, arch, agent_version)
                     VALUES ('m', 'm', '', '', '');
                 INSERT INTO volumes (volume_id) VALUES ('v');
                 INSERT INTO rules (rules_id, version, body, created_at) VALUES (1, '', '', 0);
                 INSERT INTO scans (scan_id, machine_id, volume_id, root_path, started_at, status, rules_id)
                     VALUES (1, 'm', 'v', '', 0, 'completed', 1);",
            )
            .unwrap();
        for (n, (path, bytes, facts, small)) in files.iter().enumerate() {
            let (dir, name) = path.rsplit_once('/').unwrap();
            let look = Look {
                kind: LookKind::Photo,
                facts: serde_json::to_string(facts).unwrap(),
                print: small.print(),
            };
            let hash = [n as u8 + 1; 32];
            let sql = "INSERT INTO dirs (volume_id, path) VALUES ('v', ?1) ON CONFLICT DO NOTHING";
            db.conn.execute(sql, [dir]).unwrap();
            db.conn
                .execute(
                    "INSERT INTO entries (volume_id, dir_id, name, kind, size, content_hash,
                         scan_level, first_scan, last_scan)
                     SELECT 'v', dir_id, ?2, 'file', ?4, ?3, 3, 1, 1 FROM dirs WHERE path = ?1",
                    params![dir, name, &hash[..], bytes],
                )
                .unwrap();
            crate::store::save_look(&db.conn, &hash, Some(&look)).unwrap();
        }
        db
    }

    // M7: a smaller copy without its date is an extra copy; the next shot of a series, however alike,
    // and an edited one are not, and a better copy that has lost its date keeps the other from being one.
    #[test]
    fn versions_series_and_edits_are_told_apart() {
        let day = 1_600_000_000;
        let saved = |seed| scene(seed, |v| (v / 4.0).round() * 4.0);
        let db = index(&[
            (
                "album/one.jpg",
                4_000_000,
                facts(4000, 3000, Some(day), true),
                scene(1, |v| v),
            ),
            (
                "album/next.jpg",
                4_000_000,
                facts(4000, 3000, Some(day + 1), true),
                saved(1),
            ),
            (
                "album/edit.jpg",
                4_000_000,
                facts(4000, 3000, Some(day), true),
                scene(1, |v| v * 1.3),
            ),
            (
                "phone/sent.jpg",
                90_000,
                facts(1024, 768, None, false),
                scene(1, |v| v),
            ),
            (
                "album/two.jpg",
                900_000,
                facts(2000, 1500, Some(day + 90), false),
                scene(2, |v| v),
            ),
            (
                "phone/two.jpg",
                4_000_000,
                facts(4000, 3000, None, false),
                saved(2),
            ),
            (
                "phone/lying.jpg",
                80_000,
                facts(600, 800, None, false),
                scene(2, |v| v).turned(6),
            ),
            (
                "phone/other.jpg",
                80_000,
                facts(800, 600, None, false),
                scene(3, |v| v),
            ),
        ]);
        let report = work_out(&db, &|| false).unwrap().unwrap();
        assert_eq!((report.files, report.pictures), (8, 2), "{report:#?}");
        let names = |r: &PhotoRow| {
            let of = |v: &Version| (v.file.path.clone(), v.extra);
            r.versions.iter().map(of).collect::<Vec<_>>()
        };
        let row = |name: &str| report.rows.iter().find(|r| r.title == name).unwrap();
        let sent = ("phone/sent.jpg".to_string(), true);
        assert_eq!(
            names(row("one.jpg")),
            [("album/one.jpg".to_string(), false), sent]
        );
        let two = &report
            .rows
            .iter()
            .find(|r| r.versions.len() == 3)
            .unwrap()
            .versions;
        let of = |path: &str| two.iter().find(|v| v.file.path == path).unwrap();
        assert!(!of("album/two.jpg").extra && !of("phone/two.jpg").extra);
        assert_eq!(of("album/two.jpg").own, ["when it was taken"]);
        assert!(of("phone/lying.jpg").extra);
        let kin: Vec<Kin> = report.related.iter().map(|r| r.kin).collect();
        assert_eq!(kin, [Kin::Edited, Kin::NextShot, Kin::NextShot]);

        let seen: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM photo_seen", [], |r| r.get(0))
            .unwrap();
        assert_eq!(seen, 8);
        let folder = |path: &str| vec![("v".to_string(), path.to_string())];
        let rows = sort_out(&db, &folder("phone"), &folder("album")).unwrap();
        let of = |name: &str| {
            rows.iter()
                .find(|r| r.file.path.ends_with(name))
                .unwrap()
                .finding
        };
        use crate::sorting::Finding;
        assert_eq!(of("sent.jpg"), Finding::Better);
        assert_eq!(of("other.jpg"), Finding::Nowhere);
        assert_eq!(of("two.jpg"), Finding::Worse);
    }

    #[test]
    fn the_cameras_clock_is_written_as_it_was() {
        let at = |taken| facts(1, 1, Some(taken), false).taken_at().unwrap();
        assert_eq!(at(0), "1970-01-01 00:00");
        assert_eq!(at(1_644_934_040), "2022-02-15 14:07");
        assert_eq!(at(951_782_399), "2000-02-28 23:59");
        assert_eq!(at(951_868_799), "2000-02-29 23:59");
        assert_eq!(at(-86_400), "1969-12-31 00:00");
    }

    #[test]
    fn a_question_is_asked_once() {
        let db = index(&[
            (
                "a/one.jpg",
                100,
                facts(400, 300, Some(5), false),
                scene(1, |v| v),
            ),
            (
                "a/two.jpg",
                100,
                facts(400, 300, Some(500_000), false),
                scene(1, |v| v),
            ),
        ]);
        let ask = |db: &Db| work_out(db, &|| false).unwrap().unwrap();
        let report = ask(&db);
        assert_eq!((report.pictures, report.related.len()), (0, 1));
        let (one, other) = (&report.related[0].one.key, &report.related[0].other.key);
        crate::songs::answer(&db, one, other, Some(true)).unwrap();
        assert_eq!(ask(&db).pictures, 1);
        crate::songs::answer(&db, one, other, Some(false)).unwrap();
        let report = ask(&db);
        assert_eq!((report.pictures, report.related.len()), (0, 0));
    }
}
