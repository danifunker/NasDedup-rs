//! Optical discs: an ISO 9660 file system, and raw sectors as a `.bin` has them.
//!
//! - **ISO 9660** is read here, straight from its records: names come from Rock
//!   Ridge, else Joliet, else the plain ones without their version. Every file
//!   lies in one piece or a few, so each is read as a slice of the image. Where the disc
//!   has UDF too, that is read instead (`udf.rs`): it has the longer names, and
//!   sometimes everything while ISO 9660 has only a note. The Mac side of a
//!   hybrid disc is a folder of its own beside the rest.
//! - A disc with several sessions counts its sectors from the start of the first, and a
//!   Dreamcast's from the inner part, so an image of the last part alone finds
//!   nothing where it says. How much is missing in front is found out.
//! - **Raw sectors** have 2352 bytes each. Data sectors begin with a mark, so the
//!   tracks can be told apart without the cue sheet, which is another file and
//!   not handed to us: each run of data sectors becomes an image of its user data, as an
//!   `.iso` of the disc would have it, and what lies between is sound.

use std::collections::HashSet;
use std::io::{self, Read, SeekFrom};

use anyhow::{bail, Context, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};

use crate::media_disc::Films;

pub(crate) const SECTOR: u64 = 2048;

/// Folders inside folders; more is a loop in a damaged image.
pub(crate) const MAX_DEPTH: usize = 64;

/// A folder's own records. Real ones have some kilobytes.
const MAX_FOLDER: u64 = 64 << 20;

/// The volume descriptors, at most this many sectors of them.
const DESCRIPTORS: u64 = 32;

pub struct Iso;

impl Handler for Iso {
    fn id(&self) -> &str {
        "iso9660"
    }

