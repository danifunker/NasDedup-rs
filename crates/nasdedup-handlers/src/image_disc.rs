//! Optical discs: an ISO 9660 file system, and raw sectors as a `.bin` has them.
//!
//! - **ISO 9660** is read here, straight from its records: names come from Rock
//!   Ridge, else Joliet, else the plain ones without their version. Every file
//!   lies in one piece or a few, so each is read as a slice of the image. UDF and
//!   the Mac side of a hybrid disc are not looked at yet.
//! - **Raw sectors** have 2352 bytes each. Data sectors begin with a mark, so the
//!   tracks can be told apart without the cue sheet, which is another file and
//!   not handed to us: each run of data sectors becomes an image of its user data, as an
//!   `.iso` of the disc would have it, and what lies between is sound.

use std::collections::HashSet;
use std::io::{self, Read, SeekFrom};

use anyhow::{bail, Context, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};

const SECTOR: u64 = 2048;

/// Folders inside folders; more is a loop in a damaged image.
const MAX_DEPTH: usize = 64;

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
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        match head.get(0x8001..0x8006) {
            Some(b"CD001") => Confidence::Yes,
            _ => crate::by_extension(name, &["iso"]),
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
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
                })?;
                match file.kind {
                    "file" => ctx.emit_child_stream(id, &mut Pieces::new(src, &file.pieces))?,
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

/// A run of bytes that begins with a sector.
#[derive(Debug, Clone, Copy)]
struct Piece {
    sector: u32,
    bytes: u32,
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
        sector: le32(record, 2).saturating_add(before),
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
        };
        // Rock Ridge says so in the root's own first record.
        let first = disc.folder(src, &root).ok();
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

    fn folder(&self, src: &mut dyn ReadSeek, at: &Piece) -> Result<Vec<u8>> {
        if at.bytes as u64 > MAX_FOLDER {
            bail!("its size makes no sense");
        }
        let mut out = Vec::new();
        src.seek(SeekFrom::Start(at.sector as u64 * SECTOR))?;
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
            let more = RockRidge::read(src, area.get(skip..).unwrap_or_default());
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
            pieces: vec![piece_of(record)],
            mtime_ns: time_of(&record[18..25]),
            goes_on: flags & 0x80 != 0,
        }
    }
}

/// What follows the name in a record, on an even place.
fn system_use(record: &[u8]) -> Option<&[u8]> {
    let name = *record.get(32)? as usize;
    record.get(33 + name + usize::from(name % 2 == 0)..)
}

#[derive(Default)]
struct RockRidge {
    name: Option<Vec<u8>>,
    symlink: bool,
}

impl RockRidge {
    fn read(src: &mut dyn ReadSeek, area: &[u8]) -> Self {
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
            let at = sector as u64 * SECTOR + offset as u64;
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
    let (year, month, day) = (1900 + b[0] as i64, b[1] as i64, b[2] as i64);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Counting years from March puts the leap day at a year's end.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    let clock = (b[3] as i64 * 60 + b[4] as i64) * 60 + b[5] as i64;
    let east = (b[6] as i8) as i64 * 15 * 60;
    Some((days * 86_400 + clock - east) * 1_000_000_000)
}

/// A file's pieces, one after the other.
struct Pieces<'a> {
    src: &'a mut dyn ReadSeek,
    pieces: &'a [Piece],
    /// How much of the first of them is read.
    done: u64,
}

impl<'a> Pieces<'a> {
    fn new(src: &'a mut dyn ReadSeek, pieces: &'a [Piece]) -> Self {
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
            let at = piece.sector as u64 * SECTOR + self.done;
            // Where it is already, mostly; then this costs nothing.
            if self.src.stream_position()? != at {
                self.src.seek(SeekFrom::Start(at))?;
            }
            let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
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
