//! The same song in several files: another format, another quality, other tags.
//!
//! Two files hold the same song when
//! - their **sound** is the same byte for byte and only what is written around it differs, such
//!   as tags and cover; or
//! - they are the **same recording**: nearly all of each is in the other, and fits there
//!   (`songs/compare.rs`). That holds across formats, bitrates, encoders and remasters; or
//! - one of them cannot be decoded, such as Opus, and title, artist and length are the same.
//!
//! A shorter cut, another mix and what cannot be told for certain are no duplicates: they are in
//! [`SongReport::related`]. Some of them are questions, which [`answer`] takes the user's word on;
//! that counts more than anything found here. So is a file that sounds like another one but
//! says that it is another mix.
//!
//! Comparing every pair would take for ever. A fingerprint has eight numbers a second, of which
//! many stay exactly the same in another format, so songs that share a few of these
//! numbers are compared and no others.
//!
//! Which version is **best** goes by the format first (one without loss), then by bitrate, with
//! what each codec makes of it. A file that was made from a poor one and saved without loss
//! passes for good; nothing here can tell.
//!
//! [`FolderRow`] answers whether a folder has anything the rest of the index does not: for
//! each folder with music, how many of its songs are elsewhere too, as good or not. [`sort_out`]
//! goes through chosen folders file by file, against other chosen ones.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::alike::{known, stored, Groups, Known, Place};
use crate::db::Db;
use crate::handler::print_from;

mod compare;
use compare::{compare, Likeness, Verdict};

pub(crate) const NAME: &str = "songs";

/// What a handler finds out about a music file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track: Option<u32>,
    pub year: Option<u32>,
    pub disc: Option<u32>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    pub label: Option<String>,
    /// Which version this is, by the tags: `Farley & Heller mix`, `live in Bonn`.
    pub mix: Option<String>,
    pub remixer: Option<String>,
    /// MusicBrainz' number of the recording, and the record industry's.
    pub recording_id: Option<String>,
    pub isrc: Option<String>,
    /// `MP3`, `AAC`, `FLAC` and so on.
    pub codec: String,
    pub lossless: bool,
    /// Of the sound alone, on average.
    pub kbps: u32,
    pub vbr: bool,
    pub sample_rate: u32,
    pub bits: Option<u32>,
    pub channels: u32,
    pub duration_ms: u64,
    pub encoder: Option<String>,
    /// SHA-256 of the sound without tags, or the checksum FLAC keeps of it.
    pub sound: Option<String>,
}

impl Facts {
    /// Title and artist without what is only spelling.
    fn names(&self) -> (String, String) {
        let plain = |s: &Option<String>| {
            let letters = s.iter().flat_map(|s| s.chars());
            let letters = letters.filter(|c| c.is_alphanumeric());
            letters.flat_map(char::to_lowercase).collect::<String>()
        };
        (plain(&self.title), plain(&self.artist))
    }

    /// Which version a file says it is, by its tags or else its name.
    pub fn version(&self, path: &str) -> Option<String> {
        let remixer = || self.remixer.as_ref().map(|r| format!("{r} remix"));
        let title = self.title.as_deref().and_then(mix_in);
        let tags = title.or_else(|| self.mix.clone()).or_else(remixer);
        tags.or_else(|| mix_in(name_of(path)))
    }

    /// Larger is better.
    fn quality(&self) -> (bool, u64) {
        let worth = match self.codec.as_str() {
            "Opus" => 16,
            "AAC" | "Vorbis" => 13,
            _ => 10,
        };
        let of_lossless = self.sample_rate as u64 * self.bits.unwrap_or(16) as u64;
        match self.lossless {
            true => (true, of_lossless),
            false => (false, self.kbps as u64 * worth),
        }
    }

    /// As good as another, or better. Bitrates that are nearly the same count as the same.
    fn as_good_as(&self, other: &Facts) -> bool {
        let (a, b) = (self.quality(), other.quality());
        (a.0 && !b.0) || (a.0 == b.0 && a.1 * 100 >= b.1 * 95)
    }
}

/// `Go West (Farley & Heller mix)` is the Farley & Heller mix. A remaster is no other version.
fn mix_in(title: &str) -> Option<String> {
    const WORDS: &[&str] = &[
        "mix",
        "remix",
        "edit",
        "live",
        "version",
        "instrumental",
        "acoustic",
        "extended",
        "radio",
        "dub",
        "demo",
        "cappella",
        "acapella",
        "vip",
        "bootleg",
        "mashup",
        "club",
        "reprise",
        "unplugged",
        "karaoke",
        "session",
        "cover",
        "maxi",
        "cut",
        "rework",
    ];
    let mut found: Vec<&str> = Vec::new();
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[']) {
        let inside = &rest[open + 1..];
        let end = inside.find([')', ']']).unwrap_or(inside.len());
        found.push(&inside[..end]);
        rest = &inside[end..];
    }
    found.extend(title.rsplit_once(" - ").map(|(_, last)| last));
    let is_mix = |text: &&str| {
        let mut words = text.split(|c: char| !c.is_alphanumeric());
        words.any(|w| WORDS.contains(&w.to_lowercase().as_str()))
    };
    let mix = found.into_iter().find(is_mix)?;
    (!plain(mix).is_empty()).then(|| mix.trim().to_string())
}

