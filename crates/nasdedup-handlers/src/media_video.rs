//! Videos: size, length, sound tracks and subtitles, and their **rhythm**, by which versions of one
//! film are found (`nasdedup_core::videos`). Nothing is decoded.
//!
//! The rhythm is how many bytes the pictures took on average in each half second. A cut or a
//! busy scene costs many in every version, whatever its size or codec. Key frames are left
//! out: many encoders make one every two seconds, a beat which all of their films share.
//!
//! MP4 and QuickTime files have the size of every picture in a table; Matroska and WebM have it in
//! front of each. The streams of discs, camcorders and television have neither (`media_stream.rs`).
//! All are read front to back, so a file that is being hashed is read once. Not read: fragmented
//! MP4, and other formats such as AVI and WMV.

use std::io::{ErrorKind, Read, SeekFrom};

use anyhow::{bail, Context, Result};
use nasdedup_core::handler::{Confidence, Handler, IndexCtx, Look, LookKind, ReadSeek};
use nasdedup_core::videos::{Facts, Rhythm, Sound};

use crate::media_stream::{self, Clock, Stream};

/// The tables of a whole day of video.
const MAX_TABLES: u64 = 256 << 20;
/// Pictures looked at where the file only claims to have them.
const MAX_FRAMES: u64 = 50_000_000;
/// Tracks and languages kept of a file.
pub(crate) const TRACKS: usize = 64;

const ENDINGS: [&str; 14] = [
    "mp4", "m4v", "mov", "mkv", "webm", "vob", "mpg", "mpeg", "ts", "mts", "m2ts", "m2t", "tp",
    "trp",
];

pub struct Video;

impl Handler for Video {
    fn id(&self) -> &str {
        "video"
    }

    fn version(&self) -> u32 {
        1
    }

