//! The same film or episode in several files: another size, codec, source or language.
//!
//! Versions are found by their **rhythm** (`videos/rhythm.rs`): nothing is decoded, and names do not
//! count, which are often wrong. Files of about the same length are compared with each other, and
//! those with much the same name whatever their length, which finds cuts and excerpts.
//!
//! The picture may be the same and the **language** another one, so a file that has a language the
//! better one lacks is not counted as an extra copy, and no version is called as good as
//! another without the languages of that one, its surround sound and its commentary.
//!
//! A **disc image** has several films, each with a rhythm of its own; [`all_known`] makes a video of each,
//! so that an extracted episode is found on its disc. The disc is never an extra copy, since it
//! has more than the one film. The files of a DVD that lies in a folder are put together there too.
//!
//! A longer or shorter one, and what cannot be told for certain, are no duplicates: they are in
//! [`VideoReport::related`]. The user's answers are kept with those about songs
//! ([`crate::songs::answer`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::alike::{known, stored, Groups, Known, Place};
use crate::db::Db;
use crate::songs::{answers, key_of, Answers, Judged};
use crate::sorting::{sorted, Akin, Folder, FolderRow, Folders, Graded, Media, SortedRow};

mod rhythm;
pub use rhythm::Rhythm;
use rhythm::{beats, Comparer, Likeness, CERTAIN, LEAST};

pub(crate) const NAME: &str = "videos";

/// A sound track.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    pub codec: String,
    pub channels: u32,
    /// Three letters or two, as the file has it; `None` when it does not say.
    pub language: Option<String>,
    pub title: Option<String>,
}

/// What a handler finds out about a video.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub container: String,
    pub title: Option<String>,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub hdr: bool,
    /// Pictures a second.
    pub fps: f64,
    /// Of the pictures alone, on average.
    pub kbps: u32,
    pub duration_ms: u64,
    pub sounds: Vec<Sound>,
    /// The language of each; empty when it does not say.
    pub subtitles: Vec<String>,
    /// Of a disc, whose facts are those of its longest film: every film on it.
    pub titles: Vec<DiscTitle>,
}

/// A film on a DVD or Blu-ray disc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscTitle {
    pub facts: Facts,
    /// What it takes on the disc.
    pub bytes: u64,
    /// Where in the disc's print its rhythm is, and how many numbers it has.
    pub start: u32,
    pub numbers: u32,
}

/// One spelling for each language: files have two letters or three, of two standards.
fn language(code: &str) -> String {
    let code = code
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    const SAME: &[(&str, &[&str])] = &[
        ("eng", &["en"]),
        ("ger", &["de", "deu"]),
        ("fre", &["fr", "fra"]),
        ("spa", &["es"]),
        ("ita", &["it"]),
        ("dut", &["nl", "nld"]),
        ("jpn", &["ja"]),
        ("chi", &["zh", "zho"]),
        ("por", &["pt"]),
        ("rus", &["ru"]),
        ("pol", &["pl"]),
        ("cze", &["cs", "ces"]),
        ("heb", &["he"]),
        ("kor", &["ko"]),
        ("swe", &["sv"]),
        ("dan", &["da"]),
        ("nor", &["no", "nob"]),
        ("fin", &["fi"]),
    ];
    let known = SAME
        .iter()
        .find(|(_, other)| other.contains(&code.as_str()));
    known.map_or(code, |(name, _)| name.to_string())
}