/// A version's name to compare: without what does not make it another one.
fn plain(mix: &str) -> String {
    const NOTHING: &[&str] = &[
        "remaster",
        "remastered",
        "version",
        "album",
        "original",
        "the",
        "single",
        "explicit",
        "and",
        "edit",
        "digital",
        "2023",
        "stereo",
    ];
    let words = mix
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase);
    let words = words.filter(|w| !NOTHING.contains(&w.as_str()));
    words
        .filter(|w| w.len() != 4 || w.parse::<u32>().is_err())
        .collect()
}

/// How a file relates to the best one of its song.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relation {
    Best,
    /// The same file, byte for byte.
    Copy,
    /// The same sound as a better one or another listed before it, with other tags.
    SameSound,
    /// It sounds the same.
    SameRecording,
    /// The same title, artist and length. It could not be listened to.
    SameTitle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub file: Place,
    pub facts: Facts,
    pub relation: Relation,
}

/// What two songs have to do with each other that are not taken for the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kin {
    /// Both are there from beginning to end, but do not quite fit.
    Unsure,
    /// They sound the same and count as the same, but one says that it is another mix.
    OtherName,
    /// All of one is in the other, which is longer.
    PartOf,
    OtherMix,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Related {
    /// What [`answer`] knows it by.
    pub key: String,
    pub facts: Facts,
    /// Every file with this song, the best first.
    pub files: Vec<Place>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelatedRow {
    pub kin: Kin,
    pub one: Related,
    pub other: Related,
    /// Percent of each that is in the other, and how well that fits.
    pub of_one: u8,
    pub of_other: u8,
    pub fit: u8,
    /// Whether the user was asked and has not answered yet.
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongRow {
    pub title: String,
    pub artist: String,
    /// The best first.
    pub versions: Vec<Version>,
    /// What all but the best take.
    pub extra_bytes: u64,
}

/// What a folder's songs are to the rest of the index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRow {
    pub volume_id: String,
    pub path: String,
    pub files: u64,
    pub bytes: u64,
    /// Songs, however many files each has in the folder.
    pub songs: u64,
    /// Elsewhere as good or better.
    pub covered: u64,
    /// Elsewhere, but only worse.
    pub worse: u64,
    /// Nowhere else.
    pub only_here: u64,
    /// The first of those that are not elsewhere as good.
    pub not_covered: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SongReport {
    pub rows: Vec<SongRow>,
    /// Cuts, other mixes and doubtful ones; the questions first.
    #[serde(default)]
    pub related: Vec<RelatedRow>,
    /// Folders with music, the largest first.
    pub folders: Vec<FolderRow>,
    /// Music files in the index that were looked at, and songs with more than one version.
    pub files: u64,
    pub songs: u64,
    pub extra_bytes: u64,
}

/// One in so many numbers is looked for in other songs.
const SAMPLED: u32 = 8;
/// Numbers two songs must have in common to be compared, and with how many each is at most.
const IN_COMMON: u32 = 3;
const COMPARED: usize = 100;
/// A number that more songs have is that of silence or a plain tone.
const CROWD: usize = 100;
/// Two files with other names of the version are asked about when they fit less than this.
const NO_DOUBT: f64 = 0.95;

/// Files of one title may be this far apart in length when they cannot be compared by ear.
const SAME_LENGTH_MS: u64 = 3000;
/// Those that can be listened to; of others only the tags are known.
const DECODED: &[&str] = &[
    "MP3",
    "MP2",
    "MP1",
    "AAC",
    "ALAC",
    "FLAC",
    "Vorbis",
    "PCM",
    "ADPCM",
    "PCM, 8 bits",
];

/// Rows kept.
const SONGS: usize = 50_000;
const FOLDERS: usize = 5_000;
const NAMED: usize = 100;

/// What the last scan's refresh found.
pub fn songs(db: &Db) -> Result<SongReport> {
    match stored::<SongReport>(db, NAME)? {
        Some(mut report) => {
            let given = answers(db)?;
            for row in report.related.iter_mut().filter(|r| r.open) {
                let (one, other) = (key_of(&row.one.key)?, key_of(&row.other.key)?);
                row.open = !given.contains_key(&(one.clone(), other.clone()))
                    && !given.contains_key(&(other, one));
            }
            Ok(report)
        }
        None => Ok(work_out(db, &|| false)?.unwrap_or_default()),
    }
}

/// Remember what the user says about two songs, by their [`Related::key`]. It is in the figures after
/// the next refresh, and in [`RelatedRow::open`] at once.
pub fn answer(db: &Db, one: &str, other: &str, same: Option<bool>) -> Result<()> {
    let (one, other) = (key_of(one)?, key_of(other)?);
    let (one, other) = if one < other {
        (one, other)
    } else {
        (other, one)
    };
    match same {
        Some(same) => db.conn.execute(
            "INSERT INTO song_answers (one, other, same, answered_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (one, other) DO UPDATE SET same = excluded.same,
                 answered_at = excluded.answered_at",
            params![one, other, same, crate::scan::now_secs()],
        )?,
        None => {
            let sql = "DELETE FROM song_answers WHERE one = ?1 AND other = ?2";
            db.conn.execute(sql, params![one, other])?
        }
    };
    crate::alike::outdated(&db.conn)
}

fn key_of(hex: &str) -> Result<Vec<u8>> {
    let byte = |i| {
        hex.get(i..i + 2)
            .and_then(|b| u8::from_str_radix(b, 16).ok())
    };
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(byte).collect();
    bytes
        .filter(|b| b.len() == 32)
        .ok_or_else(|| crate::error::refused("this is no song"))
}

/// Take over the answers given in another database, for the hub's combined one.
pub fn copy_answers(from: &Db, into: &mut Db) -> Result<()> {
    type Row = (Vec<u8>, Vec<u8>, bool, i64);
    let all = |db: &Db| -> Result<Vec<Row>> {
        let sql = "SELECT one, other, same, answered_at FROM song_answers ORDER BY one, other";
        let mut stmt = db.conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let given = all(from)?;
    if given == all(into)? {
        return Ok(());
    }
    let tx = into.conn.transaction()?;
    tx.execute("DELETE FROM song_answers", [])?;
    for (one, other, same, at) in given {
        tx.execute(
            "INSERT INTO song_answers (one, other, same, answered_at) VALUES (?1, ?2, ?3, ?4)",
            params![one, other, same, at],
        )?;
    }
    crate::alike::outdated(&tx)?;
    Ok(tx.commit()?)
}

/// Two contents, and whether they are the same song.
type Answers = HashMap<(Vec<u8>, Vec<u8>), bool>;

fn answers(db: &Db) -> Result<Answers> {
    let mut stmt = db
        .conn
        .prepare("SELECT one, other, same FROM song_answers")?;
    let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `None` when stopped.
pub(crate) fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Option<SongReport>> {
    let all: Vec<Known<Facts>> = known(&db.conn, "music", false)?;
    let print = |i: usize| -> Result<Vec<u32>> {
        let sql = "SELECT print FROM looks WHERE content_hash = ?1";
        let mut stmt = db.conn.prepare_cached(sql)?;
        let print = stmt.query_row([&all[i].hash], |r| Ok(print_from(r.get_ref(0)?.as_blob()?)));
        Ok(print.optional()?.unwrap_or_default())
    };
    let alike = |a: usize, b: usize| {
        let (one, other) = (&all[a].hash, &all[b].hash);
        let sql = "SELECT first, second, fit FROM song_pairs WHERE one = ?1 AND other = ?2";
        let mut stmt = db.conn.prepare_cached(sql)?;
        let known = stmt.query_row([one, other], |r| {
            Ok(Likeness {
                first: r.get(0)?,
                second: r.get(1)?,
                fit: r.get(2)?,
            })
        });
        if let Some(known) = known.optional()? {
            return Ok(known);
        }
        let new = compare(&print(a)?, &print(b)?);
        let sql = "INSERT INTO song_pairs (one, other, first, second, fit)
                   VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (one, other) DO NOTHING";
        let mut stmt = db.conn.prepare_cached(sql)?;
        stmt.execute(params![one, other, new.first, new.second, new.fit])?;
        Ok(new)
    };
    // Kept in one go, also when stopped: what was compared need not be again.
    let tx = db.conn.unchecked_transaction()?;
    let found = group(&all, &print, &alike, &answers(db)?, stopped)?;
    tx.commit()?;
    let Some((groups, related)) = found else {
        return Ok(None);
    };
    let mut report = SongReport {
        files: all.iter().map(|k| k.files.len() as u64).sum(),
        related,
        ..SongReport::default()
    };
    let mut folders = Folders::default();
    for group in &groups {
        if stopped() {
            return Ok(None);
        }
        folders.add(&all, group);
        if group.len() < 2 && all[group[0]].files.len() < 2 {
            continue;
        }
        let row = song(&all, group);
        report.songs += 1;
        report.extra_bytes += row.extra_bytes;
        report.rows.push(row);
    }
    report
        .rows
        .sort_by_key(|r| std::cmp::Reverse(r.extra_bytes));
    report.rows.truncate(SONGS);
    report.related.truncate(SONGS);
    report.folders = folders.rows();
    Ok(Some(report))
}

type Grouped = (Vec<Vec<usize>>, Vec<RelatedRow>);
type Print<'a> = dyn Fn(usize) -> Result<Vec<u32>> + 'a;
type Alike<'a> = dyn Fn(usize, usize) -> Result<Likeness> + 'a;

/// Which songs may be the same: pairs that share some numbers of their fingerprints.
fn candidates(
    count: usize,
    print: &Print<'_>,
    stopped: &dyn Fn() -> bool,
) -> Result<Option<Vec<(usize, usize)>>> {
    // Which are sampled goes by the number, so that two songs sample the same ones.
    let of = |n: &u32| n.wrapping_mul(0x9E37_79B1) >> 8 & 0xFFFF < 0x1_0000 / SAMPLED;
    let mut numbers: Vec<(u32, u32)> = Vec::new();
    for i in 0..count {
        if stopped() {
            return Ok(None);
        }
        let mut sampled: Vec<u32> = print(i)?.into_iter().filter(of).collect();
        sampled.sort_unstable();
        sampled.dedup();
        numbers.extend(sampled.into_iter().map(|n| (n, i as u32)));
    }
    numbers.sort_unstable();
    let mut by_song: Vec<Vec<(u32, u32)>> = vec![Vec::new(); count];
    // Runs of one number: where each begins and ends, told to all songs in it.
    let mut from = 0;
    while from < numbers.len() {
        let run = numbers[from..].partition_point(|n| n.0 == numbers[from].0);
        if (2..=CROWD).contains(&run) {
            for (_, song) in &numbers[from..from + run] {
                by_song[*song as usize].push((from as u32, run as u32));
            }
        }
        from += run;
    }
    let mut out = Vec::new();
    for (i, runs) in by_song.into_iter().enumerate() {
        let mut together: HashMap<u32, u32> = HashMap::new();
        for (from, run) in runs {
            let songs = &numbers[from as usize..(from + run) as usize];
            for (_, other) in songs.iter().filter(|(_, o)| *o as usize > i) {
                *together.entry(*other).or_default() += 1;
            }
        }
        let mut others: Vec<(u32, u32)> = together.into_iter().map(|(o, n)| (n, o)).collect();
        others.retain(|(n, _)| *n >= IN_COMMON);
        others.sort_unstable_by(|a, b| b.cmp(a));
        others.truncate(COMPARED);
        out.extend(others.into_iter().map(|(_, other)| (i, other as usize)));
    }
    Ok(Some(out))
}

/// Groups in which some must not come together, since the user said so.
struct Judged {
    groups: Groups,
    apart: Vec<(usize, usize)>,
}

impl Judged {
    fn told_apart(&mut self, a: usize, b: usize) -> bool {
        let (a, b) = (self.groups.of(a), self.groups.of(b));
        let groups = &mut self.groups;
        self.apart.iter().any(|(x, y)| {
            let (x, y) = (groups.of(*x), groups.of(*y));
            (x, y) == (a, b) || (y, x) == (a, b)
        })
    }

    fn join(&mut self, a: usize, b: usize) {
        if !self.told_apart(a, b) {
            self.groups.join(a, b);
        }
    }
}

fn group(
    all: &[Known<Facts>],
    print: &Print<'_>,
    alike: &Alike<'_>,
    answers: &Answers,
    stopped: &dyn Fn() -> bool,
) -> Result<Option<Grouped>> {
    let by_hash: HashMap<&[u8], usize> = all
        .iter()
        .enumerate()
        .map(|(i, k)| (&k.hash[..], i))
        .collect();
    let mut given: HashMap<(usize, usize), bool> = HashMap::new();
    for ((one, other), same) in answers {
        if let (Some(a), Some(b)) = (by_hash.get(&one[..]), by_hash.get(&other[..])) {
            given.insert((*a.min(b), *a.max(b)), *same);
        }
    }
    let mut judged = Judged {
        groups: Groups::new(all.len()),
        apart: given
            .iter()
            .filter(|(_, same)| !**same)
            .map(|(pair, _)| *pair)
            .collect(),
    };
    for ((a, b), _) in given.iter().filter(|(_, same)| **same) {
        judged.groups.join(*a, *b);
    }
    let mut sounds: HashMap<&str, usize> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        if let Some(sound) = &k.facts.sound {
            judged.join(*sounds.entry(sound).or_insert(i), i);
        }
    }
    let Some(mut candidates) = candidates(all.len(), print, stopped)? else {
        return Ok(None);
    };
    // Mixes with little in common but the voice are found by what they are called.
    candidates.extend(namesakes(all));
    candidates.sort_unstable();
    candidates.dedup();
    let mut found: Vec<(usize, usize, Likeness)> = Vec::new();
    for (a, b) in candidates {
        if stopped() {
            return Ok(None);
        }
        // With the same sound there is nothing to find out.
        if all[a].facts.sound.is_some() && all[a].facts.sound == all[b].facts.sound {
            continue;
        }
        let likeness = alike(a, b)?;
        if likeness.verdict() != Verdict::Different {
            found.push((a, b, likeness));
        }
    }
    // What fits best comes first, so that an answer about two parts others from the right one.
    found.sort_by(|x, y| {
        y.2.fit
            .total_cmp(&x.2.fit)
            .then((x.0, x.1).cmp(&(y.0, y.1)))
    });
    for (a, b, _) in found.iter().filter(|f| f.2.verdict() == Verdict::Same) {
        judged.join(*a, *b);
    }
    for (a, b) in unheard(all) {
        judged.join(a, b);
    }
    let related = related(all, &found, &mut judged, &given);
    let groups = judged.groups.all();
    Ok(Some((
        groups.into_iter().filter(|g| !g.is_empty()).collect(),
        related,
    )))
}

/// Pairs with one artist and one title, whatever versions they are.
fn namesakes(all: &[Known<Facts>]) -> Vec<(usize, usize)> {
    let mut titles: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        let (title, artist) = k.facts.names();
        let bare = k.facts.title.as_deref().map_or("", |t| {
            let end = t.find(['(', '[']).filter(|at| *at > 0);
            let t = &t[..end.unwrap_or(t.len())];
            t.split_once(" - ").map_or(t, |(name, _)| name)
        });
        let bare = Facts {
            title: Some(bare.to_string()),
            ..Facts::default()
        }
        .names()
        .0;
        if !title.is_empty() && !bare.is_empty() && !artist.is_empty() {
            titles.entry((bare, artist)).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    for songs in titles.into_values().filter(|s| s.len() <= CROWD) {
        for (n, a) in songs.iter().enumerate() {
            out.extend(songs[n + 1..].iter().map(|b| (*a, *b)));
        }
    }
    out
}

/// Pairs of which one cannot be decoded, by title, artist, version and length.
fn unheard(all: &[Known<Facts>]) -> Vec<(usize, usize)> {
    let mut titles: BTreeMap<(String, String, String), Vec<usize>> = BTreeMap::new();
    for (i, k) in all.iter().enumerate() {
        let (title, artist) = k.facts.names();
        if !title.is_empty() && !artist.is_empty() {
            titles
                .entry((title, artist, version(k)))
                .or_default()
                .push(i);
        }
    }
    let deaf = |i: usize| !DECODED.contains(&all[i].facts.codec.as_str());
    let mut out = Vec::new();
    for songs in titles.into_values().filter(|s| s.len() <= CROWD) {
        for (n, a) in songs.iter().enumerate() {
            for b in &songs[n + 1..] {
                let long = |i: usize| all[i].facts.duration_ms;
                let near = long(*a).abs_diff(long(*b)) <= SAME_LENGTH_MS;
                if (deaf(*a) || deaf(*b)) && near && long(*a) > 0 {
                    out.push((*a, *b));
                }
            }
        }
    }
    out
}

/// The version a file says it is, to compare.
fn version(k: &Known<Facts>) -> String {
    plain(&k.facts.version(&k.files[0].path).unwrap_or_default())
}

fn related(
    all: &[Known<Facts>],
    found: &[(usize, usize, Likeness)],
    judged: &mut Judged,
    given: &HashMap<(usize, usize), bool>,
) -> Vec<RelatedRow> {
    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..all.len() {
        members.entry(judged.groups.of(i)).or_default().push(i);
    }
    let mut seen: HashSet<(usize, usize, String, String)> = HashSet::new();
    let mut out = Vec::new();
    for (a, b, likeness) in found {
        let (ga, gb) = (judged.groups.of(*a), judged.groups.of(*b));
        let answered = given.contains_key(&(*a.min(b), *a.max(b)));
        let (va, vb) = (version(&all[*a]), version(&all[*b]));
        let kin = match likeness.verdict() {
            Verdict::Different => continue,
            Verdict::Same if ga == gb => {
                if va == vb || likeness.fit >= NO_DOUBT || answered {
                    continue;
                }
                Kin::OtherName
            }
            // The user said that they are not the same.
            Verdict::Same => Kin::OtherMix,
            _ if ga == gb => continue,
            Verdict::PartOf => Kin::PartOf,
            Verdict::Unsure if !judged.told_apart(*a, *b) => Kin::Unsure,
            Verdict::Unsure | Verdict::OtherMix => Kin::OtherMix,
        };
        // Once for each two groups, by those that fit best.
        let names = match kin {
            Kin::OtherName => (va.clone().min(vb.clone()), va.max(vb)),
            _ => Default::default(),
        };
        if !seen.insert((ga.min(gb), ga.max(gb), names.0, names.1)) {
            continue;
        }
        let side = |i: usize, group: usize| {
            let mut same = match kin {
                Kin::OtherName => vec![i],
                _ => members[&group].clone(),
            };
            same.sort_by_key(|n| (*n != i, std::cmp::Reverse(all[*n].facts.quality())));
            Related {
                key: crate::hash::hex(&all[i].hash),
                facts: all[i].facts.clone(),
                files: same.iter().flat_map(|n| all[*n].files.clone()).collect(),
            }
        };
        out.push(RelatedRow {
            kin,
            one: side(*a, ga),
            other: side(*b, gb),
            of_one: likeness.first,
            of_other: likeness.second,
            fit: (likeness.fit * 100.0) as u8,
            open: matches!(kin, Kin::Unsure | Kin::OtherName),
        });
    }
    out.sort_by_key(|r| {
        (
            r.kin,
            r.one.facts.names().1,
            r.one.facts.names().0,
            std::cmp::Reverse(r.fit),
        )
    });
    out
}

/// What a file in a folder that is sorted out is to the folders it is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Finding {
    /// There in better quality.
    Better,
    AsGood,
    /// Not there, but a better or the same one is in the folders that are sorted out.
    TwiceHere,
    /// There, but only in worse quality.
    Worse,
    /// It may be there: a question that is not answered.
    Unsure,
    /// Only another version of it is there.
    OtherVersion,
    Nowhere,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortedRow {
    pub file: Place,
    pub facts: Facts,
    pub finding: Finding,
    /// The best file there that says so.
    pub other: Option<(Place, Facts)>,
}

/// A folder on a volume.
pub type Folder = (String, String);

/// The folder of the index that is at a path now.
pub fn folder_at(db: &Db, path: &std::path::Path) -> Result<Folder> {
    let missing = |why: String| crate::error::not_found(format!("{}: {why}", path.display()));
    let real = crate::platform::canonical(path).map_err(|e| missing(e.to_string()))?;
    let volume = crate::platform::volume_info(&real)?;
    let stored = volume.relative(&real);
    // By the ID the volume was scanned under, which the user may have chosen.
    let sql = "SELECT d.volume_id FROM dirs d JOIN volumes v ON v.volume_id = d.volume_id
               WHERE d.path = ?1 AND (v.detected_id = ?2 OR (v.detected_id IS NULL AND ?2 IS NULL))";
    let id = db
        .conn
        .query_row(sql, params![stored, volume.volume_id], |r| r.get(0));
    let id = id
        .optional()?
        .ok_or_else(|| missing("not in the index".into()))?;
    Ok((id, stored))
}

fn within(folders: &[Folder], file: &Place) -> bool {
    folders.iter().any(|(volume, path)| {
        let below = || file.path.strip_prefix(path.as_str());
        *volume == file.volume_id
            && (path.is_empty() || below().is_some_and(|r| r.starts_with('/')))
    })
}

/// Go through all music in some folders: is it in the others, and is it as good there? With no
/// other folders it is compared with everything outside them.
pub fn sort_out(db: &Db, messy: &[Folder], tidy: &[Folder]) -> Result<Vec<SortedRow>> {
    let report = songs(db)?;
    let all: Vec<Known<Facts>> = known(&db.conn, "music", false)?;
    Ok(sorted(&report, &all, messy, tidy))
}

fn sorted(
    report: &SongReport,
    all: &[Known<Facts>],
    messy: &[Folder],
    tidy: &[Folder],
) -> Vec<SortedRow> {
    let is_messy = |f: &Place| within(messy, f);
    let is_tidy = |f: &Place| !is_messy(f) && (tidy.is_empty() || within(tidy, f));
    let mut groups: HashMap<&Place, &SongRow> = HashMap::new();
    for row in &report.rows {
        groups.extend(row.versions.iter().map(|v| (&v.file, row)));
    }
    // Of every file, the songs that have something to do with it and are in the tidy folders.
    let mut kin: HashMap<&Place, (Kin, &Related, &Place)> = HashMap::new();
    for row in report.related.iter().filter(|r| r.kin != Kin::OtherName) {
        let how = if row.kin == Kin::Unsure && !row.open {
            Kin::OtherMix
        } else {
            row.kin
        };
        for (one, other) in [(&row.one, &row.other), (&row.other, &row.one)] {
            let Some(there) = other.files.iter().find(|f| is_tidy(f)) else {
                continue;
            };
            for file in &one.files {
                let known = kin.entry(file).or_insert((how, other, there));
                if how < known.0 {
                    *known = (how, other, there);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (k, file) in all.iter().flat_map(|k| k.files.iter().map(move |f| (k, f))) {
        if !is_messy(file) {
            continue;
        }
        let versions = groups.get(file).map_or(&[][..], |g| &g.versions);
        let better = versions.iter().find(|v| is_tidy(&v.file));
        // They are sorted, so what comes before this file is as good or better.
        let mut before = versions.iter().take_while(|v| v.file != *file);
        let of = |v: &Version| Some((v.file.clone(), v.facts.clone()));
        let (finding, other) = if let Some(v) = better {
            let finding = match (v.facts.as_good_as(&k.facts), k.facts.as_good_as(&v.facts)) {
                (true, true) => Finding::AsGood,
                (true, false) => Finding::Better,
                _ => Finding::Worse,
            };
            (finding, of(v))
        } else if let Some(v) = before.find(|v| is_messy(&v.file)) {
            (Finding::TwiceHere, of(v))
        } else if let Some((how, other, place)) = kin.get(file) {
            let finding = match how {
                Kin::Unsure => Finding::Unsure,
                _ => Finding::OtherVersion,
            };
            (finding, Some(((*place).clone(), other.facts.clone())))
        } else {
            (Finding::Nowhere, None)
        };
        out.push(SortedRow {
            file: file.clone(),
            facts: k.facts.clone(),
            finding,
            other,
        });
    }
    out.sort_by(|a, b| (a.finding, &a.file.path).cmp(&(b.finding, &b.file.path)));
    out
}

fn name_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The title and artist most files of the song give.
fn called(all: &[Known<Facts>], group: &[usize]) -> (String, String) {
    let most = |of: &dyn Fn(&Facts) -> Option<String>| {
        let mut votes: BTreeMap<String, usize> = BTreeMap::new();
        for i in group {
            if let Some(name) = of(&all[*i].facts).filter(|n| !n.trim().is_empty()) {
                *votes.entry(name).or_default() += all[*i].files.len();
            }
        }
        votes
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(name, _)| name)
    };
    let title = most(&|f| f.title.clone());
    let title = title.unwrap_or_else(|| name_of(&all[group[0]].files[0].path).to_string());
    (title, most(&|f| f.artist.clone()).unwrap_or_default())
}

fn song(all: &[Known<Facts>], group: &[usize]) -> SongRow {
    let mut order = group.to_vec();
    order.sort_by_key(|i| std::cmp::Reverse(all[*i].facts.quality()));
    let best = &all[order[0]];
    let mut versions = Vec::new();
    let mut sounds: HashSet<&String> = HashSet::new();
    for i in order.iter() {
        let k = &all[*i];
        let known = k.facts.sound.as_ref().is_some_and(|s| !sounds.insert(s));
        for file in &k.files {
            let relation = if versions.is_empty() {
                Relation::Best
            } else if std::ptr::eq(k, best) {
                Relation::Copy
            } else if known {
                Relation::SameSound
            } else if [k, best]
                .iter()
                .any(|k| !DECODED.contains(&k.facts.codec.as_str()))
            {
                Relation::SameTitle
            } else {
                Relation::SameRecording
            };
            versions.push(Version {
                file: file.clone(),
                facts: k.facts.clone(),
                relation,
            });
        }
    }
    let (title, artist) = called(all, group);
    SongRow {
        title,
        artist,
        extra_bytes: versions[1..].iter().map(|v| v.file.bytes).sum(),
        versions,
    }
}

#[derive(Default)]
struct Folders(HashMap<(String, String), FolderRow>);

impl Folders {
    fn add(&mut self, all: &[Known<Facts>], group: &[usize]) {
        let files: Vec<(&Place, &Facts)> = group
            .iter()
            .flat_map(|i| all[*i].files.iter().map(|f| (f, &all[*i].facts)))
            .collect();
        // Every folder one of them is in, at any depth.
        let mut inside: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
        for (n, (file, _)) in files.iter().enumerate() {
            let mut path = file.path.as_str();
            while let Some((folder, _)) = path.rsplit_once('/') {
                inside.entry((&file.volume_id, folder)).or_default().push(n);
                path = folder;
            }
        }
        for ((volume, folder), here) in inside {
            let row = self.0.entry((volume.to_string(), folder.to_string()));
            let row = row.or_insert_with(|| FolderRow {
                volume_id: volume.to_string(),
                path: folder.to_string(),
                ..FolderRow::default()
            });
            row.files += here.len() as u64;
            row.bytes += here.iter().map(|n| files[*n].0.bytes).sum::<u64>();
            row.songs += 1;
            let best = here.iter().map(|n| files[*n].1).max_by_key(|f| f.quality());
            let best = best.expect("a folder is listed for a file in it");
            let mut others = (0..files.len()).filter(|n| !here.contains(n)).peekable();
            if others.peek().is_none() {
                row.only_here += 1;
            } else if others.any(|n| files[n].1.as_good_as(best)) {
                row.covered += 1;
                continue;
            } else {
                row.worse += 1;
            }
            if row.not_covered.len() < NAMED {
                let path = &files[here[0]].0.path;
                let below = path.strip_prefix(folder).unwrap_or(path);
                row.not_covered
                    .push(below.trim_start_matches('/').to_string());
            }
        }
    }

    fn rows(self) -> Vec<FolderRow> {
        let mut rows: Vec<FolderRow> = self.0.into_values().collect();
        rows.sort_by(|a, b| {
            let key = |r: &FolderRow| (std::cmp::Reverse(r.songs), r.path.len());
            key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
        });
        // A folder that has nothing but another one would say the same twice.
        let mut seen: HashSet<(String, u64, u64)> = HashSet::new();
        let mut kept = Vec::new();
        for row in rows.into_iter().rev() {
            if seen.insert((row.volume_id.clone(), row.files, row.bytes)) {
                kept.push(row);
            }
        }
        kept.reverse();
        kept.truncate(FOLDERS);
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::compare::tests::{near, noise};

    fn file(path: &str, kbps: u32, lossless: bool, sound: &str, print: Vec<u32>) -> Known<Facts> {
        let mut hash = sound.repeat(32).into_bytes();
        hash[..path.len().min(31)].copy_from_slice(&path.as_bytes()[..path.len().min(31)]);
        Known {
            hash,
            facts: Facts {
                title: Some("Rag".into()),
                codec: "MP3".into(),
                kbps,
                lossless,
                sound: Some(sound.into()),
                ..Facts::default()
            },
            print,
            files: vec![Place {
                volume_id: "v".into(),
                path: path.into(),
                bytes: kbps as u64,
                changed_at: None,
            }],
        }
    }

    fn work(all: &[Known<Facts>], answers: &[(usize, usize, bool)]) -> SongReport {
        let answers = answers
            .iter()
            .map(|(a, b, same)| ((all[*a].hash.clone(), all[*b].hash.clone()), *same));
        let print = |i: usize| Ok(all[i].print.clone());
        let alike = |a: usize, b: usize| Ok(compare(&all[a].print, &all[b].print));
        let found = group(all, &print, &alike, &answers.collect(), &|| false).unwrap();
        let (groups, related) = found.unwrap();
        let mut folders = Folders::default();
        groups.iter().for_each(|g| folders.add(all, g));
        let several = groups.iter().filter(|g| g.len() > 1);
        SongReport {
            rows: several.map(|g| song(all, g)).collect(),
            related,
            folders: folders.rows(),
            ..SongReport::default()
        }
    }

    fn collection() -> Vec<Known<Facts>> {
        let (a, b, c) = (noise(900, 3), noise(900, 5), noise(900, 8));
        vec![
            file("music/A/a.flac", 900, true, "1", a.clone()),
            file("misc/a.mp3", 128, false, "2", near(&a, 1)),
            file("misc/a retagged.mp3", 128, false, "2", near(&a, 1)),
            file("misc/b.mp3", 320, false, "3", b.clone()),
            file("music/B/b.mp3", 96, false, "4", near(&b, 1)),
            file("misc/c.mp3", 192, false, "5", c.clone()),
            file("misc/c again.mp3", 128, false, "6", near(&c, 1)),
            // Doubtful, and a cut of it.
            file("misc/a maybe.mp3", 128, false, "7", near(&a, 0x003F_0000)),
            file("misc/b cut.mp3", 128, false, "8", b[..450].to_vec()),
        ]
    }

    // M7: "misc" against the rest: as good elsewhere, only worse elsewhere, nowhere else.
    #[test]
    fn a_music_folder_is_compared_with_everything_outside_it() {
        let report = work(&collection()[..6], &[]);
        assert_eq!(report.rows.len(), 2);
        let row = report.rows.iter().find(|r| r.versions.len() == 3).unwrap();
        let relations: Vec<_> = row.versions.iter().map(|v| v.relation).collect();
        use Relation::*;
        assert_eq!(relations, [Best, SameRecording, SameSound]);
        assert!(row.versions[0].facts.lossless && row.extra_bytes == 256);
        let rows = &report.folders;
        let misc = rows.iter().find(|r| r.path == "misc").unwrap();
        let counts = (
            misc.files,
            misc.songs,
            misc.covered,
            misc.worse,
            misc.only_here,
        );
        assert_eq!(counts, (4, 3, 1, 1, 1));
        assert_eq!(misc.not_covered, ["b.mp3", "c.mp3"]);
        let music = rows.iter().find(|r| r.path == "music").unwrap();
        assert_eq!((music.covered, music.worse, music.only_here), (1, 1, 0));
    }

    // M7: a folder that is sorted out says of every file whether the tidy ones have it.
    #[test]
    fn every_file_of_a_messy_folder_is_looked_for_in_the_tidy_ones() {
        let all = collection();
        let of = |answers: &[(usize, usize, bool)], tidy: &str| -> BTreeMap<String, Finding> {
            let folder = |path: &str| vec![("v".to_string(), path.to_string())];
            let rows = sorted(&work(&all, answers), &all, &folder("misc"), &folder(tidy));
            let name = |p: &Place| name_of(&p.path).to_string();
            rows.iter().map(|r| (name(&r.file), r.finding)).collect()
        };
        let found = of(&[], "music");
        use Finding::*;
        let want = [
            ("a", Better),
            ("a maybe", Unsure),
            ("a retagged", Better),
            ("b", Worse),
            ("b cut", OtherVersion),
            ("c", Nowhere),
            ("c again", TwiceHere),
        ];
        let want = want.map(|(n, f)| (n.to_string(), f));
        assert_eq!(found, BTreeMap::from(want));
        // The user's word settles it, either way.
        assert_eq!(of(&[(0, 7, true)], "music")["a maybe"], Better);
        assert_eq!(of(&[(0, 7, false)], "music")["a maybe"], OtherVersion);
        // Even against what sounds the same; the copy with other tags stays with the first.
        let apart = of(&[(0, 1, false)], "music");
        assert_eq!((apart["a"], apart["a retagged"]), (OtherVersion, TwiceHere));
        // Only one of the tidy folders is asked for.
        assert_eq!(of(&[], "music/A")["b"], Nowhere);
    }

    #[test]
    fn the_version_is_read_from_the_title_or_the_name() {
        let mix = |t: &str| mix_in(t).unwrap_or_default();
        assert_eq!(mix("Go West (Farley & Heller mix)"), "Farley & Heller mix");
        assert_eq!(mix("Erste Liebe [live in Bonn]"), "live in Bonn");
        assert_eq!(mix("Song - Radio Edit"), "Radio Edit");
        for none in [
            "Go West (2023 Remaster)",
            "Deliver Me",
            "Alive (album version)",
            "A (B)",
        ] {
            assert_eq!(mix_in(none), None, "{none}");
        }
        assert_eq!(plain("Club Mix, 2003"), plain("club mix"));
        let facts = Facts::default();
        let named = facts.version("x/03 - Go West (Dub).mp3");
        assert_eq!(named.as_deref(), Some("Dub"));
    }
}
