//! Pictures in the streams of DVDs, Blu-ray discs, camcorders and television: MPEG program streams
//! (`.vob`, `.mpg`) and transport streams (`.m2ts`, `.mts`, `.ts`).
//!
//! These have no table of their pictures, so the video is searched for the marks between them.
//! Nothing is decoded: of a picture only its kind is read, and that two fields make one, since
//! extracted files hold them as one. Bytes are pushed in as they come ([`Stream::feed`]), so
//! that a file is read once for its hash and for this.

use memchr::memmem::Finder;
use nasdedup_core::videos::{Facts, Sound};

use crate::media_video::{Pictures, TRACKS};

/// Pictures of a day; more is no film.
const MAX_FRAMES: usize = 6_000_000;
/// What is looked at behind a mark.
const HEADER: usize = 400;
/// The video is searched in pieces of this size.
const PIECE: usize = 128 << 10;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    /// Where in the stream the packet with its beginning is.
    pub at: u64,
    pub bytes: u32,
    /// Milliseconds on the stream's own clock, which may begin and jump anywhere.
    pub stamp: Option<u32>,
    pub key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Codec {
    Mpeg,
    H264,
    Hevc,
    Vc1,
}

fn number(b: &[u8], at: usize, len: usize) -> u64 {
    let bytes = b.get(at..at + len).unwrap_or_default();
    bytes.iter().fold(0, |n, b| n << 8 | *b as u64)
}

/// Reads the headers of H.264 and HEVC, bit by bit.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    /// Without the bytes that only keep a mark from appearing inside.
    fn new(b: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(b.len());
        let mut zeros = 0;
        for byte in b {
            if *byte == 3 && zeros >= 2 {
                zeros = 0;
                continue;
            }
            zeros = if *byte == 0 { zeros + 1 } else { 0 };
            bytes.push(*byte);
        }
        Bits { bytes, at: 0 }
    }

    fn read(&mut self, count: u32) -> u32 {
        let mut out = 0;
        for _ in 0..count {
            let byte = self.bytes.get(self.at / 8).copied().unwrap_or(0);
            out = out << 1 | (byte >> (7 - self.at % 8) & 1) as u32;
            self.at += 1;
        }
        out
    }

    fn flag(&mut self) -> bool {
        self.read(1) == 1
    }

    /// An Exp-Golomb number.
    fn golomb(&mut self) -> u32 {
        let mut zeros = 0;
        while zeros < 31 && !self.flag() {
            zeros += 1;
        }
        (1u32 << zeros) - 1 + self.read(zeros)
    }

    fn signed(&mut self) -> i32 {
        let n = self.golomb() as i32;
        if n & 1 == 1 {
            n / 2 + 1
        } else {
            -(n / 2)
        }
    }
}

/// What the slices of H.264 are read with.
#[derive(Debug, Clone, Copy, Default)]
struct Shape {
    width: u32,
    height: u32,
    frame_bits: u32,
    may_be_fields: bool,
}

