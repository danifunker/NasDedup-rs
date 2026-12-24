//! The same song in several files: another format, another quality, other tags.
//!
//! Two files hold the same song when
//! - their **sound** is the same byte for byte and only what is written around it differs, such
//!   as tags and cover; or
//! - they **sound the same**: their fingerprints (Chromaprint, of the first minute and a half)
//!   agree in more than [`ALIKE`] of their bits where they overlap. That holds across
//!   formats, bitrates and encoders. Another recording of the song, a live version, does
//!   not agree and is another song here.
//! - Of a file that cannot be decoded, such as Opus, only title, artist and length are
//!   compared, and it is said so.
//!
//! Comparing every pair would take for ever. A fingerprint is some hundred numbers, of which
//! many stay exactly the same in another format, so songs that share a few of these
//! numbers are compared and no others.
//!
//! Which version is **best** goes by the format first (one without loss), then by bitrate, with
//! what each codec makes of it. A file that was made from a poor one and saved without loss
//! passes for good; nothing here can tell.
//!
//! [`FolderRow`] answers whether a folder has anything the rest of the index does not: for
//! each folder with music, how many of its songs are elsewhere too, as good or not.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::alike::{known, stored, Groups, Known, Place};
use crate::db::Db;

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
    /// Folders with music, the largest first.
    pub folders: Vec<FolderRow>,
    /// Music files in the index that were looked at, and songs with more than one version.
    pub files: u64,
    pub songs: u64,
    pub extra_bytes: u64,
}

/// Bits of a fingerprint that agree by chance: a half. Different songs stay below 0.65.
const ALIKE: f64 = 0.80;

/// Numbers a fingerprint has for one second, and how many two must overlap by.
const LEAST_OVERLAP: usize = 160;

/// One in so many numbers is looked for in other songs.
const SAMPLED: u32 = 6;
/// Numbers two songs must have in common to be compared.
const IN_COMMON: u32 = 2;
/// A number that more songs have is that of silence or a plain tone.
const CROWD: usize = 60;

/// Files of one title may be this far apart in length when they cannot be compared by ear.
const SAME_LENGTH_MS: u64 = 3000;

/// Rows kept.
const SONGS: usize = 20_000;
const FOLDERS: usize = 5_000;
const NAMED: usize = 100;

/// What the last scan's refresh found.
pub fn songs(db: &Db) -> Result<SongReport> {
    match stored(db, NAME)? {
        Some(report) => Ok(report),
        None => Ok(work_out(db, &|| false)?.unwrap_or_default()),
    }
}

/// How much of two fingerprints agrees, at the place where they fit best.
pub fn agreement(a: &[u32], b: &[u32]) -> f64 {
    // Encoders put some silence in front, and tracks were cut by hand.
    const FAR: isize = 160;
    let mut votes: BTreeMap<isize, u32> = BTreeMap::new();
    let mut places: HashMap<u32, Vec<usize>> = HashMap::new();
    for (j, n) in b.iter().enumerate() {
        places.entry(n >> 14).or_default().push(j);
    }
    for (i, n) in a.iter().enumerate() {
        for j in places.get(&(n >> 14)).into_iter().flatten() {
            let off = *j as isize - i as isize;
            if off.abs() <= FAR {
                *votes.entry(off).or_default() += 1;
            }
        }
    }
    let mut best: Vec<(u32, isize)> = votes.into_iter().map(|(off, n)| (n, off)).collect();
    best.sort_unstable_by(|a, b| b.cmp(a));
    let at = |off: isize| {
        let (skip_a, skip_b) = ((-off).max(0) as usize, off.max(0) as usize);
        let pairs = a.iter().skip(skip_a).zip(b.iter().skip(skip_b));
        let (mut n, mut same) = (0u64, 0u64);
        for (x, y) in pairs {
            n += 1;
            same += (x ^ y).count_zeros() as u64;
        }
        let enough = LEAST_OVERLAP.min(a.len().min(b.len()));
        if n == 0 || (n as usize) < enough {
            0.0
        } else {
            same as f64 / (n * 32) as f64
        }
    };
    best.iter()
        .take(3)
        .map(|(_, off)| at(*off))
        .fold(0.0, f64::max)
}

