//! Music: what the tags say, how good the sound is, and what it sounds like.
//!
//! Tags, formats and decoding are the `symphonia` crate's, all in Rust; the fingerprint
//! is Chromaprint's, of the whole song up to [`SECONDS`]: an extended mix often begins like the
//! original. What a format's header leaves open is found
//! here: an MP3 is gone through frame by frame, which gives its true length and average
//! bitrate, whether that varies, and the encoder that signed it.
//!
//! The sound without anything written around it gets a hash of its own, so that two files
//! that differ in their tags alone are known for certain: of MP3 and MP4 it is that of
//! the packed sound; of WAV and FLAC that of the samples, which FLAC keeps in its header.
//!
//! Opus, WMA and others that cannot be decoded here have tags at most and no
//! fingerprint. MIDI and tracker files are no recordings.

use std::io::{self, Read, Seek, SeekFrom};

use anyhow::{Context, Result};
use md5::Md5;
use nasdedup_core::handler::{Confidence, Handler, IndexCtx, Look, LookKind, ReadSeek};
use nasdedup_core::songs::Facts;
use nasdedup_core::{hash::hex, lend};
use rusty_chromaprint::{Configuration, Fingerprinter};
use sha2::{Digest, Sha256};
use symphonia::core::codecs::audio::{well_known as codec, AudioCodecId, VerificationCheck};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error;
use symphonia::core::formats::{probe::Hint, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::StandardTag;

/// So much of a song is decoded and fingerprinted.
const SECONDS: u64 = 20 * 60;
/// Letters kept of a tag.
const TAG: usize = 200;

pub struct Music;

const NAMES: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "wav", "aif", "aiff", "mp2", "caf",
    "wma", "ape", "wv", "mpc", "mka", "alac",
];

impl Handler for Music {
    fn id(&self) -> &str {
        "music"
    }

    fn version(&self) -> u32 {
        2
    }

    fn holds_files(&self) -> bool {
        false
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let named = crate::by_extension(name, NAMES);
        if head.is_empty() || named == Confidence::No {
            return named;
        }
        let is = |at: usize, mark: &[u8]| head.get(at..at + mark.len()) == Some(mark);
        // Two sync bits and a layer; an ID3 tag is on other files than MP3 as well.
        let frame = head[0] == 0xFF && head.get(1).is_some_and(|b| b & 0xE0 == 0xE0 && b & 6 != 0);
        let known = is(0, b"ID3")
            || is(0, b"fLaC")
            || is(0, b"OggS")
            || is(4, b"ftyp")
            || is(8, b"WAVE")
            || is(8, b"AIFF")
            || is(8, b"AIFC")
            || is(0, b"caff")
            || is(0, b"ADIF")
            || is(0, &[0x1A, 0x45, 0xDF, 0xA3])
            || is(0, b"\x30\x26\xB2\x75\x8E\x66\xCF\x11")
            || is(0, b"MAC ")
            || is(0, b"wvpk")
            || is(0, b"MPCK")
            || is(0, b"MP+")
            || frame;
        match known {
            true => Confidence::Yes,
            // Zeros in front, as some recorders leave them.
            false if crate::by_extension(name, &["mp3"]) != Confidence::No => Confidence::Yes,
            false => Confidence::Maybe,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let size = src.seek(SeekFrom::End(0))?;
        let mut facts = Facts::default();
        let mut sound_bytes = size;
        let mut head = [0; 12];
        src.rewind()?;
        let _ = src.read(&mut head)?;
        if let Some(area) = mp3_area(src, size, &head, name)? {
            sound_bytes = area.end - area.start;
            src.seek(SeekFrom::Start(area.start))?;
            let frames = (&mut *src).take(sound_bytes);
            let mut frames = io::BufReader::with_capacity(64 << 10, frames);
            let mut sum = Sha256::new();
            let found = Frames::walk(&mut frames, &mut sum)?;
            if found.count > 0 {
                facts.codec = found.codec.to_string();
                facts.duration_ms = found.ms();
                facts.vbr = found.vbr();
                facts.encoder = found.encoder;
                facts.sample_rate = found.rate;
                facts.channels = found.channels;
                facts.sound = Some(format!("mpeg:{}", hex(&sum.finalize())));
            }
        } else if &head[4..8] == b"ftyp" {
            if let Some((start, len)) = mdat(src, size)? {
                sound_bytes = len;
                src.seek(SeekFrom::Start(start))?;
                let mut sum = Sha256::new();
                io::copy(&mut (&mut *src).take(len), &mut SumTo(&mut sum))?;
                facts.sound = Some(format!("mp4:{}", hex(&sum.finalize())));
            }
        } else if &head[..4] == b"RIFF" && &head[8..] == b"WAVE" {
            if let Some((start, len)) = wav_data(src, size)? {
                sound_bytes = len;
                src.seek(SeekFrom::Start(start))?;
                let mut sum = Md5::new();
                io::copy(&mut (&mut *src).take(len), &mut SumTo(&mut sum))?;
                facts.sound = Some(format!("pcm:{}", hex(&sum.finalize())));
            }
        }
        src.rewind()?;
        let mut print = Vec::new();
        let decoded = lend::reader(src, |src| {
            let src = Lent { src, size };
            listen(src, name, &mut facts, &mut print)
        });
        if ctx.cancelled() {
            return Ok(());
        }
        if let Err(e) = decoded {
            ctx.emit_note(&format!("could not be listened to: {e:#}"));
        }
        if facts.kbps == 0 && facts.duration_ms > 0 {
            facts.kbps = u32::try_from(sound_bytes.saturating_mul(8) / facts.duration_ms)?;
        }
        ctx.emit_look(Look {
            kind: LookKind::Music,
            facts: serde_json::to_string(&facts)?,
            print,
        });
        Ok(())
    }
}

struct Lent {
    src: lend::LentReader,
    size: u64,
}

impl Read for Lent {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.src.read(buf)
    }
}