impl Facts {
    /// The languages that are spoken, each once, in the order of the tracks. A track that does not
    /// say is `?`: it could be any, so it is never taken for another one.
    pub fn languages(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for sound in &self.sounds {
            let l = sound.language.as_deref().map_or("?".into(), language);
            if !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }

    fn commentaries(&self) -> usize {
        let titles = self.sounds.iter().filter_map(|s| s.title.as_ref());
        titles
            .filter(|t| t.to_lowercase().contains("comment"))
            .count()
    }

    /// The most channels a language has, as far as they matter: 5.1 or stereo.
    fn channels(&self, wanted: &str) -> u32 {
        let of = self
            .sounds
            .iter()
            .filter(|s| s.language.as_deref().map_or("?".into(), language) == wanted);
        of.map(|s| s.channels.min(6)).max().unwrap_or(0)
    }

    /// What this has and another one has not, apart from the quality of the picture.
    pub fn has_beside(&self, other: &Facts) -> Vec<String> {
        let mut out = Vec::new();
        for l in self.languages() {
            let (here, there) = (self.channels(&l), other.channels(&l));
            if !other.languages().contains(&l) {
                out.push(match l.as_str() {
                    "?" => "sound of unknown language".to_string(),
                    _ => format!("sound: {l}"),
                });
            } else if here > there && here > 2 {
                out.push(format!("surround sound: {l}"));
            }
        }
        if self.commentaries() > other.commentaries() {
            out.push("commentary".into());
        }
        if self.hdr && !other.hdr {
            out.push("HDR".into());
        }
        out
    }

    /// Lines of a picture that is as wide as television's: a film in wide screen has fewer.
    pub fn lines(&self) -> u32 {
        self.height.max(self.width * 9 / 16)
    }

    /// 2160, 1080, 720 and so on; a few lines cut off make no other size.
    fn size(&self) -> u64 {
        let sizes = [2160, 1440, 1080, 720, 576, 480, 360, 240];
        let near = sizes.into_iter().find(|s| self.lines() * 100 >= s * 92);
        near.unwrap_or(0).into()
    }

    /// What the bitrate is worth: newer codecs need less for the same picture.
    fn worth(&self) -> u64 {
        let factor = match self.codec.as_str() {
            "AV1" => 20,
            "HEVC" => 17,
            "VP9" => 15,
            "MPEG-4" | "VP8" => 7,
            "MPEG-2" | "MPEG-1" => 5,
            _ => 10,
        };
        self.kbps as u64 * factor
    }

    fn picture_as_good_as(&self, other: &Facts) -> bool {
        // Bitrates are a rough measure: a third less makes no difference one can be sure of.
        let (a, b) = (self.size(), other.size());
        a > b || (a == b && self.worth() * 100 >= other.worth() * 70)
    }
}

impl Graded for Facts {
    fn rank(&self) -> (u64, u64) {
        (self.size(), self.worth())
    }

    fn as_good_as(&self, other: &Facts) -> bool {
        self.picture_as_good_as(other) && other.has_beside(self).is_empty()
    }

