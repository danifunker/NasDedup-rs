//! CHD, MAME's compressed form of a disc or hard disk. It is an archive with one
//! member: the image it was made from, byte for byte, as `chdman extractcd` and
//! `extracthd` write it. So a CHD and its raw image are known to hold the same, and
//! what is on the disc is listed once, with the image.

use std::io::{self, Read};

use anyhow::{bail, Context, Result};
use chd::Chd as File;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};

/// One frame of a CD in a CHD: a sector and its subcode.
const FRAME: usize = 2352 + 96;

/// Every track is filled up to a multiple of this many frames.
const PADDING: u64 = 4;

/// No CHD in use is near it; a damaged header could ask for anything.
const MAX_HUNK: u32 = 16 << 20;

pub struct Chd;

impl Handler for Chd {
    fn id(&self) -> &str {
        "chd"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if head.starts_with(b"MComprHD") {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["chd"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut file = File::open(src, None).context("opening it")?;
        if file.header().hunk_size() > MAX_HUNK || file.header().hunk_size() == 0 {
            bail!("its hunks have a size that makes no sense");
        }
        let mut tracks = Vec::new();
        let mut disc = false;
        // A disc has at most 99 tracks; a damaged list could lead in a circle.
        let refs: Vec<_> = file.metadata_refs().take(1000).collect();
        for r in refs {
            let r = r.context("finding its metadata")?;
            let meta = r.read(file.inner()).context("reading its metadata")?;
            match &meta.metatag.to_be_bytes() {
                b"CHT2" | b"CHTR" => tracks.push(Track::parse(&meta.value)?),
                b"CHGD" | b"CHGT" => bail!("GD-ROM images are not read yet"),
                b"DVD " => disc = true,
                _ => {}
            }
        }
        let logical = file.header().logical_bytes();
        let hunks = Hunks {
            count: file.header().hunk_count(),
            size: file.header().hunk_size() as usize,
            next: 0,
            packed: Vec::new(),
            hunk: file.get_hunksized_buffer(),
            read: usize::MAX,
            file,
        };
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let (ending, size) = match (&tracks[..], disc) {
            ([], true) => ("iso", logical),
            ([], false) => ("img", logical),
            // What was made from an .iso comes out as one.
            ([one], _) if one.sector == 2048 => ("iso", one.bytes()),
            _ => ("bin", tracks.iter().map(Track::bytes).sum()),
        };
        let id = ctx.emit_entry(EntryMeta {
            path: format!("{stem}.{ending}"),
            kind: "file",
            size: Some(size),
            ..EntryMeta::default()
        })?;
        if tracks.is_empty() {
            return ctx.emit_child_stream(id, &mut hunks.take(logical));
        }
        ctx.emit_child_stream(id, &mut Sectors::new(hunks, tracks))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Track {
    frames: u64,
    /// Bytes of each frame that are the sector.
    sector: usize,
    audio: bool,
}

impl Track {
    /// `TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:2912 ...`
    fn parse(text: &[u8]) -> Result<Self> {
        let text = String::from_utf8_lossy(text);
        let field = |name: &str| {
            let mut words = text.split([' ', '\0']);
            words.find_map(|w| w.strip_prefix(name)?.strip_prefix(':'))
        };
        let kind = field("TYPE").context("a track without a type")?;
        let frames = field("FRAMES").and_then(|f| f.parse().ok());
        Ok(Track {
            frames: frames.context("a track without a length")?,
            sector: match kind {
                "MODE1" | "MODE2_FORM1" => 2048,
                "MODE2" | "MODE2_FORM_MIX" => 2336,
                "MODE2_FORM2" => 2324,
                "MODE1_RAW" | "MODE2_RAW" | "AUDIO" => 2352,
                other => bail!("a track of an unknown type, {other}"),
            },
            audio: kind == "AUDIO",
        })
    }

    fn bytes(&self) -> u64 {
        self.frames.saturating_mul(self.sector as u64)
    }
}

/// The decompressed content, front to back.
struct Hunks<F: Read + io::Seek> {
    file: File<F>,
    count: u32,
    size: usize,
    next: u32,
    packed: Vec<u8>,
    hunk: Vec<u8>,
    /// How much of `hunk` was given out.
    read: usize,
}

impl<F: Read + io::Seek> Read for Hunks<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.read >= self.size {
            if self.next >= self.count {
                return Ok(0);
            }
            let read = self
                .file
                .hunk(self.next)
                .and_then(|mut h| h.read_hunk_in(&mut self.packed, &mut self.hunk));
            read.map_err(|e| io::Error::other(format!("block {}: {e}", self.next)))?;
            self.next += 1;
            self.read = 0;
        }
        let n = buf.len().min(self.size - self.read);
        buf[..n].copy_from_slice(&self.hunk[self.read..self.read + n]);
        self.read += n;
        Ok(n)
    }
}

/// The sectors of a CD's tracks without their subcode and padding.
struct Sectors<R> {
    from: R,
    tracks: std::vec::IntoIter<Track>,
    track: Track,
    left: u64,
    frame: Vec<u8>,
    /// What of `frame` is still to be given out.
    ready: std::ops::Range<usize>,
}

impl<R: Read> Sectors<R> {
    fn new(from: R, tracks: Vec<Track>) -> Self {
        Sectors {
            from,
            tracks: tracks.into_iter(),
            track: Track {
                frames: 0,
                sector: 0,
                audio: false,
            },
            left: 0,
            frame: vec![0; FRAME],
            ready: 0..0,
        }
    }
}

impl<R: Read> Read for Sectors<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.ready.is_empty() {
            if self.left == 0 {
                for _ in 0..(PADDING - self.track.frames % PADDING) % PADDING {
                    self.from.read_exact(&mut self.frame)?;
                }
                let Some(next) = self.tracks.next() else {
                    return Ok(0);
                };
                (self.track, self.left) = (next, next.frames);
                continue;
            }
            self.from.read_exact(&mut self.frame)?;
            self.left -= 1;
            if self.track.audio {
                // A CHD has sound with the high byte first, a .bin with the low one.
                for sample in self.frame[..self.track.sector].chunks_exact_mut(2) {
                    sample.swap(0, 1);
                }
            }
            self.ready = 0..self.track.sector;
        }
        let n = buf.len().min(self.ready.len());
        let from = self.ready.start;
        buf[..n].copy_from_slice(&self.frame[from..from + n]);
        self.ready.start += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_is_described_in_words() {
        let text = b"TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:15812 PREGAP:0 PGTYPE:MODE1\0";
        let track = Track::parse(text).unwrap();
        assert_eq!(
            (track.frames, track.sector, track.audio),
            (15812, 2352, true)
        );
        assert!(Track::parse(b"TYPE:NEW FRAMES:1").is_err());
        assert!(Track::parse(b"TYPE:MODE1").is_err());
    }

    #[test]
    fn padding_and_subcode_are_left_out_and_sound_is_turned() {
        let track = |frames, sector, audio| Track {
            frames,
            sector,
            audio,
        };
        // One frame of data and three of padding, then one of sound.
        let mut raw = Vec::new();
        for n in 0..8u8 {
            raw.extend((0..FRAME).map(|i| n * 2 + (i % 2) as u8));
        }
        let tracks = vec![track(1, 2048, false), track(1, 2352, true)];
        let mut out = Vec::new();
        Sectors::new(&raw[..], tracks)
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out.len(), 2048 + 2352);
        assert_eq!((out[0], out[1]), (0, 1));
        assert_eq!((out[2048], out[2049]), (9, 8));
    }
}
