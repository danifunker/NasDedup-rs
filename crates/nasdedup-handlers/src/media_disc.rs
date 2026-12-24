//! The films on a DVD or Blu-ray disc, one look for the disc with a title for each
//! (`nasdedup_core::videos::DiscTitle`), so that each is found again in an extracted file.
//!
//! While the disc's files are read for their hashes, the pictures in them are counted
//! (`media_stream.rs`). What is a title is said in small files: on a DVD the sectors
//! that are played one after the other (`VTS_01_0.IFO`), on a Blu-ray disc, and on what
//! camcorders write (AVCHD), which clip is played from when to when (`*.mpls`). They have the
//! languages too, which the streams of a DVD do not.
//!
//! A title that only repeats another is left out, as are menus and trailers. Of several camera
//! angles the first counts. A disc that is still encrypted gives a note.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;

use anyhow::Result;
use nasdedup_core::handler::{IndexCtx, Look, LookKind};
use nasdedup_core::videos::{DiscTitle, Facts, Sound};

use crate::media_stream::{Clock, Counted, Stream};
use crate::media_video::{summed_up, TRACKS};

/// Shorter ones are menus, logos and trailers.
const LEAST_MS: u64 = 180_000;
/// Titles and numbers of rhythm kept of a disc; what a [`Look`] may have.
const TITLES: usize = 60;
const NUMBERS: usize = 16 << 10;
const FACTS: usize = 15 << 10;
/// A table of contents.
const TABLE: usize = 4 << 20;
/// Files of one disc that are looked at.
const FILES: usize = 20_000;
const SECTOR: u64 = 2048;

/// Collects them while the disc's files go by.
#[derive(Default)]
pub(crate) struct Films {
    /// By their name, without the folder: `VTS_01_1.VOB`, `00000.M2TS`.
    streams: BTreeMap<String, Counted>,
    tables: BTreeMap<String, Vec<u8>>,
}

enum Part {
    /// Its first bytes say what it is.
    New(Vec<u8>),
    Stream(Box<Stream>),
    Table(Vec<u8>),
    Nothing,
}

/// Passes a file on, and keeps an eye on it.
pub(crate) struct Watched<'a> {
    inner: &'a mut dyn Read,
    part: Part,
}

impl Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.see(&buf[..n]);
        Ok(n)
    }
}

impl Watched<'_> {
    fn see(&mut self, data: &[u8]) {
        match &mut self.part {
            Part::Nothing => {}
            Part::Stream(stream) => stream.feed(data),
            Part::Table(table) if table.len() + data.len() <= TABLE => {
                table.extend_from_slice(data);
            }
            Part::Table(_) => self.part = Part::Nothing,
            Part::New(head) => {
                head.extend_from_slice(data);
                if head.len() >= 2048 {
                    let head = std::mem::take(head);
                    self.part = match Stream::new(&head) {
                        Some(mut stream) => {
                            stream.feed(&head);
                            Part::Stream(Box::new(stream))
                        }
                        None => Part::Nothing,
                    };
                }
            }
        }
    }
}

impl Films {
    /// Read a file of the disc through `with`, looking at it when it has to do with a film.
    pub fn watch<T>(
        &mut self,
        path: &str,
        inner: &mut dyn Read,
        with: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        let path = path.to_uppercase();
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
        let stem = name.rsplit_once('.');
        let part = match stem.map_or("", |(_, ending)| ending) {
            _ if folder.contains("BACKUP") => Part::Nothing,
            _ if self.streams.len() + self.tables.len() >= FILES => Part::Nothing,
            "VOB" | "M2TS" | "MTS" => Part::New(Vec::new()),
            "IFO" | "MPLS" | "MPL" => Part::Table(Vec::new()),
            _ => Part::Nothing,
        };
        if matches!(part, Part::Nothing) {
            return with(inner);
        }
        let mut watched = Watched { inner, part };
        let done = with(&mut watched)?;
        match watched.part {
            Part::Stream(stream) => _ = self.streams.insert(name.to_string(), stream.done()),
            Part::Table(table) => _ = self.tables.insert(name.to_string(), table),
            _ => {}
        }
        Ok(done)
    }