    fn lacks_language(&self, other: &Facts) -> bool {
        let here = self.languages();
        other.languages().iter().any(|l| !here.contains(l))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub file: Place,
    pub facts: Facts,
    /// Byte for byte one that is listed before it.
    pub copy: bool,
    /// Another file here is as good and has all that this one has.
    pub extra: bool,
    /// What the best one has not: languages, surround sound, commentary, HDR.
    #[serde(default)]
    pub own: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoRow {
    pub title: String,
    /// The best first.
    pub versions: Vec<Version>,
    /// What the extra ones take.
    pub extra_bytes: u64,
}

/// What two videos have to do with each other that are not taken for the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kin {
    Unsure,
    /// All of one is in the other, which is longer.
    PartOf,
    /// Some of it is in both.
    InPart,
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
    /// Percent of each that is in the other.
    pub of_one: u8,
    pub of_other: u8,
    /// Whether the user was asked and has not answered yet.
    pub open: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VideoReport {
    pub rows: Vec<VideoRow>,
    pub related: Vec<RelatedRow>,
    pub folders: Vec<FolderRow>,
    /// Videos in the index that were looked at, and films with more than one file.
    pub files: u64,
    pub films: u64,
    pub extra_bytes: u64,
}

/// Rows kept.
const FILMS: usize = 50_000;
/// How much of one has to be in the other to be all of it: pieces with little going on may not fit.
const ALL: u8 = 70;
/// Less in common than this is an opening or a chance.
const SOME: u8 = 25;
/// Lengths this far apart, in percent, are compared; and so far apart they are still one version.
const NEAR: u64 = 12;
const SAME_LENGTH: u64 = 3;
/// More files of one name than this are no versions of one film.
const CROWD: usize = 40;

/// What the last scan's refresh found.
pub fn videos(db: &Db) -> Result<VideoReport> {
    match stored::<VideoReport>(db, NAME)? {
        Some(mut report) => {
            let given = answers(db)?;
            for row in report.related.iter_mut().filter(|r| r.open) {
                let (one, other) = (key_of(&row.one.key)?, key_of(&row.other.key)?);
                row.open = !given.contains_key(&(one.clone(), other.clone()))
                    && !given.contains_key(&(other, one));
            }
            Ok(report)
        }
        None if db.kept_only => Ok(Default::default()),
        None => Ok(work_out(db, &|| false)?.unwrap_or_default()),
    }
}

type Pairs = Vec<(usize, usize, Likeness)>;

/// Where the rhythm of a video is: the print of these contents, or a part of it.
struct Source {
    hash: Vec<u8>,
    start: usize,
    numbers: usize,
    /// Where it begins in the whole film.
    begins_ms: u64,
}

/// Every video, and what each is recognised by.
struct Videos {
    all: Vec<Known<Facts>>,
    /// Of each of `all`, by its hash, where that is not simply the print of its contents.
    made: HashMap<Vec<u8>, Vec<Source>>,
}

impl Videos {
    fn print(&self, db: &Db, i: usize) -> Result<Vec<u32>> {
        let read = |hash: &[u8]| -> Result<Vec<u32>> {
            let sql = "SELECT print FROM looks WHERE content_hash = ?1";
            let mut stmt = db.conn.prepare_cached(sql)?;
            // It may have been read anew since it was listed.
            let print: Option<Vec<u8>> = stmt.query_row([hash], |r| r.get(0)).optional()?;
            Ok(crate::handler::print_from(&print.unwrap_or_default()))
        };
        let hash = &self.all[i].hash;
        let Some(parts) = self.made.get(hash) else {
            return read(hash);
        };
        // Each part begins where the clock says, or its half seconds would drift apart.
        let mut out = Vec::new();
        for part in parts {
            let all = read(&part.hash)?;
            let end = part.start.saturating_add(part.numbers).min(all.len());
            let numbers = all.get(part.start..end).unwrap_or_default();
            out.resize((part.begins_ms as f64 / 500.0).round() as usize, 0);
            out.extend(numbers.iter().flat_map(|n| n.to_le_bytes()));
        }
        out.resize(out.len().next_multiple_of(4), 0);
        let out = crate::handler::print_from(&out);
        Ok(out)
    }
}

/// `video_ts/vts_01` and 2, of the second file of a DVD's first set of titles.
fn part_of_dvd(path: &str) -> Option<(String, u32)> {
    let path = path.to_lowercase();
    let stem = path.strip_suffix(".vob")?;
    let (set, n) = stem.rsplit_once('_')?;
    let named = set.rsplit('/').next()?.starts_with("vts_");
    let n = n.parse().ok().filter(|n| (1..=9).contains(n))?;
    named.then(|| (set.to_string(), n))
}

/// All videos of the index, each film of a disc for itself, sorted by length.
fn all_known(db: &Db) -> Result<Videos> {
    let mut out = Videos {
        all: Vec::new(),
        made: HashMap::new(),
    };
    // Volume and set, to the files that belong to it.
    type Parts = BTreeMap<u32, (Vec<u8>, Facts, Place)>;
    let mut dvds: BTreeMap<(String, String), Parts> = BTreeMap::new();
    for mut k in known::<Facts>(&db.conn, "video", false)? {
        let titles = std::mem::take(&mut k.facts.titles);
        for (n, title) in titles.iter().enumerate() {
            // The facts are in it, so that a disc that is read anew is compared anew.
            let mut hash = Sha256::new();
            hash.update(&k.hash);
            hash.update(serde_json::to_vec(title)?);
            let hash = hash.finalize().to_vec();
            let part = |f: &Place| Place {
                title: n as u32 + 1,
                bytes: title.bytes.min(f.bytes),
                ..f.clone()
            };
            out.made.insert(
                hash.clone(),
                vec![Source {
                    hash: k.hash.clone(),
                    start: title.start as usize,
                    numbers: title.numbers as usize,
                    begins_ms: 0,
                }],
            );
            out.all.push(Known {
                hash,
                facts: title.facts.clone(),
                print: Vec::new(),
                files: k.files.iter().map(part).collect(),
            });
        }
        if !titles.is_empty() {
            continue;
        }
        k.files.retain(|file| {
            let Some((set, n)) = part_of_dvd(&file.path) else {
                return true;
            };
            let dvd = dvds.entry((file.volume_id.clone(), set)).or_default();
            dvd.insert(n, (k.hash.clone(), k.facts.clone(), file.clone()));
            false
        });
        if !k.files.is_empty() {
            out.all.push(k);
        }
    }
    let mut joined: HashMap<Vec<u8>, usize> = HashMap::new();
    for ((_, set), files) in dvds {
        // Like a film of a disc: there are menus and more beside it.
        let set_number = set.rsplit('_').next().and_then(|n| n.parse().ok());
        let set_number = set_number.unwrap_or(1).max(1);
        let mut hash = Sha256::new();
        files.values().for_each(|(part, _, _)| hash.update(part));
        let hash = hash.finalize().to_vec();
        let mut whole: Option<(Facts, Place)> = None;
        let mut parts = Vec::new();
        for (part, facts, mut file) in files.into_values() {
            file.title = set_number;
            parts.push(Source {
                hash: part,
                start: 0,
                numbers: usize::MAX,
                begins_ms: whole.as_ref().map_or(0, |w| w.0.duration_ms),
            });
            match &mut whole {
                None => whole = Some((facts, file)),
                Some((all, place)) => {
                    let ms = (all.duration_ms + facts.duration_ms).max(1);
                    let bits = |f: &Facts| f.kbps as u64 * f.duration_ms;
                    all.kbps = ((bits(all) + bits(&facts)) / ms) as u32;
                    all.duration_ms = ms;
                    place.bytes += file.bytes;
                }
            }
        }
        let Some((facts, place)) = whole else {
            continue;
        };
        if let Some(i) = joined.get(&hash) {
            out.all[*i].files.push(place);
            continue;
        }
        joined.insert(hash.clone(), out.all.len());
        out.made.insert(hash.clone(), parts);
        out.all.push(Known {
            hash,
            facts,
            print: Vec::new(),
            files: vec![place],
        });
    }
    out.all.sort_by_key(|k| k.facts.duration_ms);
    Ok(out)
}

/// Whether two are films of the same disc.
fn on_one_disc(a: &Known<Facts>, b: &Known<Facts>) -> bool {
    a.files
        .iter()
        .zip(&b.files)
        .any(|(a, b)| a.title > 0 && b.title > 0 && a.path == b.path && a.volume_id == b.volume_id)
}

/// `None` when stopped.
pub(crate) fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Option<VideoReport>> {
    let videos = all_known(db)?;
    if !compare_new(db, &videos, stopped)? {
        return Ok(None);
    }
    let all = videos.all;
    let found = pairs(db, &all)?;
    let (groups, related) = group(&all, found, &answers(db)?);
    let mut report = VideoReport {
        files: all.iter().map(|k| k.files.len() as u64).sum(),
        related,
        ..VideoReport::default()
    };
    let mut folders = Folders::default();
    folders.media = Media::Videos;
    for group in &groups {
        folders.add(&all, group);
        // Images that are byte for byte the same are found without this.
        let first = &all[group[0]].files;
        if group.len() < 2 && (first.len() < 2 || first[0].title > 0) {
            continue;
        }
        let row = film(&all, group);
        report.films += 1;
        report.extra_bytes += row.extra_bytes;
        report.rows.push(row);
    }
    let by_size = |r: &VideoRow| std::cmp::Reverse(r.extra_bytes);
    report.rows.sort_by_key(by_size);
    report.rows.truncate(FILMS);
    report.related.truncate(FILMS);
    report.folders = folders.rows();
    Ok(Some(report))
}

fn name_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The episode a name speaks of: `S04E02` or `4x02`.
fn episode(name: &str) -> Option<(usize, u32, u32)> {
    let bytes = name.as_bytes();
    let number = |from: usize| {
        let digits = bytes[from..]
            .iter()
            .take(4)
            .take_while(|b| b.is_ascii_digit())
            .count();
        Some((
            name.get(from..from + digits)?.parse::<u32>().ok()?,
            from + digits,
        ))
    };
    (0..bytes.len()).find_map(|at| {
        let begins = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        if !begins || !matches!(bytes[at], b's' | b'S') {
            return None;
        }
        let (season, next) = number(at + 1)?;
        if !matches!(bytes.get(next)?, b'e' | b'E') {
            return None;
        }
        let (episode, _) = number(next + 1)?;
        Some((at, season, episode))
    })
}

/// What a file is called, without what only says how good it is: to find what may belong together.
fn called(path: &str) -> String {
    let plain = |s: &str| {
        let letters = s.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect::<String>()
    };
    let name = name_of(path);
    if let Some((at, season, episode)) = episode(name) {
        let show = plain(&name[..at]);
        // `S04E07 - Reunion.mkv` lies in a folder that says of what.
        let show = if show.is_empty() {
            "?".to_string()
        } else {
            show
        };
        return format!("{show} {season} {episode}");
    }
    let end = name.find(['(', '[', '{']).filter(|at| *at > 2);
    let name = &name[..end.unwrap_or(name.len())];
    let words = name.split([' ', '.', '_']);
    let quality = |w: &&str| {
        let w = w.to_lowercase();
        let lines = w.trim_end_matches(['p', 'i']);
        let size = lines.len() < w.len() && lines.parse::<u32>().is_ok_and(|n| n >= 240);
        size || [
            "bluray", "webrip", "web-dl", "webdl", "hdtv", "dvdrip", "x264", "x265",
        ]
        .iter()
        .any(|q| w.starts_with(q))
    };
    let words: Vec<&str> = words.take_while(|w| !quality(w)).collect();
    plain(&words.join(" "))
}

/// Compare what was not seen before with everything of a like length or name. False when stopped;
/// what was done until then is kept.
fn compare_new(db: &Db, videos: &Videos, stopped: &dyn Fn() -> bool) -> Result<bool> {
    let all = &videos.all[..];
    let mut seen: Vec<bool> = {
        let sql = "SELECT EXISTS (SELECT 1 FROM video_seen WHERE content_hash = ?1)";
        let mut stmt = db.conn.prepare(sql)?;
        let is = |k: &Known<Facts>| stmt.query_row([&k.hash], |r| r.get(0));
        all.iter().map(is).collect::<rusqlite::Result<_>>()?
    };
    if seen.iter().all(|s| *s) {
        return Ok(true);
    }
    let mut names: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        let mut here: Vec<String> = k.files.iter().map(|f| called(&f.path)).collect();
        here.sort();
        here.dedup();
        for name in here.into_iter().filter(|n| n.len() > 2) {
            names.entry(name).or_default().push(i);
        }
    }
    let mut namesakes: Vec<HashSet<usize>> = vec![HashSet::new(); all.len()];
    for same in names.values().filter(|s| s.len() > 1 && s.len() <= CROWD) {
        for i in same {
            namesakes[*i].extend(same.iter().filter(|j| *j != i));
        }
    }
    let read = |i: usize| anyhow::Ok(beats(&videos.print(db, i)?));
    // All of about one length are held at once; the window moves up with the length.
    let mut held: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
    let mut comparer = Comparer::default();
    let mut tx = db.conn.unchecked_transaction()?;
    for a in 0..all.len() {
        if seen[a] {
            continue;
        }
        if stopped() {
            tx.commit()?;
            return Ok(false);
        }
        let long = all[a].facts.duration_ms;
        let near = |i: usize| {
            let other = all[i].facts.duration_ms;
            long.abs_diff(other) * 100 <= long.max(other) * NEAR
        };
        let first = (0..a).rev().take_while(|i| near(*i)).last().unwrap_or(a);
        let last = (a..all.len()).take_while(|i| near(*i)).last().unwrap_or(a);
        held = held.split_off(&first);
        let one = match held.remove(&a) {
            Some(known) => known,
            None => read(a)?,
        };
        // Those that are new too and come later will look for this one.
        let with = (first..=last).chain(namesakes[a].iter().copied());
        let with = with.filter(|b| *b != a && (seen[*b] || *b < a));
        let with: Vec<usize> = with.filter(|b| !on_one_disc(&all[a], &all[*b])).collect();
        let mut apart: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
        for b in with.iter().filter(|_| one.len() >= LEAST) {
            let to = match (first..=last).contains(b) {
                true => &mut held,
                false => &mut apart,
            };
            if !to.contains_key(b) {
                to.insert(*b, read(*b)?);
            }
        }
        let beats = |b: &usize| Some((*b, &held.get(b).or(apart.get(b))?[..]));
        let others: Vec<(usize, &[f32])> = with.iter().filter_map(beats).collect();
        for (b, found) in comparer.compare((a, &one), &others) {
            let mut stmt = db.conn.prepare_cached(
                "INSERT INTO video_pairs (one, other, first, second, score)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (one, other) DO UPDATE SET
                     first = excluded.first, second = excluded.second, score = excluded.score",
            )?;
            let (x, y) = (&all[a].hash, &all[b].hash);
            stmt.execute(params![x, y, found.first, found.second, found.score as f64])?;
        }
        held.insert(a, one);
        seen[a] = true;
        let sql = "INSERT INTO video_seen (content_hash) VALUES (?1) ON CONFLICT DO NOTHING";
        db.conn.prepare_cached(sql)?.execute([&all[a].hash])?;
        if a % 200 == 199 {
            tx.commit()?;
            tx = db.conn.unchecked_transaction()?;
        }
    }
    tx.commit()?;
    Ok(true)
}

fn pairs(db: &Db, all: &[Known<Facts>]) -> Result<Pairs> {
    let known = all.iter().enumerate().map(|(i, k)| (&k.hash[..], i));
    let by_hash: HashMap<&[u8], usize> = known.collect();
    let mut stmt = db
        .conn
        .prepare("SELECT one, other, first, second, score FROM video_pairs")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let one = by_hash.get(r.get_ref(0)?.as_blob()?);
        if let (Some(a), Some(b)) = (one, by_hash.get(r.get_ref(1)?.as_blob()?)) {
            let found = Likeness {
                first: r.get(2)?,
                second: r.get(3)?,
                score: r.get::<_, f64>(4)? as f32,
            };
            out.push((*a, *b, found));
        }
    }
    out.sort_by(|x, y| {
        y.2.score
            .total_cmp(&x.2.score)
            .then((x.0, x.1).cmp(&(y.0, y.1)))
    });
    Ok(out)
}

/// `None` when they have an opening in common at most, else what they are; `Ok` is the same.
fn judge(a: &Facts, b: &Facts, l: &Likeness) -> Option<std::result::Result<(), Kin>> {
    let (least, most) = (l.first.min(l.second), l.first.max(l.second));
    let (x, y) = (a.duration_ms, b.duration_ms);
    let as_long = x.abs_diff(y) * 100 <= x.max(y) * SAME_LENGTH;
    match l.score >= CERTAIN {
        true if least >= ALL && as_long => Some(Ok(())),
        true if most >= ALL => Some(Err(Kin::PartOf)),
        true if most >= SOME => Some(Err(Kin::InPart)),
        false if least >= ALL && as_long => Some(Err(Kin::Unsure)),
        _ => None,
    }
}

fn group(
    all: &[Known<Facts>],
    found: Pairs,
    answers: &Answers,
) -> (Vec<Vec<usize>>, Vec<RelatedRow>) {
    let by_hash = all.iter().enumerate().map(|(i, k)| (&k.hash[..], i));
    let by_hash: HashMap<&[u8], usize> = by_hash.collect();
    let mut judged = Judged {
        groups: Groups::new(all.len()),
        apart: Vec::new(),
    };
    let mut joined = Vec::new();
    for ((one, other), same) in answers {
        if let (Some(a), Some(b)) = (by_hash.get(&one[..]), by_hash.get(&other[..])) {
            match same {
                true => joined.push((*a, *b)),
                false => judged.apart.push((*a, *b)),
            }
        }
    }
    joined.iter().for_each(|(a, b)| judged.groups.join(*a, *b));
    let judge_two = |a: usize, b: usize, l: &Likeness| judge(&all[a].facts, &all[b].facts, l);
    for (a, b, l) in &found {
        if judge_two(*a, *b, l) == Some(Ok(())) {
            judged.join(*a, *b);
        }
    }
    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..all.len() {
        members.entry(judged.groups.of(i)).or_default().push(i);
    }
    let mut seen = HashSet::new();
    let mut related = Vec::new();
    for (a, b, l) in &found {
        let (ga, gb) = (judged.groups.of(*a), judged.groups.of(*b));
        if ga == gb || !seen.insert((ga.min(gb), ga.max(gb))) {
            continue;
        }
        let kin = match judge_two(*a, *b, l) {
            None => continue,
            // The user said that they are not the same.
            Some(Ok(())) => Kin::InPart,
            Some(Err(Kin::Unsure)) if judged.told_apart(*a, *b) => Kin::InPart,
            Some(Err(kin)) => kin,
        };
        let side = |i: usize, group: usize| {
            let mut same = members[&group].clone();
            same.sort_by_key(|n| (*n != i, std::cmp::Reverse(all[*n].facts.rank())));
            Related {
                key: crate::hash::hex(&all[i].hash),
                facts: all[i].facts.clone(),
                files: same.iter().flat_map(|n| all[*n].files.clone()).collect(),
            }
        };
        related.push(RelatedRow {
            kin,
            one: side(*a, ga),
            other: side(*b, gb),
            of_one: l.first,
            of_other: l.second,
            open: kin == Kin::Unsure,
        });
    }
    related.sort_by(|a, b| {
        let key = |r: &RelatedRow| (r.kin, r.one.files.first().map(|f| f.path.clone()));
        key(a).cmp(&key(b))
    });
    let groups = judged.groups.all();
    (
        groups.into_iter().filter(|g| !g.is_empty()).collect(),
        related,
    )
}

fn film(all: &[Known<Facts>], group: &[usize]) -> VideoRow {
    let mut order = group.to_vec();
    // Of one size the one that replaces most of the others comes first.
    let replaces = |i: usize| {
        let others = group.iter().filter(|j| **j != i);
        others
            .filter(|j| all[i].facts.as_good_as(&all[**j].facts))
            .count()
    };
    order.sort_by_cached_key(|i| {
        let (size, worth) = all[*i].facts.rank();
        std::cmp::Reverse((size, replaces(*i), worth))
    });
    let mut versions: Vec<Version> = Vec::new();
    for i in order {
        let k = &all[i];
        for (n, file) in k.files.iter().enumerate() {
            let covered = versions
                .iter()
                .any(|v| !v.extra && v.facts.as_good_as(&k.facts));
            let first = versions.first();
            let own = first.map_or(Vec::new(), |v| k.facts.has_beside(&v.facts));
            versions.push(Version {
                own,
                file: file.clone(),
                facts: k.facts.clone(),
                copy: n > 0,
                // A disc has more than this film.
                extra: file.title == 0 && (n > 0 || covered),
            });
        }
    }
    let named = versions.iter().find(|v| v.file.title == 0);
    let title = name_of(&named.unwrap_or(&versions[0]).file.path).to_string();
    let extra = versions.iter().filter(|v| v.extra);
    VideoRow {
        title,
        extra_bytes: extra.map(|v| v.file.bytes).sum(),
        versions,
    }
}

/// Go through all videos in some folders: are they in the others, and as good there? With no other
/// folders they are compared with everything outside them.
pub fn sort_out(db: &Db, messy: &[Folder], tidy: &[Folder]) -> Result<Vec<SortedRow<Facts>>> {
    let report = videos(db)?;
    let all = all_known(db)?.all;
    let rows = report.rows.iter();
    let groups: Vec<_> = rows
        .map(|r| r.versions.iter().map(|v| (&v.file, &v.facts)).collect())
        .collect();
    let akin = report.related.iter().map(|r| Akin {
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
    use super::rhythm::tests::film as rhythm_of;
    use super::*;
    use crate::handler::{Look, LookKind};
    use crate::sorting::Finding;

    fn facts(height: u32, kbps: u32, minutes: u64, languages: &[&str]) -> Facts {
        let sound = |l: &&str| Sound {
            language: (!l.is_empty()).then(|| l.to_string()),
            ..Sound::default()
        };
        Facts {
            codec: "H.264".into(),
            width: height * 16 / 9,
            height,
            kbps,
            duration_ms: minutes * 60_000,
            sounds: languages.iter().map(sound).collect(),
            ..Facts::default()
        }
    }

    #[test]
    fn a_version_is_as_good_only_with_all_languages() {
        let best = facts(1080, 5000, 20, &["eng"]);
        assert!(best.as_good_as(&facts(720, 5000, 20, &["en-US"])));
        assert!(!best.as_good_as(&facts(720, 900, 20, &["ita"])));
        assert!(best.lacks_language(&facts(720, 900, 20, &["eng", "ita"])));
        // One that does not say may have it or not, so neither replaces the other.
        let silent = facts(1080, 5000, 20, &[""]);
        assert!(!silent.as_good_as(&facts(720, 900, 20, &["ita"])));
        assert!(!best.as_good_as(&facts(720, 900, 20, &[""])));
        // Nor does stereo replace surround sound, or a file one with a commentary.
        let mut more = facts(720, 900, 20, &["eng", "eng"]);
        (more.sounds[0].channels, more.sounds[1].title) = (6, Some("Director's Commentary".into()));
        assert_eq!(
            more.has_beside(&best),
            ["surround sound: eng", "commentary"]
        );
        assert!(!best.as_good_as(&more));
        // A film in wide screen has fewer lines, not a smaller picture.
        let mut wide = facts(1080, 5000, 20, &["eng"]);
        wide.height = 800;
        assert!(wide.as_good_as(&best) && best.as_good_as(&wide));
    }

    #[test]
    fn names_say_what_may_belong_together() {
        for (path, name) in [
            ("TV/Show/Show - S04E02.1.mkv", "show 4 2"),
            ("TV/Show/show.s04e02.1080p.WEB.mkv", "show 4 2"),
            ("x/Alien (1979)/Alien (1979) Bluray-1080p.mkv", "alien"),
            ("x/Alien.1080p.x265.mkv", "alien"),
            ("x/Class of 1999.mkv", "classof1999"),
        ] {
            assert_eq!(called(path), name, "{path}");
        }
        assert_eq!(episode("Bones1E02"), None);
    }

    /// An index with these videos, each a path, facts and the film and version it shows.
    fn index(files: &[(&str, Facts, u64, u64)]) -> Db {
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
        for (n, (path, facts, film, version)) in files.iter().enumerate() {
            let (dir, name) = path.rsplit_once('/').unwrap();
            let halves = (facts.duration_ms / 500) as usize;
            let look = Look {
                kind: LookKind::Video,
                facts: serde_json::to_string(facts).unwrap(),
                print: rhythm_of(halves, *film, *version),
            };
            let hash = [n as u8 + 1; 32];
            let sql = "INSERT INTO dirs (volume_id, path) VALUES ('v', ?1) ON CONFLICT DO NOTHING";
            db.conn.execute(sql, [dir]).unwrap();
            db.conn
                .execute(
                    "INSERT INTO entries (volume_id, dir_id, name, kind, size, content_hash,
                         scan_level, first_scan, last_scan)
                     SELECT 'v', dir_id, ?2, 'file', 100, ?3, 3, 1, 1 FROM dirs WHERE path = ?1",
                    params![dir, name, &hash[..]],
                )
                .unwrap();
            crate::store::save_look(&db.conn, &hash, Some(&look)).unwrap();
        }
        db
    }

    // M7: versions of one episode are found whatever they are called; one with another language is no
    // extra copy, a longer one is told apart, and another episode has nothing to do with them.
    #[test]
    fn versions_of_an_episode_are_found_and_its_languages_count() {
        let db = index(&[
            (
                "TV/Show - S01E01 WEB.mkv",
                facts(1080, 5000, 22, &["eng"]),
                1,
                0,
            ),
            (
                "TV/Show - S01E01 HDTV.mkv",
                facts(720, 900, 22, &["eng"]),
                1,
                2,
            ),
            (
                "TV/Show - S01E01 b.mkv",
                facts(1080, 4000, 22, &["ita"]),
                1,
                3,
            ),
            (
                "TV/Show - S01E02.mkv",
                facts(1080, 5000, 22, &["eng"]),
                2,
                0,
            ),
            ("new/untitled.mkv", facts(480, 700, 22, &["eng"]), 2, 4),
            ("new/other.mkv", facts(480, 700, 22, &["eng"]), 9, 0),
            (
                "new/Show S01E01 long.mkv",
                facts(480, 700, 30, &["eng"]),
                1,
                1,
            ),
        ]);
        let report = work_out(&db, &|| false).unwrap().unwrap();
        assert_eq!((report.files, report.films), (7, 2));
        let first = report.rows.iter().find(|r| r.versions.len() == 3).unwrap();
        assert_eq!(first.title, "Show - S01E01 WEB");
        let extra = |r: &VideoRow| r.versions.iter().map(|v| v.extra).collect::<Vec<_>>();
        assert_eq!(
            (extra(first), first.extra_bytes),
            (vec![false, false, true], 100)
        );
        assert_eq!(report.related.len(), 1, "{:?}", report.related);
        assert_eq!(report.related[0].kin, Kin::PartOf);
        // Nothing is compared twice.
        let seen: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM video_seen", [], |r| r.get(0))
            .unwrap();
        assert_eq!(seen, 7);

        let folder = |path: &str| vec![("v".to_string(), path.to_string())];
        let rows = sort_out(&db, &folder("new"), &folder("TV")).unwrap();
        let found: Vec<_> = rows
            .iter()
            .map(|r| (name_of(&r.file.path), r.finding))
            .collect();
        let want = [
            ("untitled", Finding::Better),
            ("Show S01E01 long", Finding::OtherVersion),
            ("other", Finding::Nowhere),
        ];
        assert_eq!(found, want);
        let rows = sort_out(&db, &folder("TV"), &folder("new")).unwrap();
        assert_eq!(
            rows.iter()
                .filter(|r| r.finding == Finding::TwiceHere)
                .count(),
            1
        );
    }
}