impl Seek for Lent {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.src.seek(to)
    }
}

impl MediaSource for Lent {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.size)
    }
}

struct SumTo<'a, D>(&'a mut D);

impl<D: Digest> io::Write for SumTo<'_, D> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Tags, format, and the fingerprint.
fn listen(src: Lent, name: &str, facts: &mut Facts, print: &mut Vec<u32>) -> Result<()> {
    let mut hint = Hint::new();
    if let Some((_, ending)) = name.rsplit_once('.') {
        hint.with_extension(&ending.to_ascii_lowercase());
    }
    let stream = MediaSourceStream::new(Box::new(src), Default::default());
    let probe = symphonia::default::get_probe();
    let mut format = probe
        .probe(&hint, stream, Default::default(), Default::default())
        .context("its format is not known")?;
    tags(format.as_mut(), facts);
    let track = format
        .default_track(TrackType::Audio)
        .context("it has no sound")?;
    let id = track.id;
    let Some(CodecParameters::Audio(params)) = track.codec_params.clone() else {
        anyhow::bail!("it has no sound");
    };
    let (codec_name, lossless) = codec_of(params.codec);
    if facts.codec.is_empty() {
        facts.codec = codec_name.to_string();
    }
    facts.lossless = lossless;
    facts.sample_rate = params.sample_rate.unwrap_or(facts.sample_rate);
    facts.channels = match &params.channels {
        Some(channels) => channels.count() as u32,
        None => facts.channels,
    };
    facts.bits = params.bits_per_sample.filter(|_| lossless);
    if let (Some(VerificationCheck::Md5(sum)), true) = (params.verification_check, lossless) {
        // Zeros when the encoder did not know it.
        if sum != [0; 16] {
            facts.sound = Some(format!("pcm:{}", hex(&sum)));
        }
    }
    if facts.duration_ms == 0 {
        let by_time = track.time_base.zip(track.duration);
        let time = by_time.and_then(|(base, long)| base.calc_duration(long));
        let by_frames = track.num_frames.zip(params.sample_rate.filter(|r| *r > 0));
        facts.duration_ms = match (time, by_frames) {
            (Some(time), _) => (time.as_secs_f64() * 1000.0) as u64,
            (None, Some((frames, rate))) => frames.saturating_mul(1000) / rate as u64,
            _ => 0,
        };
    }
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &Default::default())
        .with_context(|| format!("{codec_name} cannot be decoded yet"));
    let mut decoder = decoder?;
    let mut print_of = Fingerprinter::new(&Configuration::preset_test2());
    let mut begun: Option<(u32, u32)> = None;
    let mut heard = 0;
    let mut samples: Vec<i16> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // A stream that goes on as another one, or was cut off.
            Ok(None) | Err(Error::ResetRequired) | Err(Error::IoError(_)) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id != id {
            continue;
        }
        let sound = match decoder.decode(&packet) {
            Ok(sound) => sound,
            // Damage in one place, which a player goes over as well.
            Err(Error::DecodeError(_) | Error::IoError(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let spec = (sound.spec().rate(), sound.spec().channels().count() as u32);
        if spec.0 == 0 || spec.1 == 0 {
            continue;
        }
        match begun {
            None => {
                print_of
                    .start(spec.0, spec.1)
                    .map_err(|_| anyhow::anyhow!("a sample rate that cannot be used"))?;
                begun = Some(spec);
            }
            Some(before) if before != spec => break,
            Some(_) => {}
        }
        sound.copy_to_vec_interleaved(&mut samples);
        print_of.consume(&samples);
        heard += samples.len() as u64 / spec.1 as u64;
        if heard >= SECONDS * spec.0 as u64 {
            break;
        }
    }
    if begun.is_some() {
        print_of.finish();
        *print = print_of.fingerprint().to_vec();
        // Silence has one number throughout, and so would all of it be alike.
        let mut different = print.clone();
        different.sort_unstable();
        different.dedup();
        if different.len() < 20 {
            print.clear();
        }
    }
    Ok(())
}

fn tags(format: &mut dyn FormatReader, facts: &mut Facts) {
    let text = |t: &str| {
        let t: String = t.trim().chars().take(TAG).collect();
        (!t.is_empty()).then_some(t)
    };
    let mut metadata = format.metadata();
    let Some(latest) = metadata.skip_to_latest() else {
        return;
    };
    let whole = latest.media.tags.iter();
    let parts = latest.per_track.iter().flat_map(|t| t.metadata.tags.iter());
    for tag in whole.chain(parts).filter_map(|t| t.std.as_ref()) {
        let number = |n: &u64| u32::try_from(*n).ok();
        // The first that says something counts: a file may have two kinds of tags.
        let (to, value) = match tag {
            StandardTag::TrackTitle(t) => (&mut facts.title, t),
            StandardTag::Artist(t) => (&mut facts.artist, t),
            StandardTag::Album(t) => (&mut facts.album, t),
            StandardTag::AlbumArtist(t) => (&mut facts.album_artist, t),
            StandardTag::Genre(t) => (&mut facts.genre, t),
            StandardTag::Composer(t) => (&mut facts.composer, t),
            StandardTag::Label(t) => (&mut facts.label, t),
            StandardTag::Version(t) | StandardTag::TrackSubtitle(t) => (&mut facts.mix, t),
            StandardTag::Remixer(t) => (&mut facts.remixer, t),
            StandardTag::MusicBrainzRecordingId(t) => (&mut facts.recording_id, t),
            StandardTag::IdentIsrc(t) => (&mut facts.isrc, t),
            StandardTag::Encoder(t) => (&mut facts.encoder, t),
            StandardTag::TrackNumber(n) => {
                facts.track = number(n);
                continue;
            }
            StandardTag::DiscNumber(n) => {
                facts.disc = number(n);
                continue;
            }
            StandardTag::ReleaseYear(y) | StandardTag::RecordingYear(y) => {
                facts.year = Some(*y as u32);
                continue;
            }
            StandardTag::ReleaseDate(d) | StandardTag::RecordingDate(d) => {
                let year = d.get(..4).and_then(|y| y.parse().ok());
                facts.year = facts.year.or(year);
                continue;
            }
            _ => continue,
        };
        *to = to.take().or(text(value));
    }
}

fn codec_of(id: AudioCodecId) -> (&'static str, bool) {
    match id {
        codec::CODEC_ID_MP3 => ("MP3", false),
        codec::CODEC_ID_MP2 => ("MP2", false),
        codec::CODEC_ID_MP1 => ("MP1", false),
        codec::CODEC_ID_AAC => ("AAC", false),
        codec::CODEC_ID_ALAC => ("ALAC", true),
        codec::CODEC_ID_FLAC => ("FLAC", true),
        codec::CODEC_ID_VORBIS => ("Vorbis", false),
        codec::CODEC_ID_OPUS => ("Opus", false),
        codec::CODEC_ID_AC3 => ("AC-3", false),
        codec::CODEC_ID_EAC3 => ("E-AC-3", false),
        codec::CODEC_ID_DCA => ("DTS", false),
        codec::CODEC_ID_WMA => ("WMA", false),
        codec::CODEC_ID_WAVPACK => ("WavPack", true),
        codec::CODEC_ID_MONKEYS_AUDIO => ("Monkey's Audio", true),
        codec::CODEC_ID_ADPCM_MS | codec::CODEC_ID_ADPCM_IMA_WAV => ("ADPCM", false),
        codec::CODEC_ID_PCM_ALAW | codec::CODEC_ID_PCM_MULAW => ("PCM, 8 bits", false),
        _ => ("PCM", true),
    }
}

// --- MP3 ----------------------------------------------------------------------

/// Where the frames lie, between the tags at both ends; `None` when it is no MP3.
fn mp3_area(
    src: &mut dyn ReadSeek,
    size: u64,
    head: &[u8; 12],
    name: &str,
) -> Result<Option<std::ops::Range<u64>>> {
    let named = crate::by_extension(name, &["mp3", "mp2"]) != Confidence::No;
    if !named || head.starts_with(b"fLaC") || head.starts_with(b"RIFF") || &head[4..8] == b"ftyp" {
        return Ok(None);
    }
    let mut at = |pos: u64, buf: &mut [u8]| -> io::Result<bool> {
        if pos + buf.len() as u64 > size {
            return Ok(false);
        }
        src.seek(SeekFrom::Start(pos))?;
        src.read_exact(buf)?;
        Ok(true)
    };
    let (mut start, mut end) = (0, size);
    let mut tag = [0; 10];
    // Some programs add one tag in front of another.
    for _ in 0..8 {
        if !at(start, &mut tag)? || &tag[..3] != b"ID3" {
            break;
        }
        let long = tag[6..]
            .iter()
            .fold(0u64, |n, b| n << 7 | (b & 0x7F) as u64);
        start += 10 + long + if tag[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let start = start.min(size);
    for _ in 0..4 {
        let mut old = [0; 3];
        if end >= start + 128 && at(end - 128, &mut old)? && &old == b"TAG" {
            end -= 128;
            continue;
        }
        let mut ape = [0; 32];
        if end >= start + 32 && at(end - 32, &mut ape)? && ape.starts_with(b"APETAGEX") {
            let long = u32::from_le_bytes([ape[12], ape[13], ape[14], ape[15]]) as u64;
            let header = if ape[23] & 0x80 != 0 { 32 } else { 0 };
            end = end.saturating_sub(long + header).max(start);
            continue;
        }
        break;
    }
    Ok(Some(start..end))
}

#[derive(Default)]
struct Frames {
    codec: &'static str,
    count: u64,
    /// Samples of each frame, summed up.
    samples: u64,
    rate: u32,
    channels: u32,
    least: u32,
    most: u32,
    /// What an extra first frame says; it holds no sound.
    said_vbr: Option<bool>,
    encoder: Option<String>,
}

struct Frame {
    layer: u8,
    kbps: u32,
    rate: u32,
    samples: u32,
    bytes: usize,
    channels: u32,
}

impl Frame {
    fn parse(h: [u8; 4]) -> Option<Self> {
        // For MPEG 1, layers 1 to 3, then MPEG 2, layer 1 and the others.
        const KBPS: [[u32; 15]; 5] = [
            [
                0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
            ],
            [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
            ],
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ],
            [
                0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
            ],
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        ];
        if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
            return None;
        }
        let first = match h[1] >> 3 & 3 {
            3 => true,
            1 => return None,
            _ => false,
        };
        let half = h[1] >> 3 & 3 == 0;
        let layer = 4 - (h[1] >> 1 & 3);
        let (rate, bits) = (h[2] >> 2 & 3, (h[2] >> 4) as usize);
        if layer == 4 || rate == 3 || bits == 0 || bits == 15 {
            return None;
        }
        let table = match (first, layer) {
            (true, l) => l as usize - 1,
            (false, 1) => 3,
            (false, _) => 4,
        };
        let kbps = KBPS[table][bits];
        let rate = [44_100, 48_000, 32_000][rate as usize] >> (!first as u32 + half as u32);
        let padding = (h[2] >> 1 & 1) as u32;
        let samples = match (layer, first) {
            (1, _) => 384,
            (3, false) => 576,
            _ => 1152,
        };
        let bytes = match layer {
            1 => (12 * kbps * 1000 / rate + padding) * 4,
            _ => samples / 8 * kbps * 1000 / rate + padding,
        };
        Some(Frame {
            layer,
            kbps,
            rate,
            samples,
            bytes: bytes as usize,
            channels: if h[3] >> 6 == 3 { 1 } else { 2 },
        })
    }
}

impl Frames {
    /// Goes through all frames and sums up those that hold sound. The first one may only describe
    /// the rest, and is written anew by programs that change nothing but a tag.
    fn walk(src: &mut impl Read, sum: &mut Sha256) -> Result<Self> {
        let mut out = Frames::default();
        let mut head = [0; 4];
        let mut body = Vec::new();
        if src.read_exact(&mut head).is_err() {
            return Ok(out);
        }
        loop {
            // Another rate or layer than before is no frame but bytes that look like one.
            let frame = Frame::parse(head)
                .filter(|f| out.count == 0 || (f.rate == out.rate && layer(f.layer) == out.codec));
            let Some(frame) = frame else {
                let mut next = [0];
                if src.read(&mut next)? == 0 {
                    return Ok(out);
                }
                head = [head[1], head[2], head[3], next[0]];
                continue;
            };
            body.clear();
            let more = frame.bytes.saturating_sub(4) as u64;
            let there = src.take(more).read_to_end(&mut body)? as u64 == more;
            let extra = out.count == 0 && out.said_vbr.is_none() && out.first(&body);
            if !extra {
                sum.update(head);
                sum.update(&body);
                out.codec = layer(frame.layer);
                out.rate = frame.rate;
                out.channels = frame.channels;
                out.count += 1;
                out.samples += frame.samples as u64;
                out.most = out.most.max(frame.kbps);
                out.least = match out.count {
                    1 => frame.kbps,
                    _ => out.least.min(frame.kbps),
                };
            }
            if !there || src.read_exact(&mut head).is_err() {
                return Ok(out);
            }
        }
    }

    /// Whether this first frame only describes the rest.
    fn first(&mut self, body: &[u8]) -> bool {
        let head = &body[..body.len().min(200)];
        let find = |mark: &[u8]| head.windows(mark.len()).position(|w| w == mark);
        let (at, vbr) = match (find(b"Xing"), find(b"Info"), find(b"VBRI")) {
            (Some(at), _, _) => (at, true),
            (_, Some(at), _) => (at, false),
            (_, _, Some(at)) => (at, true),
            _ => return false,
        };
        self.said_vbr = Some(vbr);
        // Behind the marks, four numbers and a table of a hundred bytes, all of which are optional.
        let flags = body.get(at + 7).copied().unwrap_or(0);
        let sizes = [4, 4, 100, 4];
        let skip = (0..4).filter(|i| flags >> i & 1 == 1).map(|i| sizes[i]);
        let signed = at + 8 + skip.sum::<usize>();
        let name = body.get(signed..signed + 9).unwrap_or_default();
        let name: String = name
            .iter()
            .take_while(|b| b.is_ascii_graphic() || **b == b' ')
            .map(|b| *b as char)
            .collect();
        let name = name.trim();
        if name.len() >= 4 && name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            self.encoder = Some(name.to_string());
        }
        true
    }

    fn vbr(&self) -> bool {
        self.said_vbr == Some(true) || self.least != self.most
    }

    fn ms(&self) -> u64 {
        self.samples * 1000 / (self.rate.max(1) as u64)
    }
}