    fn version(&self) -> u32 {
        3
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        match head.get(0x8001..0x8006) {
            Some(b"CD001" | b"BEA01") => Confidence::Yes,
            _ => crate::by_extension(name, &["iso"]),
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut films = Films::default();
        if crate::udf::is_there(src) {
            match crate::udf::index(src, &mut films, ctx) {
                Ok(()) => {
                    films.done(ctx)?;
                    return mac_side(src, ctx);
                }
                // Before anything was listed; a limit that was spent ends the next step at once.
                Err(e) => ctx.emit_note(&format!("its UDF side could not be read: {e:#}")),
            }
        }
        self.iso_side(src, &mut films, ctx)?;
        films.done(ctx)?;
        mac_side(src, ctx)
    }
}

/// The part of a hybrid disc that only a Mac sees.
fn mac_side(src: &mut dyn ReadSeek, ctx: &mut dyn IndexCtx) -> Result<()> {
    #[cfg(feature = "rb-disk")]
    crate::image_disk::mac_side(src, ctx)?;
    let _ = (src, ctx);
    Ok(())
}

impl Iso {
    fn iso_side(
        &self,
        src: &mut dyn ReadSeek,
        films: &mut Films,
        ctx: &mut dyn IndexCtx,
    ) -> Result<()> {
        let disc = Disc::open(src)?;
        let mut seen = HashSet::from([disc.root.sector]);
        let mut folders = vec![(disc.root, String::new(), 0)];
        while let Some((folder, path, depth)) = folders.pop() {
            let records = match disc.records(src, &folder) {
                Ok(records) => records,
                Err(e) => {
                    ctx.emit_note(&format!("the folder /{path} could not be read: {e:#}"));
                    continue;
                }
            };
            for file in records {
                let path = match path.is_empty() {
                    true => file.name.clone(),
                    false => format!("{path}/{}", file.name),
                };
                let id = ctx.emit_entry(EntryMeta {
                    path: path.clone(),
                    kind: file.kind,
                    size: (file.kind == "file").then(|| file.size()),
                    mtime_ns: file.mtime_ns,
                    crc32: None,
                    ..EntryMeta::default()
                })?;
                match file.kind {
                    "file" => films.watch(&path, &mut Pieces::new(src, &file.pieces), |file| {
                        ctx.emit_child_stream(id, file)
                    })?,
                    "dir" if depth + 1 >= MAX_DEPTH => ctx.note_entry(id, "nested too deeply"),
                    "dir" => {
                        let at = file.pieces[0];
                        if seen.insert(at.sector) {
                            folders.push((at, path, depth + 1));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// A run of bytes that begins with a sector, or of zeros.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Piece {
    pub sector: Option<u32>,
    pub bytes: u32,
}

struct Record {
    name: String,
    kind: &'static str,
    /// More than one for a file of 4 GiB and larger.
    pieces: Vec<Piece>,
    mtime_ns: Option<i64>,
    /// Another record with the next piece follows.
    goes_on: bool,
}

impl Record {
    fn size(&self) -> u64 {
        self.pieces.iter().map(|p| p.bytes as u64).sum()
    }
}

struct Disc {
    root: Piece,
    joliet: bool,
    /// Bytes Rock Ridge skips at the start of each system use area, if the disc has it.
    rock_ridge: Option<usize>,
    /// Sectors of the disc that come before the image.
    before: u32,
}

fn le32(b: &[u8], at: usize) -> u32 {
    let mut four = [0; 4];
    if let Some(found) = b.get(at..at + 4) {
        four.copy_from_slice(found);
    }
    u32::from_le_bytes(four)
}

fn piece_of(record: &[u8]) -> Piece {
    // Extended attributes, if any, lie in front of the data.
    let before = record.get(1).copied().unwrap_or(0) as u32;
    Piece {
        sector: Some(le32(record, 2).saturating_add(before)),
        bytes: le32(record, 10),
    }
}

impl Disc {
    fn open(src: &mut dyn ReadSeek) -> Result<Self> {
        let (mut plain, mut joliet) = (None, None);
        for n in 16..16 + DESCRIPTORS {
            let mut sector = [0; SECTOR as usize];
            src.seek(SeekFrom::Start(n * SECTOR))?;
            src.read_exact(&mut sector)
                .context("the volume descriptors end too soon")?;
            if &sector[1..6] != b"CD001" || sector[0] == 255 {
                break;
            }
            let root = piece_of(&sector[156..190]);
            match sector[0] {
                1 if plain.is_none() => plain = Some(root),
                // The three escape sequences of UCS-2.
                2 if matches!(&sector[88..91], b"%/@" | b"%/C" | b"%/E") => joliet = Some(root),
                _ => {}
            }
        }
        let Some(root) = plain.or(joliet) else {
            bail!("it has no volume descriptor");
        };
        let mut disc = Disc {
            root,
            joliet: false,
            rock_ridge: None,
            before: 0,
        };
        disc.before = disc.missing(src).unwrap_or(0);
        disc.root = disc.here(disc.root);
        let joliet = joliet.map(|root| disc.here(root));
        // Rock Ridge says so in the root's own first record.
        let first = disc.folder(src, &disc.root).ok();
        let first = first
            .as_deref()
            .and_then(|f| f.get(..f.first().copied()? as usize));
        disc.rock_ridge = first
            .and_then(system_use)
            .filter(|s| s.starts_with(b"SP\x07\x01\xBE\xEF"))
            .map(|s| s[6] as usize);
        if let (None, Some(root)) = (disc.rock_ridge, joliet) {
            (disc.root, disc.joliet) = (root, true);
        }
        Ok(disc)
    }

    /// Where a piece is in this image.
    fn here(&self, mut at: Piece) -> Piece {
        at.sector = at.sector.map(|s| s.wrapping_sub(self.before));
        at
    }

    /// The root's first record is itself: when it is not where it says, look for it.
    fn missing(&self, src: &mut dyn ReadSeek) -> Option<u32> {
        let says = self.root.sector?;
        let mut begins = |n: u64| {
            let mut start = [0; 6];
            let read = src.seek(SeekFrom::Start(n * SECTOR));
            let read = read.and_then(|_| src.read_exact(&mut start));
            read.is_ok() && start[0] >= 34 && le32(&start, 2) == says
        };
        if begins(says as u64) {
            return Some(0);
        }
        let at = (16..4096u32).find(|n| begins(*n as u64))?;
        says.checked_sub(at)
    }

    fn folder(&self, src: &mut dyn ReadSeek, at: &Piece) -> Result<Vec<u8>> {
        if at.bytes as u64 > MAX_FOLDER {
            bail!("its size makes no sense");
        }
        let mut out = Vec::new();
        let sector = at.sector.context("it is not there")?;
        src.seek(SeekFrom::Start(sector as u64 * SECTOR))?;
        src.take(at.bytes as u64).read_to_end(&mut out)?;
        if out.len() != at.bytes as usize {
            bail!("the image ends before it");
        }
        Ok(out)
    }

    fn records(&self, src: &mut dyn ReadSeek, at: &Piece) -> Result<Vec<Record>> {
        let raw = self.folder(src, at)?;
        let mut out: Vec<Record> = Vec::new();
        for sector in raw.chunks(SECTOR as usize) {
            let mut rest = sector;
            // A record never crosses into the next sector; zeros fill up this one.
            while let Some(record) = rest.first().and_then(|n| rest.get(..*n as usize)) {
                if record.len() < 34 {
                    break;
                }
                rest = &rest[record.len()..];
                let Some(name) = record.get(33..33 + record[32] as usize) else {
                    continue;
                };
                // The folder itself and the one above.
                if matches!(name, [0] | [1]) {
                    continue;
                }
                let found = self.record(src, record, name);
                match out.last_mut().filter(|last| last.goes_on) {
                    Some(last) => {
                        last.goes_on = found.goes_on;
                        last.pieces.extend(found.pieces);
                    }
                    None => out.push(found),
                }
            }
        }
        Ok(out)
    }

    fn record(&self, src: &mut dyn ReadSeek, record: &[u8], name: &[u8]) -> Record {
        let flags = record[25];
        let mut kind = if flags & 2 != 0 { "dir" } else { "file" };
        let mut text = if self.joliet {
            let units = name
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]));
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        } else {
            String::from_utf8_lossy(name).into_owned()
        };
        if let Some((before, _version)) = text.rsplit_once(';') {
            // A name without an extension keeps its dot.
            text = before.strip_suffix('.').unwrap_or(before).to_string();
        }
        if let (Some(skip), Some(area)) = (self.rock_ridge, system_use(record)) {
            let more = RockRidge::read(src, area.get(skip..).unwrap_or_default(), self.before);
            if let Some(name) = more.name {
                text = String::from_utf8_lossy(&name).into_owned();
            }
            if more.symlink {
                kind = "symlink";
            }
        }
        Record {
            // It is one name, whatever it holds.
            name: text.replace('/', ":"),
            kind,
            pieces: vec![self.here(piece_of(record))],
            mtime_ns: time_of(&record[18..25]),
            goes_on: flags & 0x80 != 0,
        }
    }
}

/// What follows the name in a record, on an even place.
fn system_use(record: &[u8]) -> Option<&[u8]> {
    let name = *record.get(32)? as usize;
    record.get(33 + name + usize::from(name.is_multiple_of(2))..)
}

#[derive(Default)]
struct RockRidge {
    name: Option<Vec<u8>>,
    symlink: bool,
}

impl RockRidge {
    fn read(src: &mut dyn ReadSeek, area: &[u8], before: u32) -> Self {
        let mut out = RockRidge::default();
        let mut area = area.to_vec();
        // One part of the area may point to the next.
        for _ in 0..16 {
            let mut next = None;
            let mut rest = &area[..];
            while let Some(field) = rest.get(2).and_then(|n| rest.get(..*n as usize)) {
                if field.len() < 4 {
                    break;
                }
                match &field[..2] {
                    // Bits 1 and 2 stand for "." and "..".
                    b"NM" if field.len() > 5 && field[4] & 6 == 0 => {
                        out.name.get_or_insert_default().extend(&field[5..]);
                    }
                    b"SL" => out.symlink = true,
                    b"CE" if field.len() >= 28 => {
                        next = Some((le32(field, 4), le32(field, 12), le32(field, 20)));
                    }
                    b"ST" => break,
                    _ => {}
                }
                rest = &rest[field.len()..];
            }
            let Some((sector, offset, len)) = next.filter(|n| n.2 as u64 <= SECTOR) else {
                break;
            };
            let at = sector.wrapping_sub(before) as u64 * SECTOR + offset as u64;
            area = vec![0; len as usize];
            let read = src
                .seek(SeekFrom::Start(at))
                .and_then(|_| src.read_exact(&mut area));
            if read.is_err() {
                break;
            }
        }
        out
    }
}

/// Seven bytes: years since 1900, month, day, hour, minute, second, and quarters of an hour east.
fn time_of(b: &[u8]) -> Option<i64> {
    let at = |i: usize| b[i] as i64;
    let clock = crate::on_the_clock([1900 + at(0), at(1), at(2)], [at(3), at(4), at(5)])?;
    let east = (b[6] as i8) as i64 * 15 * 60;
    Some(clock - east * 1_000_000_000)
}

/// A file's pieces, one after the other.
pub(crate) struct Pieces<'a> {
    src: &'a mut dyn ReadSeek,
    pieces: &'a [Piece],
    /// How much of the first of them is read.
    done: u64,
}

impl<'a> Pieces<'a> {
    pub(crate) fn new(src: &'a mut dyn ReadSeek, pieces: &'a [Piece]) -> Self {
        Pieces {
            src,
            pieces,
            done: 0,
        }
    }
}

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(piece) = self.pieces.first() {
            let left = piece.bytes as u64 - self.done;
            if left == 0 {
                (self.pieces, self.done) = (&self.pieces[1..], 0);
                continue;
            }
            let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let Some(sector) = piece.sector else {
                buf[..want].fill(0);
                self.done += want as u64;
                return Ok(want);
            };
            let at = sector as u64 * SECTOR + self.done;
            // Where it is already, mostly; then this costs nothing.
            if self.src.stream_position()? != at {
                self.src.seek(SeekFrom::Start(at))?;
            }
            let n = self.src.read(&mut buf[..want])?;
            self.done += n as u64;
            return Ok(n);
        }
        Ok(0)
    }
}

// --- raw sectors ------------------------------------------------------------

const RAW: usize = 2352;

/// How every data sector begins.
const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];