fn h264_shape(b: &[u8]) -> Shape {
    let mut b = Bits::new(b);
    let profile = b.read(8);
    b.read(16);
    b.golomb();
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138].contains(&profile) {
        chroma = b.golomb();
        if chroma == 3 {
            b.flag();
        }
        b.golomb();
        b.golomb();
        b.flag();
        if b.flag() {
            for n in 0..if chroma == 3 { 12 } else { 8 } {
                if b.flag() {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if n < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + b.signed()).rem_euclid(256);
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    let frame_bits = (b.golomb() + 4).min(16);
    match b.golomb() {
        0 => drop(b.golomb()),
        1 => {
            b.flag();
            b.signed();
            b.signed();
            for _ in 0..b.golomb().min(255) {
                b.signed();
            }
        }
        _ => {}
    }
    b.golomb();
    b.flag();
    let (across, down) = (b.golomb().min(1024) + 1, b.golomb().min(1024) + 1);
    let whole = b.flag();
    if !whole {
        b.flag();
    }
    b.flag();
    let fields = if whole { 1 } else { 2 };
    let (mut width, mut height) = (across * 16, down * 16 * fields);
    if b.flag() {
        let (x, y) = if chroma == 1 { (2, 2) } else { (1, 1) };
        let mut cut = |unit: u32| (b.golomb().min(4096) + b.golomb().min(4096)) * unit;
        width = width.saturating_sub(cut(x));
        height = height.saturating_sub(cut(y * fields));
    }
    Shape {
        width,
        height,
        frame_bits,
        may_be_fields: !whole,
    }
}

fn hevc_size(b: &[u8]) -> (u32, u32) {
    let mut b = Bits::new(b);
    b.read(4);
    let layers = b.read(3);
    b.flag();
    b.at += 96;
    let there: Vec<_> = (0..layers).map(|_| (b.flag(), b.flag())).collect();
    if layers > 0 {
        b.read(2 * (8 - layers));
    }
    for (profile, level) in there {
        b.at += if profile { 88 } else { 0 } + if level { 8 } else { 0 };
    }
    b.golomb();
    if b.golomb() == 3 {
        b.flag();
    }
    let (mut width, mut height) = (b.golomb(), b.golomb());
    if b.flag() {
        let mut cut = || (b.golomb().min(4096) + b.golomb().min(4096)) * 2;
        width = width.saturating_sub(cut());
        height = height.saturating_sub(cut());
    }
    (width, height)
}

/// What a mark in the video says.
enum Mark {
    /// Something that belongs to the picture after it.
    Before,
    Picture {
        key: bool,
        /// The first or second field of a picture, by their number.
        field: Option<u32>,
    },
    /// The picture that was just begun is a field.
    WasField,
    Other,
}

/// The video itself, taken out of its packets.
struct Video {
    codec: Codec,
    find: Finder<'static>,
    buf: Vec<u8>,
    /// Where `buf` begins, counted in bytes of video.
    start: u64,
    /// How much of `buf` was searched.
    searched: usize,
    /// Where packets begin: in the video, in the stream, and their time.
    packets: Vec<(u64, u64, Option<u32>)>,
    frames: Vec<Frame>,
    /// Where the last picture begins, and what comes before the next.
    open: Option<u64>,
    before: Option<u64>,
    key_next: bool,
    /// The last picture is one field, of this number, and waits for the other.
    half: Option<u32>,
    /// So did the one before it.
    half_before: bool,
    shape: Shape,
    /// Of MPEG-2, what MPEG-1 has not.
    second: bool,
    seen_shape: bool,
    fps: f64,
}

impl Video {
    fn new(codec: Codec) -> Self {
        Video {
            codec,
            find: Finder::new(&[0, 0, 1]),
            buf: Vec::new(),
            start: 0,
            searched: 0,
            packets: Vec::new(),
            frames: Vec::new(),
            open: None,
            before: None,
            key_next: false,
            half: None,
            half_before: false,
            shape: Shape::default(),
            second: false,
            seen_shape: false,
            fps: 25.0,
        }
    }

    fn feed(&mut self, data: &[u8], begins: Option<(u64, Option<u32>)>) {
        if let Some((at, stamp)) = begins {
            let here = self.start + self.buf.len() as u64;
            self.packets.push((here, at, stamp));
        }
        self.buf.extend_from_slice(data);
        if self.buf.len() >= self.searched + PIECE {
            self.search(false);
        }
    }

    fn search(&mut self, last: bool) {
        let keep = if last { 0 } else { HEADER };
        let end = self.buf.len().saturating_sub(keep);
        while let Some(found) = self.find.find(&self.buf[self.searched..]) {
            let at = self.searched + found;
            if at >= end {
                break;
            }
            self.searched = at + 3;
            let header = &self.buf[at + 3..self.buf.len().min(at + HEADER)];
            let mark = mark(self.codec, header, &mut self.shape, &mut self.key_next);
            self.facts(at + 3);
            self.take(mark, self.start + at as u64);
        }
        self.searched = self.searched.max(end);
        self.buf.drain(..self.searched);
        self.start += self.searched as u64;
        self.searched = 0;
        if last {
            let end = self.start + self.buf.len() as u64;
            self.close(end);
        }
    }

    /// Size and speed of MPEG video, which its own marks have.
    fn facts(&mut self, at: usize) {
        if self.codec != Codec::Mpeg {
            self.seen_shape |= self.shape.width > 0;
            return;
        }
        let b = &self.buf[at..];
        match b.first() {
            Some(0xB3) => {
                self.shape.width = number(b, 1, 2) as u32 >> 4;
                self.shape.height = number(b, 2, 2) as u32 & 0xFFF;
                let speeds = [25.0, 23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
                let speed = b.get(4).map_or(0, |b| b & 15) as usize;
                self.fps = *speeds.get(speed).unwrap_or(&25.0);
                self.seen_shape = true;
            }
            Some(0xB5) if b.get(1).is_some_and(|b| b >> 4 == 1) => self.second = true,
            _ => {}
        }
    }

    fn take(&mut self, mark: Mark, at: u64) {
        match mark {
            Mark::Other => {}
            Mark::Before => _ = self.before.get_or_insert(at),
            Mark::Picture { key, field } => {
                let begins = self.before.take().unwrap_or(at);
                let key = key || std::mem::take(&mut self.key_next);
                let last = std::mem::replace(&mut self.half, field);
                if field.is_some() && field == last && self.open.is_some() {
                    self.half = None;
                    return;
                }
                self.half_before = last.is_some();
                self.close(begins);
                if self.frames.len() < MAX_FRAMES {
                    let (place, stamp) = self.packet(begins, at);
                    self.open = Some(begins);
                    self.frames.push(Frame {
                        at: place,
                        bytes: 0,
                        stamp,
                        key,
                    });
                }
            }
            // The one before it was the first field: they are one.
            Mark::WasField if self.half_before && self.frames.len() > 1 => {
                self.half_before = false;
                self.frames.pop();
                let first = self.frames.last().map_or(0, |f| f.bytes as u64);
                self.open = self.open.map(|at| at.saturating_sub(first));
            }
            Mark::WasField => self.half = Some(0),
        }
    }

    fn close(&mut self, end: u64) {
        if let (Some(from), Some(last)) = (self.open.take(), self.frames.last_mut()) {
            last.bytes = u32::try_from(end.saturating_sub(from)).unwrap_or(u32::MAX);
        }
    }

    /// The packet a picture begins in. A packet's time is that of the first picture in it.
    fn packet(&mut self, begins: u64, picture: u64) -> (u64, Option<u32>) {
        let place = self.packets.iter().rev().find(|p| p.0 <= begins);
        let place = place.or(self.packets.first()).map_or(0, |p| p.1);
        let last = self.packets.iter().rposition(|p| p.0 <= picture);
        let stamp = last.and_then(|n| {
            self.packets.drain(..n);
            self.packets[0].2.take()
        });
        (place, stamp)
    }
}

fn mark(codec: Codec, b: &[u8], shape: &mut Shape, key_next: &mut bool) -> Mark {
    let Some(kind) = b.first() else {
        return Mark::Other;
    };
    match codec {
        Codec::Mpeg => match kind {
            0xB3 | 0xB8 => Mark::Before,
            0 => Mark::Picture {
                key: b.get(2).is_some_and(|b| b >> 3 & 7 == 1),
                field: None,
            },
            // The extension of a picture; three stands for both fields.
            0xB5 if b.get(1).is_some_and(|b| b >> 4 == 8) => match b.get(3).map(|b| b & 3) {
                Some(1 | 2) => Mark::WasField,
                _ => Mark::Other,
            },
            _ => Mark::Other,
        },
        Codec::H264 => match kind & 31 {
            7 => {
                *shape = h264_shape(&b[1..]);
                *key_next = true;
                Mark::Before
            }
            6 | 8 | 9 => Mark::Before,
            // The first slice of a picture begins with its first block.
            kind @ (1 | 5) if b.get(1).is_some_and(|b| b & 0x80 != 0) => {
                let field = || {
                    let mut bits = Bits::new(&b[1..b.len().min(24)]);
                    bits.golomb();
                    bits.golomb();
                    bits.golomb();
                    let number = bits.read(shape.frame_bits);
                    bits.flag().then_some(number)
                };
                Mark::Picture {
                    key: kind == 5,
                    field: shape.may_be_fields.then(field).flatten(),
                }
            }
            _ => Mark::Other,
        },
        Codec::Hevc => match kind >> 1 & 63 {
            33 => {
                (shape.width, shape.height) = hevc_size(b.get(2..).unwrap_or_default());
                Mark::Before
            }
            32 | 34 | 35 | 39 => Mark::Before,
            kind @ 0..=31 if b.get(2).is_some_and(|b| b & 0x80 != 0) => Mark::Picture {
                key: (16..=21).contains(&kind),
                field: None,
            },
            _ => Mark::Other,
        },
        Codec::Vc1 => match kind {
            0x0F => {
                shape.width = (number(b, 3, 2) as u32 >> 4) * 2 + 2;
                shape.height = (number(b, 4, 2) as u32 & 0xFFF) * 2 + 2;
                Mark::Before
            }
            0x0E => {
                *key_next = true;
                Mark::Before
            }
            0x0D => Mark::Picture {
                key: false,
                field: None,
            },
            _ => Mark::Other,
        },
    }
}

/// What is behind the first bytes of a packet: its time, and where its contents begin.
fn packet_head(b: &[u8]) -> Option<(Option<u32>, usize)> {
    let time = |at: usize| {
        let p = b.get(at..at + 5)?;
        let high = (p[0] as u64 >> 1 & 7) << 30 | (p[1] as u64) << 22;
        let ticks = high | (p[2] as u64 >> 1) << 15 | (p[3] as u64) << 7 | p[4] as u64 >> 1;
        Some((ticks / 90) as u32)
    };
    if b.get(6)? >> 6 == 2 {
        // The time to decode it, which goes up steadily, else that to show it.
        let stamp = match b.get(7)? >> 6 {
            3 => time(14),
            2 => time(9),
            _ => None,
        };
        return Some((stamp, 9 + *b.get(8)? as usize));
    }
    // MPEG-1.
    let mut at = 6;
    while *b.get(at)? == 0xFF && at < 22 {
        at += 1;
    }
    if b.get(at)? >> 6 == 1 {
        at += 2;
    }
    Some(match b.get(at)? >> 4 {
        3 => (time(at + 5), at + 10),
        2 => (time(at), at + 5),
        _ => (None, at + 1),
    })
}

/// Channels, from the first frame of sound.
fn channels(codec: &str, b: &[u8]) -> u32 {
    let find = |mark: &[u8]| {
        let at = b.windows(mark.len()).position(|w| w == mark)?;
        b.get(at..)
    };
    let of_modes = [2, 1, 2, 3, 3, 4, 4, 5];
    match codec {
        "AC-3" | "E-AC-3" => find(&[0x0B, 0x77]).map_or(0, |b| {
            let id = b.get(5).map_or(0, |b| b >> 3);
            if id > 10 {
                let b = b.get(4).copied().unwrap_or(0);
                return of_modes[(b >> 1 & 7) as usize] + (b & 1) as u32;
            }
            let mut bits = Bits {
                bytes: b.get(6..8).unwrap_or_default().to_vec(),
                at: 0,
            };
            let mode = bits.read(3);
            if mode & 1 == 1 && mode != 1 {
                bits.read(2);
            }
            if mode & 4 != 0 {
                bits.read(2);
            }
            if mode == 2 {
                bits.read(2);
            }
            of_modes[mode as usize] + bits.read(1)
        }),
        "DTS" => find(&[0x7F, 0xFE, 0x80, 0x01]).map_or(0, |b| {
            let mode = number(b, 7, 2) >> 6 & 63;
            match mode {
                0 => 1,
                1..=4 => 2,
                _ => 6,
            }
        }),
        "MP2" => find(&[0xFF]).map_or(0, |b| if number(b, 3, 1) >> 6 == 3 { 1 } else { 2 }),
        "AAC" => find(&[0xFF]).map_or(0, |b| (number(b, 2, 2) >> 6 & 7) as u32),
        _ => 0,
    }
}

struct Track {
    id: u32,
    sound: Option<Sound>,
    language: Option<String>,
}

#[derive(Default)]
struct Transport {
    /// 188, or 192 with a time in front of each.
    packet: usize,
    waiting: Vec<u8>,
    programs: Option<u32>,
    streams: Option<u32>,
    table: Vec<u8>,
    video: Option<u32>,
    lost: u64,
}

/// A stream whose pictures are being counted.
pub(crate) struct Stream {
    kind: Kind,
    /// Bytes that came before what waits.
    passed: u64,
    video: Option<Video>,
    tracks: Vec<Track>,
    locked: bool,
    bytes: u64,
}

enum Kind {
    Program(Vec<u8>),
    Transport(Transport),
}

/// What was found in one.
pub(crate) struct Counted {
    pub frames: Vec<Frame>,
    pub facts: Facts,
    /// How long the stream is.
    pub bytes: u64,
    /// Its bytes are encrypted.
    pub locked: bool,
}

/// How long the packets of a transport stream are, by its first bytes.
pub(crate) fn packets_of(head: &[u8]) -> Option<usize> {
    let fits = |size: usize, first: usize| {
        let marks = (0..5).map(|n| head.get(first + n * size));
        head.len() > first + 4 * size && marks.into_iter().all(|b| b == Some(&0x47))
    };
    match () {
        _ if fits(188, 0) => Some(188),
        _ if fits(192, 4) => Some(192),
        _ => None,
    }
}

pub(crate) fn is_program(head: &[u8]) -> bool {
    // A pack, whose fifth byte says of which kind.
    head.starts_with(&[0, 0, 1, 0xBA]) && head.get(4).is_some_and(|b| b >> 6 == 1 || b >> 4 == 2)
}

impl Stream {
    /// `None` when it is neither kind.
    pub fn new(head: &[u8]) -> Option<Self> {
        let kind = match packets_of(head) {
            Some(packet) => Kind::Transport(Transport {
                packet,
                ..Transport::default()
            }),
            None if is_program(head) => Kind::Program(Vec::new()),
            None => return None,
        };
        Some(Stream {
            kind,
            passed: 0,
            video: None,
            tracks: Vec::new(),
            locked: false,
            bytes: 0,
        })
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.bytes += data.len() as u64;
        let mut kind = std::mem::replace(&mut self.kind, Kind::Program(Vec::new()));
        match &mut kind {
            Kind::Program(waiting) => self.program(waiting, data),
            Kind::Transport(t) => self.transport(t, data),
        }
        self.kind = kind;
    }

    pub fn done(mut self) -> Counted {
        let mut facts = Facts::default();
        let mut frames = Vec::new();
        if let Some(mut video) = self.video.take() {
            video.search(true);
            facts.codec = match video.codec {
                Codec::Mpeg if video.second => "MPEG-2",
                Codec::Mpeg => "MPEG-1",
                Codec::H264 => "H.264",
                Codec::Hevc => "HEVC",
                Codec::Vc1 => "VC-1",
            }
            .into();
            facts.fps = video.fps;
            (facts.width, facts.height) = (video.shape.width, video.shape.height);
            // Marks in something that is no video, or that is encrypted.
            if video.seen_shape {
                frames = video.frames;
            }
        }
        if let Kind::Transport(t) = &self.kind {
            self.locked |= t.lost * 4 > self.passed;
        }
        self.tracks.sort_by_key(|t| t.id);
        for track in self.tracks {
            match track.sound {
                Some(sound) => facts.sounds.push(sound),
                None => facts.subtitles.push(track.language.unwrap_or_default()),
            }
        }
        Counted {
            frames,
            facts,
            bytes: self.bytes,
            locked: self.locked,
        }
    }

    fn program(&mut self, waiting: &mut Vec<u8>, data: &[u8]) {
        waiting.extend_from_slice(data);
        let mut at = 0;
        while let Some(head) = waiting.get(at..at + 14) {
            if head[..3] != [0, 0, 1] || head[3] < 0xB9 {
                // Lost: go to the next pack.
                let next = waiting[at + 1..].windows(4);
                let next = next.into_iter().position(|w| w == [0, 0, 1, 0xBA]);
                at = next.map_or(waiting.len() - 3, |n| at + 1 + n);
                continue;
            }
            let size = match head[3] {
                0xB9 => 4,
                0xBA if head[4] >> 6 == 1 => 14 + (head[13] & 7) as usize,
                0xBA => 12,
                _ => 6 + number(head, 4, 2) as usize,
            };
            let Some(packet) = waiting.get(at..at + size) else {
                break;
            };
            self.packet(packet, self.passed + at as u64);
            at += size;
        }
        waiting.drain(..at);
        self.passed += at as u64;
    }

    /// A packet of a program stream.
    fn packet(&mut self, b: &[u8], at: u64) {
        let kind = b[3];
        if !matches!(kind, 0xBD | 0xC0..=0xEF) {
            return;
        }
        let Some((stamp, start)) = packet_head(b) else {
            return;
        };
        self.locked |= b[6] >> 6 == 2 && b[6] >> 4 & 3 != 0;
        let body = b.get(start..).unwrap_or_default();
        let (id, codec) = match (kind, body.first()) {
            (0xE0..=0xEF, _) => {
                let video = self.video.get_or_insert_with(|| Video::new(Codec::Mpeg));
                video.feed(body, Some((at, stamp)));
                return;
            }
            (0xC0..=0xDF, _) => (kind as u32, Some("MP2")),
            (_, Some(id @ 0x20..=0x3F)) => (0x100 + *id as u32, None),
            (_, Some(id @ 0x80..=0x87)) => (*id as u32, Some("AC-3")),
            (_, Some(id @ 0x88..=0x8F)) => (*id as u32, Some("DTS")),
            (_, Some(id @ 0xA0..=0xA7)) => (*id as u32, Some("PCM")),
            _ => return,
        };
        if !self.tracks.iter().any(|t| t.id == id) {
            self.track(id, codec, None);
        }
        self.hear(id, body);
    }

    fn track(&mut self, id: u32, codec: Option<&str>, language: Option<String>) {
        if self.tracks.len() < TRACKS {
            let sound = codec.map(|codec| Sound {
                codec: codec.into(),
                language: language.clone(),
                ..Sound::default()
            });
            self.tracks.push(Track {
                id,
                sound,
                language,
            });
        }
    }

    fn hear(&mut self, id: u32, body: &[u8]) {
        let track = self.tracks.iter_mut().find(|t| t.id == id);
        if let Some(sound) = track.and_then(|t| t.sound.as_mut()) {
            if sound.channels == 0 {
                sound.channels = channels(&sound.codec, body);
            }
        }
    }

    fn transport(&mut self, t: &mut Transport, data: &[u8]) {
        t.waiting.extend_from_slice(data);
        let (size, before) = (t.packet, t.packet - 188);
        let waiting = std::mem::take(&mut t.waiting);
        let mut at = 0;
        while let Some(packet) = waiting.get(at..at + size) {
            if packet[before] != 0x47 {
                at += 1;
                t.lost += 1;
                continue;
            }
            self.one(t, &packet[before..], self.passed + at as u64);
            at += size;
        }
        self.passed += at as u64;
        t.waiting = waiting[at..].to_vec();
    }

    /// One packet of a transport stream.
    fn one(&mut self, t: &mut Transport, b: &[u8], at: u64) {
        let id = number(b, 1, 2) as u32 & 0x1FFF;
        let begins = b[1] & 0x40 != 0;
        let start = match b[3] >> 4 & 3 {
            1 => 4,
            3 => 5 + b[4] as usize,
            _ => return,
        };
        let Some(body) = b.get(start..) else {
            return;
        };
        if Some(id) == t.video {
            if b[3] >> 6 != 0 {
                self.locked = true;
                return;
            }
            let Some(video) = &mut self.video else {
                return;
            };
            if !begins {
                return video.feed(body, None);
            }
            if let Some((stamp, start)) = packet_head(body) {
                let body = body.get(start..).unwrap_or_default();
                video.feed(body, Some((at, stamp)));
            }
        } else if id == 0 && t.programs.is_none() {
            // Behind a pointer and eight bytes: the first program that is not the network's.
            let from = 1 + body.first().map_or(0, |b| *b as usize) + 8;
            let all = body.get(from..).unwrap_or_default().chunks_exact(4);
            let first = all.into_iter().find(|p| number(p, 0, 2) != 0);
            t.programs = first.map(|p| number(p, 2, 2) as u32 & 0x1FFF);
        } else if Some(id) == t.programs && t.streams.is_none() {
            if begins {
                let from = 1 + body.first().map_or(0, |b| *b as usize);
                t.table = body.get(from..).unwrap_or_default().to_vec();
            } else if !t.table.is_empty() {
                t.table.extend_from_slice(body);
            }
            let size = 3 + (number(&t.table, 1, 2) as usize & 0xFFF);
            if t.table.len() >= size.max(12) {
                t.table.truncate(size);
                let table = std::mem::take(&mut t.table);
                self.streams(t, &table);
                t.streams = Some(id);
            }
        } else if begins && b[3] >> 6 == 0 {
            if let Some((_, start)) = packet_head(body) {
                self.hear(id, body.get(start..).unwrap_or_default());
            }
        }
    }

    /// The table of what is in a program.
    fn streams(&mut self, t: &mut Transport, table: &[u8]) {
        let mut at = 12 + (number(table, 10, 2) as usize & 0xFFF);
        // A checksum of four bytes ends it.
        while at + 9 <= table.len() {
            let id = number(table, at + 1, 2) as u32 & 0x1FFF;
            let more = number(table, at + 3, 2) as usize & 0xFFF;
            let said = table.get(at + 5..at + 5 + more).unwrap_or_default();
            let (mut language, mut private) = (None, None);
            let mut rest = said;
            while let Some(one) = rest.get(1).and_then(|n| rest.get(..2 + *n as usize)) {
                match one[0] {
                    0x0A | 0x59 | 0x56 => {
                        let code = one.get(2..5).unwrap_or_default();
                        let code = String::from_utf8_lossy(code).to_lowercase();
                        let known = code.len() == 3 && code != "und";
                        language = language.or(known.then_some(code));
                        if one[0] != 0x0A {
                            private = Some(None);
                        }
                    }
                    0x6A => private = Some(Some("AC-3")),
                    0x7A => private = Some(Some("E-AC-3")),
                    0x7B => private = Some(Some("DTS")),
                    _ => {}
                }
                rest = &rest[one.len()..];
            }
            let video = match table[at] {
                1 | 2 => Some(Codec::Mpeg),
                0x1B => Some(Codec::H264),
                0x24 => Some(Codec::Hevc),
                0xEA => Some(Codec::Vc1),
                _ => None,
            };
            let track = match table[at] {
                3 | 4 => Some(Some("MP2")),
                0x0F | 0x11 => Some(Some("AAC")),
                0x80 => Some(Some("PCM")),
                0x81 => Some(Some("AC-3")),
                0x84 | 0x87 | 0xA1 => Some(Some("E-AC-3")),
                0x82 | 0x85 | 0x86 | 0xA2 => Some(Some("DTS")),
                0x83 => Some(Some("TrueHD")),
                0x90 | 0x92 => Some(None),
                6 => private,
                _ => None,
            };
            match (video, track) {
                (Some(codec), _) if t.video.is_none() => {
                    t.video = Some(id);
                    self.video = Some(Video::new(codec));
                }
                (None, Some(codec)) => self.track(id, codec, language),
                _ => {}
            }
            at += 5 + more;
        }
    }
}

/// Puts pictures of one or more streams on one clock that begins with the first.
#[derive(Default)]
pub(crate) struct Clock {
    pub pictures: Pictures,
    /// What the stream's clock said at `since`.
    base: Option<(i64, i64)>,
    next: i64,
    end: i64,
}

/// A step on the stream's clock that is none, but another recording.
const JUMP_MS: i64 = 3000;

impl Clock {
    pub fn add(&mut self, frame: &Frame, fps: f64) {
        let at = match (frame.stamp.map(i64::from), self.base) {
            (None, _) => self.next,
            (Some(stamp), Some((base, since)))
                if (stamp - base + since - self.next).abs() <= JUMP_MS =>
            {
                stamp - base + since
            }
            (Some(stamp), _) => {
                self.base = Some((stamp, self.next));
                self.next
            }
        };
        let at = at.max(0);
        self.next = at + (1000.0 / fps.max(1.0)).round() as i64;
        self.end = self.end.max(self.next);
        self.pictures.add(at as u64, frame.bytes.into(), frame.key);
    }

    pub fn duration_ms(&self) -> u64 {
        self.end as u64
    }
}