/// `None` when stopped.
pub(crate) fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Option<SongReport>> {
    let all: Vec<Known<Facts>> = known(&db.conn, "music")?;
    let Some(groups) = group(&all, stopped) else {
        return Ok(None);
    };
    let mut report = SongReport {
        files: all.iter().map(|k| k.files.len() as u64).sum(),
        ..SongReport::default()
    };
    let mut folders = Folders::default();
    for group in &groups {
        if stopped() {
            return Ok(None);
        }
        folders.add(&all, group);
        if group.len() < 2 {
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
    report.folders = folders.rows();
    Ok(Some(report))
}

fn group(all: &[Known<Facts>], stopped: &dyn Fn() -> bool) -> Option<Vec<Vec<usize>>> {
    let mut groups = Groups::new(all.len());
    let mut sounds: HashMap<&str, usize> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        if let Some(sound) = &k.facts.sound {
            let first = *sounds.entry(sound).or_insert(i);
            groups.join(first, i);
        }
    }
    let mut titles: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        titles.entry(k.facts.names()).or_default().push(i);
    }
    titles.remove(&(String::new(), String::new()));
    for (names, songs) in titles {
        if names.0.is_empty() || names.1.is_empty() || songs.len() > CROWD {
            continue;
        }
        for (n, a) in songs.iter().enumerate() {
            for b in &songs[n + 1..] {
                let unheard = all[*a].print.is_empty() || all[*b].print.is_empty();
                let apart = all[*a]
                    .facts
                    .duration_ms
                    .abs_diff(all[*b].facts.duration_ms);
                if unheard && apart <= SAME_LENGTH_MS {
                    groups.join(*a, *b);
                }
            }
        }
    }
    let mut numbers: HashMap<u32, Vec<u32>> = HashMap::new();
    for (i, k) in all.iter().enumerate() {
        // Which are sampled goes by the number, so that two songs sample the same ones.
        let of = |n: &&u32| n.wrapping_mul(0x9E37_79B1) >> 8 & 0xFFFF < 0x1_0000 / SAMPLED;
        let sampled: HashSet<u32> = k.print.iter().filter(of).copied().collect();
        for n in sampled {
            numbers.entry(n).or_default().push(i as u32);
        }
    }
    let mut together: HashMap<(u32, u32), u32> = HashMap::new();
    for songs in numbers.into_values() {
        if songs.len() > CROWD {
            continue;
        }
        if stopped() {
            return None;
        }
        for (n, a) in songs.iter().enumerate() {
            for b in &songs[n + 1..] {
                *together.entry((*a, *b)).or_default() += 1;
            }
        }
    }
    for ((a, b), n) in together {
        let (a, b) = (a as usize, b as usize);
        if n < IN_COMMON || groups.of(a) == groups.of(b) {
            continue;
        }
        if stopped() {
            return None;
        }
        if agreement(&all[a].print, &all[b].print) >= ALIKE {
            groups.join(a, b);
        }
    }
    Some(groups.all().into_iter().filter(|g| !g.is_empty()).collect())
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
            } else if k.print.is_empty() || best.print.is_empty() {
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

    fn noise(len: usize, mut seed: u32) -> Vec<u32> {
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        (0..len).map(|_| next()).collect()
    }

    #[test]
    fn fingerprints_agree_wherever_they_begin() {
        let song = noise(700, 7);
        assert_eq!(agreement(&song, &song), 1.0);
        // A second of silence in front, and three bits of each number other than before.
        let mut other = noise(9, 1);
        let changed = song.iter().enumerate();
        other.extend(changed.map(|(i, n)| if i % 4 == 0 { *n } else { n ^ 0b1011 }));
        assert!(agreement(&song, &other) > 0.9);
        assert!(agreement(&other, &song) > 0.9);
        assert!(agreement(&song, &noise(700, 99)) < 0.65);
        // Too little in common to say anything.
        assert!(agreement(&song, &song[560..]) < 0.65);
        assert_eq!(agreement(&[], &song), 0.0);
    }

    fn file(path: &str, kbps: u32, lossless: bool, sound: &str, print: Vec<u32>) -> Known<Facts> {
        Known {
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

    // M7: "misc" against the rest: as good elsewhere, only worse elsewhere, nowhere else.
    #[test]
    fn a_music_folder_is_compared_with_everything_outside_it() {
        let (a, b, c) = (noise(700, 3), noise(700, 5), noise(700, 8));
        let near = |n: &[u32]| n.iter().map(|n| n ^ (n % 5 / 4)).collect::<Vec<_>>();
        let all = [
            file("music/A/a.flac", 900, true, "1", a.clone()),
            file("misc/a.mp3", 128, false, "2", near(&a)),
            file("misc/a retagged.mp3", 128, false, "2", near(&a)),
            file("misc/b.mp3", 320, false, "3", b.clone()),
            file("music/B/b.mp3", 96, false, "4", near(&b)),
            file("misc/c.mp3", 192, false, "5", c),
        ];
        let mut groups = group(&all, &|| false).unwrap();
        groups.sort_by_key(|g| g[0]);
        assert_eq!(groups, [vec![0, 1, 2], vec![3, 4], vec![5]]);
        let row = song(&all, &groups[0]);
        let relations: Vec<_> = row.versions.iter().map(|v| v.relation).collect();
        use Relation::*;
        assert_eq!(relations, [Best, SameRecording, SameSound]);
        assert!(row.versions[0].facts.lossless && row.extra_bytes == 256);

        let mut folders = Folders::default();
        groups.iter().for_each(|g| folders.add(&all, g));
        let rows = folders.rows();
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
}