/// More tracks than any disc has.
const MAX_TRACKS: usize = 99;

pub struct RawSectors;

impl Handler for RawSectors {
    fn id(&self) -> &str {
        "raw-disc"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let marked = |n: usize| head.get(n * RAW..n * RAW + 12) == Some(&SYNC[..]);
        if marked(0) && marked(1) && marked(16) {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["bin"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        src.rewind()?;
        let mut tracks = Tracks {
            src,
            sector: [0; RAW],
            waiting: 0,
            data: true,
        };
        tracks.next_sector()?;
        for n in 1.. {
            if tracks.waiting == 0 {
                break;
            }
            if n > MAX_TRACKS {
                bail!("it has more tracks than a disc can have");
            }
            tracks.data = tracks.is_data();
            let path = match tracks.data {
                true => format!("track {n:02}.iso"),
                false => format!("track {n:02}.audio"),
            };
            let id = ctx.emit_entry(EntryMeta {
                path,
                kind: "file",
                ..EntryMeta::default()
            })?;
            ctx.emit_child_stream(id, &mut tracks)?;
        }
        Ok(())
    }
}

/// Reads like one track, up to where the next one begins.
struct Tracks<'a> {
    src: &'a mut dyn ReadSeek,
    sector: [u8; RAW],
    /// Bytes at the end of `sector` that were not given out. A sector that was not begun has all.
    waiting: usize,
    /// The kind of the track being read.
    data: bool,
}

impl Tracks<'_> {
    fn next_sector(&mut self) -> io::Result<()> {
        let mut got = 0;
        while got < RAW {
            match self.src.read(&mut self.sector[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        // The rest of a disc that was cut off is shorter; it goes to the end of the buffer.
        self.sector.copy_within(..got, RAW - got);
        self.waiting = got;
        Ok(())
    }

    fn is_data(&self) -> bool {
        self.waiting == RAW && self.sector.starts_with(&SYNC)
    }

    /// Where the user data of a data sector lies.
    fn user_data(&self) -> std::ops::Range<usize> {
        match self.sector[15] {
            2 => 24..24 + SECTOR as usize,
            _ => 16..16 + SECTOR as usize,
        }
    }
}

impl Read for Tracks<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.waiting == 0 || buf.is_empty() {
            return Ok(0);
        }
        // At the start of a sector it shows whether the track goes on.
        if self.waiting == RAW && self.is_data() != self.data {
            return Ok(0);
        }
        let start = RAW - self.waiting;
        let (from, to) = match self.data {
            true => {
                let user = self.user_data();
                (start.max(user.start), user.end)
            }
            false => (start, RAW),
        };
        let n = buf.len().min(to - from);
        buf[..n].copy_from_slice(&self.sector[from..from + n]);
        if from + n == to {
            self.next_sector()?;
        } else {
            self.waiting = RAW - (from + n);
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_discs_dates_are_read_with_their_time_zone() {
        // 2020-01-02 03:04:05, an hour east.
        let ns = time_of(&[120, 1, 2, 3, 4, 5, 4]).unwrap();
        assert_eq!(ns / 1_000_000_000, 1_577_930_645);
        assert_eq!(time_of(&[70, 1, 1, 0, 0, 0, 0]), Some(0));
        assert_eq!(time_of(&[0; 7]), None);
    }
}