    /// Tell what was found.
    pub fn done(mut self, ctx: &mut dyn IndexCtx) -> Result<()> {
        if self.streams.values().any(|s| s.locked) {
            ctx.emit_note("its films are encrypted, so they are not compared with others");
            return Ok(());
        }
        let blu_ray = !self.streams.keys().any(|name| name.ends_with(".VOB"));
        let mut titles = match blu_ray {
            true => self.playlists(),
            false => self.dvd_titles(),
        };
        if titles.is_empty() {
            titles = self.whole_files();
        }
        let mut seen = HashSet::new();
        titles.retain(|t| t.0.duration_ms >= LEAST_MS && seen.insert(t.1.clone()));
        let Some(longest) = titles.iter().max_by_key(|t| t.0.duration_ms) else {
            return Ok(());
        };
        let container = if blu_ray { "Blu-ray" } else { "DVD" };
        let mut facts = Facts {
            container: container.into(),
            ..longest.0.clone()
        };
        // Where there is no room for all, the longest stay; they are kept in the disc's order.
        let mut order: Vec<usize> = (0..titles.len()).collect();
        order.sort_by_key(|i| std::cmp::Reverse(titles[*i].0.duration_ms));
        let (mut size, mut numbers) = (0, 0);
        let mut kept = Vec::new();
        for i in order.into_iter().take(TITLES) {
            titles[i].0.container = container.into();
            let more = serde_json::to_string(&titles[i].0)?.len() + 80;
            if numbers + titles[i].1.len() <= NUMBERS && size + more <= FACTS {
                numbers += titles[i].1.len();
                size += more;
                kept.push(i);
            }
        }
        kept.sort();
        let mut print = Vec::new();
        for i in kept {
            let (title, rhythm, bytes) = &titles[i];
            facts.titles.push(DiscTitle {
                facts: title.clone(),
                bytes: *bytes,
                start: print.len() as u32,
                numbers: rhythm.len() as u32,
            });
            print.extend(rhythm);
        }
        ctx.emit_look(Look {
            kind: LookKind::Video,
            facts: serde_json::to_string(&facts)?,
            print,
        });
        Ok(())
    }

    /// Without a table each file is one, those of a DVD's title set together.
    fn whole_files(&self) -> Vec<Title> {
        let mut sets: BTreeMap<&str, Vec<Span<'_>>> = BTreeMap::new();
        for (name, stream) in &self.streams {
            let set = match name.strip_suffix(".VOB") {
                // The one that ends with a zero is the menu.
                Some(stem) if stem.ends_with("_0") || !stem.starts_with("VTS_") => continue,
                Some(stem) => stem.rsplit_once('_').map_or(stem, |s| s.0),
                None => name,
            };
            sets.entry(set).or_default().push(Span {
                stream,
                at: (0, u64::MAX),
                stamps: None,
            });
        }
        let titles = sets.values().filter_map(|spans| title(spans, None));
        titles.collect()
    }

    fn dvd_titles(&mut self) -> Vec<Title> {
        let mut out = Vec::new();
        for (name, table) in &self.tables {
            let Some(set) = name.strip_suffix("_0.IFO") else {
                continue;
            };
            // Sectors are counted through all files of the set.
            let mut files = Vec::new();
            for n in 1..=9 {
                match self.streams.get(&format!("{set}_{n}.VOB")) {
                    Some(stream) => files.push(stream),
                    None => break,
                }
            }
            for chain in chains(table) {
                let mut spans = Vec::new();
                for (first, last) in &chain.cells {
                    let (from, to) = (*first as u64 * SECTOR, (*last as u64 + 1) * SECTOR);
                    let mut start = 0;
                    for stream in &files {
                        let end = start + stream.bytes;
                        if from < end && to > start {
                            let at = (from.saturating_sub(start), to - start);
                            spans.push(Span {
                                stream,
                                at,
                                stamps: None,
                            });
                        }
                        start = end;
                    }
                }
                out.extend(title(&spans, Some((chain.sounds, chain.subtitles))));
            }
        }
        out
    }