fn layer(n: u8) -> &'static str {
    match n {
        1 => "MP1",
        2 => "MP2",
        _ => "MP3",
    }
}

// --- MP4 and WAV ----------------------------------------------------------------

/// Where an MP4 has its sound.
fn mdat(src: &mut dyn ReadSeek, size: u64) -> Result<Option<(u64, u64)>> {
    let mut at = 0u64;
    for _ in 0..1000 {
        if at + 16 > size {
            return Ok(None);
        }
        let mut head = [0; 16];
        src.seek(SeekFrom::Start(at))?;
        src.read_exact(&mut head)?;
        let short = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let (skip, long) = match short {
            1 => (
                16,
                u64::from_be_bytes(head[8..16].try_into().expect("eight")),
            ),
            0 => (8, size - at),
            n => (8, n),
        };
        if long < skip {
            return Ok(None);
        }
        if &head[4..8] == b"mdat" {
            let end = at.saturating_add(long).min(size);
            return Ok(Some((at + skip, end - at - skip)));
        }
        let Some(next) = at.checked_add(long) else {
            return Ok(None);
        };
        at = next;
    }
    Ok(None)
}

fn wav_data(src: &mut dyn ReadSeek, size: u64) -> Result<Option<(u64, u64)>> {
    let mut at = 12;
    for _ in 0..1000 {
        if at + 8 > size {
            return Ok(None);
        }
        let mut head = [0; 8];
        src.seek(SeekFrom::Start(at))?;
        src.read_exact(&mut head)?;
        let long = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;
        if &head[..4] == b"data" {
            return Ok(Some((at + 8, long.min(size - at - 8))));
        }
        at += 8 + long + long % 2;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of 128 kbps at 44.1 kHz.
    fn frames(count: usize) -> Vec<u8> {
        let mut one = vec![0xFF, 0xFB, 0x90, 0x44];
        one.resize(417, 0x55);
        one.repeat(count)
    }

    #[test]
    fn an_mp3_is_measured_by_its_frames() {
        let mut first = frames(1);
        first[36..40].copy_from_slice(b"Info");
        first[43] = 15;
        first[156..165].copy_from_slice(b"LAME3.100");
        // Something between two frames that is none.
        let all = [first, frames(10), b"junk\xFF\xFF".to_vec(), frames(28)].concat();
        let found = Frames::walk(&mut &all[..], &mut Sha256::new()).unwrap();
        assert_eq!((found.count, found.rate, found.channels), (38, 44_100, 2));
        assert_eq!((found.ms(), found.vbr(), found.most), (992, false, 128));
        assert_eq!(found.encoder.as_deref(), Some("LAME3.100"));
    }

    #[test]
    fn tags_at_both_ends_are_no_sound() {
        let sound = frames(3);
        let mut file = b"ID3\x04\0\0\0\0\x01\x00".to_vec();
        file.resize(10 + 128, 7);
        let start = file.len() as u64;
        file.extend(&sound);
        let end = file.len() as u64;
        let mut ape = b"APETAGEX".to_vec();
        ape.extend([0xD0, 7, 0, 0, 40, 0, 0, 0]);
        ape.resize(32, 0);
        file.extend([b"8 bytes ", &ape[..]].concat());
        file.extend(b"TAG");
        file.resize(file.len() + 125, 0);
        let size = file.len() as u64;
        let head = file[..12].try_into().unwrap();
        let mut file = io::Cursor::new(file);
        let area = mp3_area(&mut file, size, &head, "a.mp3").unwrap();
        assert_eq!(area, Some(start..end));
    }
}