    fn holds_files(&self) -> bool {
        false
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let named = crate::by_extension(name, &ENDINGS);
        if named == Confidence::No {
            return named;
        }
        let boxes = [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"];
        let mp4 = |at: &[u8]| boxes.iter().any(|b| at == &b[..]);
        let stream = media_stream::is_program(head) || media_stream::packets_of(head).is_some();
        match stream || head.starts_with(&EBML) || head.get(4..8).is_some_and(mp4) {
            true => Confidence::Yes,
            false => named,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut src = Ahead {
            src,
            buf: Vec::new(),
            at: 0,
        };
        let head = src.peek(2048)?;
        if let Some(stream) = Stream::new(&head) {
            return streamed(&mut src, stream, ctx);
        }
        let matroska = head.starts_with(&EBML);
        let film = match matroska {
            true => self::matroska(&mut src, ctx)?,
            false => mp4(&mut src, ctx)?,
        };
        let Some((mut facts, pictures)) = film else {
            return Ok(());
        };
        facts.container = if matroska { "Matroska" } else { "MP4" }.into();
        summed_up(&mut facts, &pictures);
        ctx.emit_look(Look {
            kind: LookKind::Video,
            facts: serde_json::to_string(&facts)?,
            print: pictures.rhythm().print(),
        });
        Ok(())
    }
}

/// Work out what the pictures say together: how many there are a second, and their bitrate.
pub(crate) fn summed_up(facts: &mut Facts, pictures: &Pictures) {
    let bits = pictures.bytes.saturating_mul(8);
    if let Some(kbps) = bits.checked_div(facts.duration_ms) {
        facts.kbps = u32::try_from(kbps).unwrap_or(u32::MAX);
        facts.fps = (pictures.count as f64 * 1e5 / facts.duration_ms as f64).round() / 100.0;
    }
}

/// A file of a DVD, a Blu-ray disc, a camcorder or television.
fn streamed(src: &mut Ahead<'_>, mut stream: Stream, ctx: &mut dyn IndexCtx) -> Result<()> {
    let mut piece = vec![0; 256 << 10];
    loop {
        match src.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => stream.feed(&piece[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let counted = stream.done();
    if counted.locked {
        bail!("it is encrypted");
    }
    if counted.frames.is_empty() {
        return Ok(());
    }
    let mut clock = Clock::default();
    let mut facts = counted.facts;
    counted.frames.iter().for_each(|f| clock.add(f, facts.fps));
    facts.container = "MPEG".into();
    facts.duration_ms = clock.duration_ms();
    summed_up(&mut facts, &clock.pictures);
    ctx.emit_look(Look {
        kind: LookKind::Video,
        facts: serde_json::to_string(&facts)?,
        print: clock.pictures.rhythm().print(),
    });
    Ok(())
}

/// Reads small pieces out of large ones, and gets past what is of no interest.
struct Ahead<'a> {
    src: &'a mut dyn ReadSeek,
    buf: Vec<u8>,
    at: usize,
}

impl Read for Ahead<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buf.len() {
            if out.len() >= 64 << 10 {
                return self.src.read(out);
            }
            self.more()?;
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl Ahead<'_> {
    fn more(&mut self) -> std::io::Result<()> {
        self.buf.resize(64 << 10, 0);
        self.at = 0;
        let read = loop {
            match self.src.read(&mut self.buf) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                read => break read,
            }
        };
        self.buf.truncate(*read.as_ref().unwrap_or(&0));
        read.map(drop)
    }

    fn peek(&mut self, bytes: usize) -> Result<Vec<u8>> {
        self.more()?;
        Ok(self.buf[..bytes.min(self.buf.len())].to_vec())
    }

    /// Get past `bytes`: by a jump where there is a file, by reading where there is a pipe.
    fn pass(&mut self, bytes: u64, ctx: &mut dyn IndexCtx) -> Result<()> {
        let here = (self.buf.len() - self.at) as u64;
        if bytes <= here {
            self.at += bytes as usize;
            return Ok(());
        }
        self.buf.clear();
        self.at = 0;
        let mut left = bytes - here;
        if left > 256 << 10 {
            let jump = i64::try_from(left).context("it is damaged: a piece without an end")?;
            if self.src.seek(SeekFrom::Current(jump)).is_ok() {
                return Ok(());
            }
        }
        while left > 0 {
            if ctx.cancelled() {
                bail!("cancelled");
            }
            self.more()?;
            if self.buf.is_empty() {
                break;
            }
            let n = left.min(self.buf.len() as u64);
            self.at = n as usize;
            left -= n;
        }
        Ok(())
    }

    /// Fill `out`; false when the file ends before it.
    fn fill(&mut self, out: &mut [u8]) -> Result<bool> {
        match self.read_exact(out) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn all_of(&mut self, bytes: u64) -> Result<Vec<u8>> {
        if bytes > MAX_TABLES {
            bail!("its tables are too large");
        }
        let mut out = Vec::new();
        self.take(bytes).read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Every picture's bytes, at its time.
#[derive(Default)]
pub(crate) struct Pictures {
    count: u64,
    bytes: u64,
    between: Rhythm,
    keys: u64,
    all: Rhythm,
}

impl Pictures {
    pub fn add(&mut self, at_ms: u64, bytes: u64, key: bool) {
        self.count += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        self.all.add(at_ms, bytes);
        match key {
            true => self.keys += 1,
            false => self.between.add(at_ms, bytes),
        }
    }

    /// Of a film whose pictures are nearly all whole ones, such as DV, all count.
    pub fn rhythm(&self) -> &Rhythm {
        match self.keys * 2 > self.count {
            true => &self.all,
            false => &self.between,
        }
    }
}

/// A number with the high byte first; zero where there is none.
fn number(b: &[u8], at: usize, len: usize) -> u64 {
    let bytes = b.get(at..at + len).unwrap_or_default();
    bytes.iter().fold(0, |n, b| n << 8 | *b as u64)
}

fn text(b: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(b);
    let text: String = text.trim_matches(['\0', ' ']).chars().take(200).collect();
    (!text.is_empty()).then_some(text)
}

type Film = (Facts, Pictures);

// --- MP4 and QuickTime ------------------------------------------------------

fn mp4(src: &mut Ahead<'_>, ctx: &mut dyn IndexCtx) -> Result<Option<Film>> {
    loop {
        let mut head = [0; 8];
        if !src.fill(&mut head)? {
            bail!("it ends before its table of contents");
        }
        let (mut size, mut used) = (number(&head, 0, 4), 8);
        if size == 1 {
            let mut long = [0; 8];
            src.fill(&mut long)?;
            (size, used) = (u64::from_be_bytes(long), 16);
        }
        if &head[4..] == b"moov" {
            let moov = src.all_of(size.saturating_sub(used))?;
            return Ok(film(&moov));
        }
        if size < used {
            // Zero stands for the rest of the file; anything else is damage.
            bail!("it has no table of contents");
        }
        src.pass(size - used, ctx)?;
    }
}

struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = (&'a [u8], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let name = self.0.get(4..8)?;
        let size = usize::try_from(number(self.0, 0, 4)).ok()?;
        let body = self.0.get(8..size)?;
        self.0 = &self.0[size..];
        Some((name, body))
    }
}

fn find<'a>(within: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(within, |at, name| {
        Boxes(at)
            .find(|(n, _)| *n == &name[..])
            .map(|(_, body)| body)
    })
}

/// The track with the most pictures is the film: a cover is a track too, of one.
fn film(moov: &[u8]) -> Option<Film> {
    let mut facts = Facts::default();
    let mut films = Vec::new();
    for (_, track) in Boxes(moov).filter(|(name, _)| name == b"trak") {
        let Some(kind) = find(track, &[b"mdia", b"hdlr"]).and_then(|h| h.get(8..12)) else {
            continue;
        };
        let clock = find(track, &[b"mdia", b"mdhd"]).unwrap_or_default();
        let long = clock.first() == Some(&1);
        let packed = number(clock, if long { 32 } else { 20 }, 2) as u16;
        let letter = |shift: u16| char::from((packed >> shift & 31) as u8 + 0x60);
        let language = [letter(10), letter(5), letter(0)]
            .iter()
            .collect::<String>();
        let known = language.bytes().all(|b| b.is_ascii_lowercase()) && language != "und";
        let language = known.then_some(language);
        let tables = find(track, &[b"mdia", b"minf", b"stbl"]).unwrap_or_default();
        // One description, behind eight bytes: its size, its name, and what it says.
        let form = find(tables, &[b"stsd"]).and_then(|b| b.get(8..));
        let codec = form
            .and_then(|f| f.get(4..8))
            .and_then(text)
            .unwrap_or_default();
        match kind {
            b"vide" => films.push((number(sizes(tables), 8, 4), track, tables, codec)),
            b"soun" if facts.sounds.len() < TRACKS => facts.sounds.push(Sound {
                codec: codec_name(&codec),
                channels: form.map_or(0, |f| number(f, 24, 2) as u32),
                language,
                title: None,
            }),
            b"sbtl" | b"subt" | b"text" if facts.subtitles.len() < TRACKS => {
                facts.subtitles.push(language.unwrap_or_default());
            }
            _ => {}
        }
    }
    let (_, track, tables, codec) = films.into_iter().max_by_key(|f| f.0)?;
    facts.codec = codec_name(&codec);
    let clock = find(track, &[b"mdia", b"mdhd"])?;
    let per_second = match clock.first()? {
        1 => number(clock, 20, 4),
        _ => number(clock, 12, 4),
    };
    let shape = find(track, &[b"tkhd"])?;
    let side = |from_end: usize| number(shape, shape.len().saturating_sub(from_end), 2) as u32;
    (facts.width, facts.height) = (side(8), side(4));
    let mut pictures = Pictures::default();
    let end = frames(tables, per_second.max(1), &mut pictures)?;
    facts.duration_ms = end.saturating_mul(1000) / per_second.max(1);
    Some((facts, pictures))
}

fn sizes(tables: &[u8]) -> &[u8] {
    find(tables, &[b"stsz"]).unwrap_or_default()
}

/// Count every picture at its time; returns where the last one ends.
fn frames(tables: &[u8], per_second: u64, pictures: &mut Pictures) -> Option<u64> {
    let sizes = sizes(tables);
    let same = number(sizes, 4, 4);
    let there = (sizes.len() as u64).saturating_sub(12) / 4;
    let count = match same {
        0 => number(sizes, 8, 4).min(there),
        _ => number(sizes, 8, 4).min(MAX_FRAMES),
    };
    // Without a table of key frames every one is.
    let keys = find(tables, &[b"stss"]).and_then(|b| b.get(8..));
    let mut keys = keys.map(|b| b.chunks_exact(4).map(|k| number(k, 0, 4)).peekable());
    let times = find(tables, &[b"stts"])?.get(8..)?;
    let (mut frame, mut at) = (0u64, 0u64);
    for run in times.chunks_exact(8) {
        let each = number(run, 4, 4);
        for _ in 0..number(run, 0, 4) {
            if frame == count {
                return Some(at);
            }
            let bytes = match same {
                0 => number(sizes, 12 + frame as usize * 4, 4),
                same => same,
            };
            frame += 1;
            let key = keys
                .as_mut()
                .is_none_or(|k| k.next_if(|n| *n <= frame).is_some());
            pictures.add(at.saturating_mul(1000) / per_second, bytes, key);
            at = at.saturating_add(each);
        }
    }
    (frame > 0).then_some(at)
}

// --- Matroska and WebM ------------------------------------------------------

const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// An element's name, and its size unless it goes on to the end.
fn element(src: &mut impl Read) -> Result<Option<(u32, Option<u64>)>> {
    let mut first = [0; 1];
    match src.read_exact(&mut first) {
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    let more = first[0].leading_zeros() as usize;
    if more > 3 {
        bail!("it is damaged: no element where one should be");
    }
    let mut id = [0; 4];
    id[3 - more] = first[0];
    src.read_exact(&mut id[4 - more..])?;
    src.read_exact(&mut first)?;
    let more = first[0].leading_zeros() as usize;
    if more > 7 {
        bail!("it is damaged: an element without a size");
    }
    let mut size = [0; 8];
    size[7 - more] = first[0] & (0x7Fu32 >> more) as u8;
    src.read_exact(&mut size[8 - more..])?;
    let size = u64::from_be_bytes(size);
    let unknown = size == (1 << (7 * (more + 1))) - 1;
    Ok(Some((u32::from_be_bytes(id), (!unknown).then_some(size))))
}

/// The elements in a piece that was read whole.
fn elements(mut piece: &[u8], each: &mut dyn FnMut(u32, &[u8])) -> Result<()> {
    while !piece.is_empty() {
        let mut at = std::io::Cursor::new(piece);
        let Some((id, size)) = element(&mut at)? else {
            break;
        };
        let start = at.position() as usize;
        let size = usize::try_from(size.unwrap_or(u64::MAX)).unwrap_or(usize::MAX);
        let rest = piece.get(start..).unwrap_or_default();
        let (body, after) = rest.split_at(size.min(rest.len()));
        each(id, body);
        piece = after;
    }
    Ok(())
}

fn matroska(src: &mut Ahead<'_>, ctx: &mut dyn IndexCtx) -> Result<Option<Film>> {
    let mut facts = Facts::default();
    let mut pictures = Pictures::default();
    let (mut tick_ns, mut ticks) = (1_000_000, 0.0);
    let mut film: Option<u64> = None;
    let (mut cluster, mut last_ms) = (0, 0);
    // A picture in a group: that it is no key frame is said behind it.
    let mut waiting: Option<(u64, u64)> = None;
    while let Some((id, size)) = element(src)? {
        if id == 0xFB {
            if let Some((at, bytes)) = waiting.take() {
                pictures.add(at, bytes, false);
            }
        }
        if matches!(id, 0xA0 | 0xA3 | 0x1F43_B675) {
            if let Some((at, bytes)) = waiting.take() {
                pictures.add(at, bytes, true);
            }
        }
        match (id, size) {
            // The segment, a cluster and a group of blocks: what is in them comes next.
            (0x1853_8067 | 0x1F43_B675 | 0xA0, _) => {}
            (0x1549_A966, Some(size)) => elements(&src.all_of(size)?, &mut |id, b| match id {
                0x2A_D7B1 => tick_ns = number(b, 0, b.len().min(8)).max(1),
                0x7BA9 => facts.title = text(b),
                0x4489 if b.len() == 4 => ticks = f32::from_bits(number(b, 0, 4) as u32) as f64,
                0x4489 => ticks = f64::from_bits(number(b, 0, 8)),
                _ => {}
            })?,
            (0x1654_AE6B, Some(size)) => {
                let tracks = src.all_of(size)?;
                let mut entries: Vec<Vec<u8>> = Vec::new();
                elements(&tracks, &mut |id, b| {
                    if id == 0xAE && entries.len() < TRACKS * 2 {
                        entries.push(b.to_vec());
                    }
                })?;
                for entry in entries {
                    let number = track(&entry, &mut facts, film.is_none());
                    film = film.or(number.context("its tracks are damaged")?);
                }
            }
            (0xE7, Some(size @ 0..=8)) => {
                let mut time = [0; 8];
                src.fill(&mut time[8 - size as usize..])?;
                cluster = u64::from_be_bytes(time);
            }
            // A block: its track, its time within the cluster, flags, and then the picture.
            (0xA3 | 0xA1, Some(size)) => {
                let mut head = [0; 12];
                let head = &mut head[..size.min(12) as usize];
                if !src.fill(head)? {
                    break;
                }
                let first = head.first().map_or(0, |b| b.leading_zeros() as usize);
                let long = first.min(7) + 1;
                let number_of = number(head, 0, long) & !(1 << (7 * long));
                let within = number(head, long, 2) as u16 as i16;
                if film == Some(number_of) {
                    let at = cluster.saturating_add_signed(within as i64);
                    let ms = (at as u128 * tick_ns as u128 / 1_000_000) as u64;
                    last_ms = last_ms.max(ms);
                    match id {
                        0xA1 => waiting = Some((ms, size)),
                        _ => pictures.add(ms, size, number(head, long + 2, 1) & 0x80 != 0),
                    }
                }
                src.pass(size - head.len() as u64, ctx)?;
            }
            (_, Some(size)) => src.pass(size, ctx)?,
            (_, None) => bail!("it is damaged: an element without an end"),
        }
    }
    if let Some((at, bytes)) = waiting {
        pictures.add(at, bytes, true);
    }
    if film.is_none() || pictures.count == 0 {
        return Ok(None);
    }
    let stated = ticks * tick_ns as f64 / 1e6;
    facts.duration_ms = if stated > 0.0 { stated as u64 } else { last_ms };
    Ok(Some((facts, pictures)))
}

/// Note what a track is; the number of the film's one.
fn track(entry: &[u8], facts: &mut Facts, first: bool) -> Result<Option<u64>> {
    let (mut kind, mut id, mut video, mut audio) = (0, 0, Vec::new(), Vec::new());
    // English is what a file without a word about it means, by the standard.
    let (mut codec, mut language, mut title) = (String::new(), "eng".to_string(), None);
    elements(entry, &mut |name, b| match name {
        0xD7 => id = number(b, 0, b.len().min(8)),
        0x83 => kind = number(b, 0, b.len().min(8)),
        0x86 => codec = text(b).unwrap_or_default(),
        0x22_B59C => language = text(b).unwrap_or_default(),
        0x536E => title = text(b),
        0xE0 => video = b.to_vec(),
        0xE1 => audio = b.to_vec(),
        _ => {}
    })?;
    let language = Some(language).filter(|l| l != "und" && !l.is_empty());
    match kind {
        1 if first => {
            facts.codec = codec_name(&codec);
            elements(&video, &mut |name, b| match name {
                0xB0 => facts.width = number(b, 0, b.len().min(4)) as u32,
                0xBA => facts.height = number(b, 0, b.len().min(4)) as u32,
                // The curve of HDR10 and Dolby Vision, or that of HLG.
                0x55B0 => {
                    let _ = elements(b, &mut |name, b| {
                        if name == 0x55BA {
                            facts.hdr = matches!(number(b, 0, b.len().min(8)), 16 | 18);
                        }
                    });
                }
                _ => {}
            })?;
            return Ok(Some(id));
        }
        2 if facts.sounds.len() < TRACKS => {
            let mut channels = 1;
            elements(&audio, &mut |name, b| {
                if name == 0x9F {
                    channels = number(b, 0, b.len().min(4)) as u32;
                }
            })?;
            facts.sounds.push(Sound {
                codec: codec_name(&codec),
                channels,
                language,
                title,
            });
        }
        0x11 if facts.subtitles.len() < TRACKS => {
            facts.subtitles.push(language.unwrap_or_default());
        }
        _ => {}
    }
    Ok(None)
}

/// What people call a codec, by its name in either kind of file.
fn codec_name(id: &str) -> String {
    let known: &[(&[&str], &str)] = &[
        (&["avc1", "avc3", "V_MPEG4/ISO/AVC"], "H.264"),
        (
            &["hvc1", "hev1", "dvh1", "dvhe", "V_MPEGH/ISO/HEVC"],
            "HEVC",
        ),
        (&["av01", "V_AV1"], "AV1"),
        (&["vp09", "V_VP9"], "VP9"),
        (&["V_VP8"], "VP8"),
        (&["mp4v", "V_MPEG4/ISO/ASP", "V_MPEG4/ISO/SP"], "MPEG-4"),
        (&["V_MPEG2"], "MPEG-2"),
        (&["V_MPEG1"], "MPEG-1"),
        (&["mp4a", "A_AAC"], "AAC"),
        (&["ac-3", "A_AC3"], "AC-3"),
        (&["ec-3", "A_EAC3"], "E-AC-3"),
        (&["A_DTS"], "DTS"),
        (&["A_TRUEHD"], "TrueHD"),
        (&["A_OPUS", "Opus"], "Opus"),
        (&["A_VORBIS"], "Vorbis"),
        (&["fLaC", "A_FLAC"], "FLAC"),
        (&["A_MPEG/L3", ".mp3"], "MP3"),
        (&["A_PCM/INT/LIT", "sowt", "lpcm"], "PCM"),
    ];
    let begins = |(ids, _): &&(&[&str], &str)| ids.iter().any(|i| id.starts_with(i));
    let name = known.iter().find(begins).map_or(id, |(_, name)| name);
    let bare = name.strip_prefix("V_").or(name.strip_prefix("A_"));
    bare.unwrap_or(name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_have_the_names_people_use() {
        for (id, name) in [
            ("avc1", "H.264"),
            ("V_MPEGH/ISO/HEVC", "HEVC"),
            ("mp4a", "AAC"),
            ("A_AAC/MPEG4/LC", "AAC"),
            ("A_WAVPACK4", "WAVPACK4"),
            ("V_VP9", "VP9"),
        ] {
            assert_eq!(codec_name(id), name);
        }
    }

    #[test]
    fn an_mp4s_table_gives_every_picture_its_time_and_tells_key_frames() {
        let whole = |name: &[u8; 4], body: Vec<u8>| {
            let size = (body.len() as u32 + 8).to_be_bytes();
            [&size[..], name, &body].concat()
        };
        let numbers = |all: &[u32]| {
            all.iter()
                .flat_map(|n| n.to_be_bytes())
                .collect::<Vec<u8>>()
        };
        let tables = [
            whole(b"stsz", numbers(&[0, 0, 5, 900, 10, 20, 800, 30])),
            whole(b"stss", numbers(&[0, 2, 1, 4])),
            whole(b"stts", numbers(&[0, 1, 5, 250])),
        ]
        .concat();
        let mut pictures = Pictures::default();
        assert_eq!(frames(&tables, 1000, &mut pictures), Some(1250));
        assert_eq!(
            (pictures.count, pictures.keys, pictures.bytes),
            (5, 2, 1760)
        );
        let mut between = Rhythm::default();
        for (at, bytes) in [(250, 10), (500, 20), (1000, 30)] {
            between.add(at, bytes);
        }
        assert_eq!(pictures.rhythm().print(), between.print());
    }
}