    fn playlists(&self) -> Vec<Title> {
        let mut out = Vec::new();
        for table in self.tables.values() {
            let Some(list) = playlist(table) else {
                continue;
            };
            let clip = |name: &str| {
                let endings = [".M2TS", ".MTS"];
                let mut all = endings
                    .iter()
                    .map(|e| self.streams.get(&format!("{name}{e}")));
                all.find_map(|s| s)
            };
            let spans = list.clips.iter().filter_map(|(name, from, to)| {
                Some(Span {
                    stream: clip(name)?,
                    at: (0, u64::MAX),
                    stamps: Some((*from, *to)),
                })
            });
            let spans: Vec<Span<'_>> = spans.collect();
            let tracks = (!list.sounds.is_empty()).then_some((list.sounds, list.subtitles));
            let Some(mut title) = title(&spans, tracks) else {
                continue;
            };
            title.0.hdr = list.hdr;
            out.push(title);
        }
        out
    }
}

/// Facts, rhythm and bytes.
type Title = (Facts, Vec<u32>, u64);

/// A part of a stream: from one byte to another, or from one time to another.
struct Span<'a> {
    stream: &'a Counted,
    at: (u64, u64),
    stamps: Option<(u32, u32)>,
}

fn title(spans: &[Span<'_>], tracks: Option<(Vec<Sound>, Vec<String>)>) -> Option<Title> {
    let mut clock = Clock::default();
    let mut bytes = 0;
    // The menu in front may be another size; the longest part says what the film is.
    let main = spans.iter().max_by_key(|s| s.stream.frames.len())?;
    for span in spans {
        let inside = |at: u64, stamp: Option<u32>| {
            let on_time = span.stamps.is_none_or(|(from, to)| {
                stamp.is_some_and(|s| (from.saturating_sub(200)..to).contains(&s))
            });
            on_time && (span.at.0..span.at.1).contains(&at)
        };
        let (mut first, mut last) = (None, 0);
        for frame in span.stream.frames.iter() {
            if inside(frame.at, frame.stamp) {
                clock.add(frame, span.stream.facts.fps);
                first.get_or_insert(frame.at);
                last = frame.at;
            }
        }
        bytes += last - first.unwrap_or(last);
    }
    let mut facts = main.stream.facts.clone();
    if let Some((sounds, subtitles)) = tracks {
        (facts.sounds, facts.subtitles) = (sounds, subtitles);
    }
    facts.duration_ms = clock.duration_ms();
    summed_up(&mut facts, &clock.pictures);
    Some((facts, clock.pictures.rhythm().print(), bytes))
}

fn number(b: &[u8], at: usize, len: usize) -> usize {
    let bytes = b.get(at..at + len).unwrap_or_default();
    bytes.iter().fold(0, |n, b| n << 8 | *b as usize)
}

fn letters(b: &[u8], at: usize, len: usize) -> Option<String> {
    let code = b.get(at..at + len)?;
    let fine = code.iter().all(u8::is_ascii_alphabetic);
    let code = String::from_utf8_lossy(code).to_lowercase();
    (fine && code != "und").then_some(code)
}

// --- DVD --------------------------------------------------------------------

/// Cells that are played one after the other.
struct Chain {
    /// First and last sector.
    cells: Vec<(u32, u32)>,
    sounds: Vec<Sound>,
    subtitles: Vec<String>,
}

fn chains(ifo: &[u8]) -> Vec<Chain> {
    if !ifo.starts_with(b"DVDVIDEO-VTS") {
        return Vec::new();
    }
    let table = number(ifo, 0xCC, 4).saturating_mul(SECTOR as usize);
    let Some(table) = ifo.get(table..) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for n in 0..number(table, 0, 2).min(999) {
        let start = number(table, 8 + n * 8 + 4, 4);
        let Some(chain) = table.get(start..) else {
            continue;
        };
        let cells = chain.get(number(chain, 0xE8, 2)..).unwrap_or_default();
        let count = number(chain, 3, 1);
        let mut found = Vec::new();
        for cell in cells.chunks_exact(24).take(count) {
            // Of several angles, all but the first.
            let (place, kind) = (cell[0] >> 6, cell[0] >> 4 & 3);
            if kind == 1 && place != 1 {
                continue;
            }
            found.push((number(cell, 8, 4) as u32, number(cell, 20, 4) as u32));
        }
        if found.is_empty() {
            continue;
        }
        out.push(Chain {
            cells: found,
            sounds: dvd_sounds(ifo, chain),
            subtitles: dvd_subtitles(ifo, chain),
        });
    }
    out
}

fn dvd_sounds(ifo: &[u8], chain: &[u8]) -> Vec<Sound> {
    let mut out = Vec::new();
    for n in 0..number(ifo, 0x203, 1).min(8) {
        // Which of the set's tracks this title has.
        if number(chain, 0x0C + n * 2, 1) & 0x80 == 0 {
            continue;
        }
        let about = ifo.get(0x204 + n * 8..0x20C + n * 8).unwrap_or(&[0; 8]);
        out.push(Sound {
            codec: match about[0] >> 5 {
                0 => "AC-3",
                2 | 3 => "MP2",
                4 => "PCM",
                6 => "DTS",
                _ => "",
            }
            .into(),
            channels: (about[1] & 7) as u32 + 1,
            language: (about[0] >> 2 & 3 == 1)
                .then(|| letters(about, 2, 2))
                .flatten(),
            title: match about[5] {
                2 => Some("For the visually impaired".into()),
                3 | 4 => Some("Commentary".into()),
                _ => None,
            },
        });
    }
    out
}

fn dvd_subtitles(ifo: &[u8], chain: &[u8]) -> Vec<String> {
    let there =
        (0..number(ifo, 0x255, 1).min(32)).filter(|n| number(chain, 0x1C + n * 4, 1) & 0x80 != 0);
    let language = |n: usize| letters(ifo, 0x256 + n * 6 + 2, 2).unwrap_or_default();
    there.map(language).collect()
}

// --- Blu-ray ----------------------------------------------------------------

struct Playlist {
    /// The clip's name, and from when to when it is played, in milliseconds.
    clips: Vec<(String, u32, u32)>,
    sounds: Vec<Sound>,
    subtitles: Vec<String>,
    hdr: bool,
}

fn playlist(b: &[u8]) -> Option<Playlist> {
    if !b.starts_with(b"MPLS") {
        return None;
    }
    let list = b.get(number(b, 8, 4)..)?;
    let mut out = Playlist {
        clips: Vec::new(),
        sounds: Vec::new(),
        subtitles: Vec::new(),
        hdr: false,
    };
    let mut at = 10;
    for _ in 0..number(list, 6, 2) {
        let size = number(list, at, 2);
        let item = list.get(at + 2..at + 2 + size)?;
        at += 2 + size;
        let name = String::from_utf8_lossy(item.get(..5)?).to_uppercase();
        // The clock ticks 45000 times a second.
        let (from, to) = (number(item, 12, 4) / 45, number(item, 16, 4) / 45);
        if out.clips.is_empty() {
            let angles = match number(item, 9, 2) & 16 {
                0 => 0,
                _ => 2 + number(item, 32, 1).saturating_sub(1) * 10,
            };
            tracks(item.get(32 + angles..).unwrap_or_default(), &mut out);
        }
        out.clips.push((name, from as u32, to as u32));
    }
    Some(out)
}

/// The table of what is played with a clip.
fn tracks(b: &[u8], out: &mut Playlist) {
    let counts = b.get(4..8).unwrap_or(&[0; 4]);
    let mut at = 16;
    for (kind, count) in counts.iter().enumerate() {
        for _ in 0..*count {
            // Where the stream is, then what it is, each with its size in front.
            at += 1 + number(b, at, 1);
            let size = number(b, at, 1);
            let about = b.get(at + 1..at + 1 + size).unwrap_or_default();
            at += 1 + size;
            match kind {
                0 => out.hdr |= about.first() == Some(&0x24) && number(about, 2, 1) >> 4 > 0,
                1 if out.sounds.len() < TRACKS => out.sounds.push(Sound {
                    codec: match about.first() {
                        Some(0x80) => "PCM",
                        Some(0x81) => "AC-3",
                        Some(0x83) => "TrueHD",
                        Some(0x84 | 0xA1) => "E-AC-3",
                        Some(0x82 | 0x85 | 0x86 | 0xA2) => "DTS",
                        Some(0x03 | 0x04) => "MP2",
                        _ => "",
                    }
                    .into(),
                    channels: match number(about, 1, 1) >> 4 {
                        1 => 1,
                        3 => 2,
                        6 | 12 => 6,
                        _ => 0,
                    },
                    language: letters(about, 2, 3),
                    title: None,
                }),
                2 if out.subtitles.len() < TRACKS => {
                    // Text has its alphabet in front of the language.
                    let from = if about.first() == Some(&0x92) { 2 } else { 1 };
                    out.subtitles
                        .push(letters(about, from, 3).unwrap_or_default());
                }
                _ => {}
            }
        }
    }
}
