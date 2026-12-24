//! Images that do not hold a disk byte for byte: those of virtual machines (VHD, VHDX, VMDK,
//! VDI, QCOW2) and of macOS (DMG, sparse images). [`unpack`] gives a reader of the disk inside,
//! which can be read anywhere without unpacking the rest.
//!
//! All of them are a list of pieces, each left out, stored or compressed. A format is
//! a [`Pieces`], which says where the piece at some place is; [`Disk`] does the rest.
//! Every number comes from the file and is not trusted: tables have a largest size,
//! pieces too, and whatever lies outside the file is an error when it is read.
//!
//! An image that rests on another file (a snapshot, a disk in several parts) says so
//! and is not opened: only this one file is at hand.
//!
//! References: "Virtual Hard Disk Image Format Specification", [MS-VHDX], VMware's
//! "Virtual Disk Format 5.0", QEMU's `docs/interop/qcow2.txt`, VirtualBox's `VDICore.h`,
//! and rusty-backup's `dsk-dmg` for DMG.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};

use anyhow::{bail, ensure, Context, Result};

use crate::source::ReadSeek;

/// The largest piece that is unpacked in memory.
const LARGEST: u64 = 64 << 20;
/// The largest table; it is for a disk of 64 TiB in pieces of 1 MiB.
const TABLE: u64 = 512 << 20;
/// Unpacked pieces kept, together at most this much unless one alone is larger.
const KEPT: usize = 16 << 20;

/// Where a piece of the disk is in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Nowhere,
    Stored(u64),
    Packed { at: u64, len: u64, how: Packing },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packing {
    Zlib,
    Deflate,
    Bzip2,
    Lzfse,
    Xz,
    Adc,
    /// The largest size it may have is `len`; its header says which it has.
    Grain,
}

#[derive(Debug, Clone, Copy)]
struct Piece {
    start: u64,
    len: u64,
    at: At,
}

trait Pieces {
    /// The piece that has the byte at `pos`, which is inside the disk.
    fn find(&mut self, src: &mut dyn ReadSeek, pos: u64) -> io::Result<Piece>;
}

/// The disk inside such a file.
pub struct Disk<'a> {
    src: Box<dyn ReadSeek + 'a>,
    pieces: Box<dyn Pieces + Send>,
    size: u64,
    pos: u64,
    /// Where each begins, latest last.
    kept: VecDeque<(u64, Vec<u8>)>,
    format: &'static str,
}

/// Whether the first bytes are of an image that has to be unpacked, or its description.
pub fn is_packed(head: &[u8]) -> bool {
    let is = |at: usize, mark: &[u8]| head.get(at..at + mark.len()) == Some(mark);
    is(0, b"conectix")
        || is(0, b"vhdxfile")
        || is(0, b"KDMV")
        || is(0, b"# Disk DescriptorFile")
        || is(0, b"QFI\xFB")
        || is(0x40, &VDI)
        || is(0, b"sprs")
        || is(0, b"encrcdsa")
        || is(0, b"2IMG")
        || disk_copy(head).is_some()
}

/// Open the disk inside, or give the reader back when it is a plain image.
pub fn unpack<'a>(
    mut src: Box<dyn ReadSeek + 'a>,
) -> Result<std::result::Result<Disk<'a>, Box<dyn ReadSeek + 'a>>> {
    let len = src.seek(SeekFrom::End(0))?;
    let mut head = vec![0; 512.min(len as usize)];
    at(&mut *src, 0, &mut head)?;
    let mut foot = vec![0; head.len()];
    at(&mut *src, len - foot.len() as u64, &mut foot)?;
    let (format, (size, pieces)) = match &head[..] {
        h if h.starts_with(b"vhdxfile") => ("VHDX", vhdx(&mut *src)?),
        h if h.starts_with(b"KDMV") => ("VMDK", vmdk(&mut *src, h, len)?),
        h if h.starts_with(b"QFI\xFB") => ("QCOW2", qcow2(&mut *src)?),
        h if h.starts_with(b"sprs") => ("sparse image", sparse(&mut *src, len)?),
        h if h.get(0x40..0x44) == Some(&VDI) => ("VDI", vdi(&mut *src, h)?),
        h if h.starts_with(b"# Disk DescriptorFile") => {
            bail!("this file only describes the disk: its data is in other files")
        }
        h if h.starts_with(b"encrcdsa") => bail!("the image is encrypted"),
        h if h.starts_with(b"2IMG") => {
            let (at, long) = (le32(h, 0x18), le32(h, 0x1C));
            // Some programs leave the size out.
            let long = if long == 0 {
                len.saturating_sub(at)
            } else {
                long
            };
            ("2IMG", one(at, long, len)?)
        }
        h if disk_copy(h).is_some() => {
            let (at, long) = disk_copy(h).expect("just seen");
            ("DiskCopy 4.2", one(at, long, len)?)
        }
        _ if foot.starts_with(b"koly") => ("DMG", dmg(&mut *src, &foot, len)?),
        _ if foot.starts_with(b"conectix") && foot[60..64] != [0, 0, 0, 2] => {
            ("VHD", vhd(&mut *src, &foot)?)
        }
        // A fixed VHD is the plain disk, with these 512 bytes behind it.
        _ => return Ok(Err(src)),
    };
    Ok(Ok(Disk {
        src,
        pieces,
        size,
        pos: 0,
        kept: VecDeque::new(),
        format,
    }))
}

impl Disk<'_> {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn format(&self) -> &'static str {
        self.format
    }

    fn unpacked(&mut self, piece: &Piece, at: u64, len: u64, how: Packing) -> io::Result<&[u8]> {
        if !self.kept.iter().any(|(start, _)| *start == piece.start) {
            if piece.len > LARGEST || len > LARGEST {
                return Err(io::Error::other("a piece of the image is too large"));
            }
            let mut packed = Vec::new();
            self.src.seek(SeekFrom::Start(at))?;
            (&mut self.src).take(len).read_to_end(&mut packed)?;
            let data = unpack_piece(&packed, piece.len as usize, how)?;
            let mut held: usize = self.kept.iter().map(|(_, d)| d.len()).sum();
            while held + data.len() > KEPT {
                match self.kept.pop_front() {
                    Some((_, old)) => held -= old.len(),
                    None => break,
                }
            }
            self.kept.push_back((piece.start, data));
        }
        let mut kept = self.kept.iter();
        let found = kept.find(|(start, _)| *start == piece.start);
        Ok(&found.expect("it was just put there").1)
    }
}

impl Read for Disk<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let piece = self.pieces.find(&mut *self.src, self.pos)?;
        let into = self.pos - piece.start;
        let left = (piece.len - into).min(self.size - self.pos);
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let buf = &mut buf[..n];
        match piece.at {
            At::Nowhere => buf.fill(0),
            At::Stored(at) => {
                let from = at.checked_add(into).ok_or_else(beyond)?;
                self.src.seek(SeekFrom::Start(from))?;
                self.src.read_exact(buf)?;
            }
            At::Packed { at, len, how } => {
                let from = into as usize;
                buf.copy_from_slice(&self.unpacked(&piece, at, len, how)?[from..from + n]);
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Disk<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.size.checked_add_signed(n),
        };
        self.pos = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

fn beyond() -> io::Error {
    io::Error::other("the image points outside itself")
}

/// Exactly `size` bytes, zeros behind what was packed when that is less.
fn unpack_piece(packed: &[u8], size: usize, how: Packing) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    let limit = size as u64;
    match how {
        Packing::Zlib => {
            let from = flate2::read::ZlibDecoder::new(packed);
            from.take(limit).read_to_end(&mut out)?;
        }
        Packing::Deflate => {
            // What follows it in its last sector is not part of it.
            let from = flate2::read::DeflateDecoder::new(packed);
            from.take(limit).read_to_end(&mut out)?;
        }
        Packing::Grain => {
            let len = packed.get(8..12).ok_or_else(beyond)?;
            let len = u32::from_le_bytes(len.try_into().expect("four")) as usize;
            let data = packed
                .get(12..12 + len.min(packed.len()))
                .ok_or_else(beyond)?;
            return unpack_piece(data, size, Packing::Zlib);
        }
        Packing::Bzip2 => {
            let from = bzip2::read::MultiBzDecoder::new(packed);
            from.take(limit).read_to_end(&mut out)?;
        }
        Packing::Xz => {
            let mut to = Limited(&mut out, size);
            lzma_rs::xz_decompress(&mut &packed[..], &mut to)
                .map_err(|e| io::Error::other(format!("{e:?}")))?;
        }
        Packing::Lzfse => {
            let mut to = Limited(&mut out, size);
            lzfse_rust::LzfseRingDecoder::default()
                .decode(&mut &packed[..], &mut to)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        Packing::Adc => adc(packed, size, &mut out).ok_or_else(beyond)?,
    }
    out.resize(size, 0);
    Ok(out)
}

/// A piece says how large it is; more than that is not kept.
struct Limited<'a>(&'a mut Vec<u8>, usize);

impl io::Write for Limited<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.0.len() + data.len() > self.1 {
            return Err(beyond());
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Apple Data Compression: runs of bytes, and copies of earlier ones.
fn adc(mut packed: &[u8], size: usize, out: &mut Vec<u8>) -> Option<()> {
    while let (Some((&b, rest)), true) = (packed.split_first(), out.len() < size) {
        let b = b as usize;
        let (len, back, used) = match b {
            0x80.. => {
                let run = rest.get(..b - 0x7F)?;
                out.extend_from_slice(&run[..run.len().min(size - out.len())]);
                packed = &rest[run.len()..];
                continue;
            }
            0x40.. => {
                let far = (*rest.first()? as usize) << 8 | *rest.get(1)? as usize;
                (b - 0x3C, far + 1, 2)
            }
            _ => (
                (b >> 2) + 3,
                ((b & 3) << 8 | *rest.first()? as usize) + 1,
                1,
            ),
        };
        let from = out.len().checked_sub(back)?;
        for i in 0..len.min(size - out.len()) {
            out.push(out[from + i]);
        }
        packed = &rest[used..];
    }
    Some(())
}

// --- reading tables ---------------------------------------------------------

fn at(src: &mut dyn ReadSeek, pos: u64, buf: &mut [u8]) -> Result<()> {
    src.seek(SeekFrom::Start(pos))?;
    src.read_exact(buf).context("the image is cut short")
}

fn table(src: &mut dyn ReadSeek, pos: u64, bytes: u64) -> Result<Vec<u8>> {
    ensure!(bytes <= TABLE, "a table of the image is too large");
    let end = src.seek(SeekFrom::End(0))?;
    let there = pos.checked_add(bytes).is_some_and(|to| to <= end);
    ensure!(there, "the image is cut short");
    let mut out = vec![0; bytes as usize];
    at(src, pos, &mut out)?;
    Ok(out)
}

fn le32(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("four")) as u64
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight"))
}

fn be32(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes(b[at..at + 4].try_into().expect("four")) as u64
}

fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().expect("eight"))
}

type Found = Result<(u64, Box<dyn Pieces + Send>)>;

/// Pieces of one size, each with its place in the file. Zero is none: the header is there.
struct Even {
    piece: u64,
    places: Vec<u64>,
}

impl Pieces for Even {
    fn find(&mut self, _: &mut dyn ReadSeek, pos: u64) -> io::Result<Piece> {
        let i = pos / self.piece;
        Ok(Piece {
            start: i * self.piece,
            len: self.piece,
            at: match self.places.get(i as usize) {
                None | Some(0) => At::Nowhere,
                Some(at) => At::Stored(*at),
            },
        })
    }
}

fn even(size: u64, piece: u64, places: Vec<u64>) -> Found {
    ensure!(
        piece >= 512 && piece.is_multiple_of(512),
        "its pieces have a size that makes no sense"
    );
    Ok((size, Box::new(Even { piece, places })))
}

// --- the formats ------------------------------------------------------------

fn vhd(src: &mut dyn ReadSeek, foot: &[u8]) -> Found {
    ensure!(
        foot[60..64] != [0, 0, 0, 4],
        "it holds only the changes to another disk"
    );
    ensure!(foot[60..64] == [0, 0, 0, 3], "a kind of VHD nobody knows");
    let head = table(src, be64(foot, 16), 1024)?;
    ensure!(
        head.starts_with(b"cxsparse"),
        "its second header is missing"
    );
    let piece = be32(&head, 32);
    let entries = table(src, be64(&head, 16), be32(&head, 28) * 4)?;
    // In front of each piece is a map of the sectors in use; the others are zeros there too.
    let map = (piece / 512).div_ceil(8).div_ceil(512) * 512;
    let places = entries.chunks_exact(4).map(|e| match be32(e, 0) {
        0xFFFF_FFFF => 0,
        sector => sector * 512 + map,
    });
    even(be64(foot, 48), piece, places.collect())
}

const VDI: [u8; 4] = [0x7F, 0x10, 0xDA, 0xBE];

fn vdi(src: &mut dyn ReadSeek, head: &[u8]) -> Found {
    ensure!(le32(head, 0x44) >> 16 == 1, "a version of VDI nobody knows");
    ensure!(
        le32(head, 0x4C) <= 2,
        "it holds only the changes to another disk"
    );
    let (data, piece) = (le32(head, 0x158), le32(head, 0x178));
    let entries = table(src, le32(head, 0x154), le32(head, 0x180) * 4)?;
    let step = piece + le32(head, 0x17C);
    let places = entries.chunks_exact(4).map(|e| match le32(e, 0) {
        0xFFFF_FFFE.. => 0,
        n => data + n * step + le32(head, 0x17C),
    });
    even(le64(head, 0x170), piece, places.collect())
}

/// A GUID as it is stored: its first three fields with the low byte first.
const fn guid(a: u32, b: u16, c: u16, rest: [u8; 8]) -> [u8; 16] {
    let (a, b, c, r) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes(), rest);
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], r[0], r[1], r[2], r[3], r[4], r[5], r[6],
        r[7],
    ]
}

fn vhdx(src: &mut dyn ReadSeek) -> Found {
    const BAT: [u8; 16] = guid(
        0x2DC2_7766,
        0xF623,
        0x4200,
        *b"\x9D\x64\x11\x5E\x9B\xFD\x4A\x08",
    );
    const META: [u8; 16] = guid(
        0x8B7C_A206,
        0x4790,
        0x4B9A,
        *b"\xB8\xFE\x57\x5F\x05\x0F\x88\x6E",
    );
    const FILE: [u8; 16] = guid(
        0xCAA1_6737,
        0xFA36,
        0x4D43,
        *b"\xB3\xB6\x33\xF0\xAA\x44\xE7\x6B",
    );
    const SIZE: [u8; 16] = guid(
        0x2FA5_4224,
        0xCD1B,
        0x4876,
        *b"\xB2\x11\x5D\xBE\xD8\x3B\xF4\xB8",
    );
    const SECTOR: [u8; 16] = guid(
        0x8141_BF1D,
        0xA96F,
        0x4709,
        *b"\xBA\x47\xF2\x33\xA8\xFA\xAB\x5F",
    );
    let mut newest = None;
    for place in [64 << 10, 128 << 10] {
        let head = table(src, place, 4096)?;
        if head.starts_with(b"head") {
            newest = newest.max(Some((le64(&head, 8), head[48..64] != [0; 16])));
        }
    }
    let (_, unwritten) = newest.context("both its headers are missing")?;
    ensure!(
        !unwritten,
        "it was not closed properly: changes are still in its log"
    );
    let mut regions = table(src, 192 << 10, 64 << 10)?;
    if !regions.starts_with(b"regi") {
        regions = table(src, 256 << 10, 64 << 10)?;
    }
    ensure!(
        regions.starts_with(b"regi"),
        "its table of regions is missing"
    );
    let region = |id: &[u8; 16]| {
        let all = regions[16..]
            .chunks_exact(32)
            .take(le32(&regions, 8) as usize);
        let mut all = all.filter(|r| &r[..16] == id);
        all.next().map(|r| (le64(r, 16), le32(r, 24)))
    };
    let (meta_at, meta_len) = region(&META).context("it has no metadata")?;
    let meta = table(src, meta_at, meta_len)?;
    ensure!(meta.starts_with(b"metadata"), "its metadata is damaged");
    let items = u16::from_le_bytes([meta[10], meta[11]]) as usize;
    let item = |id: &[u8; 16]| {
        let mut all = meta[32..].chunks_exact(32).take(items);
        let item = all
            .find(|i| &i[..16] == id)
            .context("its metadata lacks something")?;
        meta.get(le32(item, 16) as usize..)
            .filter(|rest| rest.len() >= 8)
            .context("its metadata is damaged")
    };
    let file = item(&FILE)?;
    ensure!(
        file[4] & 2 == 0,
        "it holds only the changes to another disk"
    );
    let (piece, size, sector) = (
        le32(file, 0),
        le64(item(&SIZE)?, 0),
        le32(item(&SECTOR)?, 0),
    );
    let fits = piece.is_power_of_two() && (1 << 20..=256 << 20).contains(&piece);
    ensure!(
        fits && matches!(sector, 512 | 4096),
        "it has sizes that make no sense"
    );
    // After so many pieces comes an entry of another kind.
    let run = ((sector << 23) / piece) as usize;
    let (at, len) = region(&BAT).context("it has no table of pieces")?;
    let entries = table(src, at, len)?;
    let count = usize::try_from(size.div_ceil(piece))?;
    let mut places = Vec::new();
    for (i, e) in entries.chunks_exact(8).enumerate() {
        if i % (run + 1) == run {
            continue;
        }
        if places.len() == count {
            break;
        }
        let e = le64(e, 0);
        // Six is "all there"; seven is only for changes to another disk.
        places.push(if e & 7 == 6 { e & !0xF_FFFF } else { 0 });
    }
    even(size, piece, places)
}

struct Grains {
    grain: u64,
    /// Grains to a table.
    run: u64,
    tables: Vec<u64>,
    packed: bool,
    kept: Option<(u64, Vec<u8>)>,
}

fn vmdk(src: &mut dyn ReadSeek, head: &[u8], len: u64) -> Found {
    let mut head = head.to_vec();
    if le64(&head, 56) == u64::MAX {
        // Written front to back: the header with the place of the tables comes last.
        head = table(src, len.saturating_sub(1024), 512)?;
        ensure!(head.starts_with(b"KDMV"), "the image is cut short");
    }
    ensure!(
        le64(&head, 28) != 0,
        "it is one of several files of a disk, or was not closed properly"
    );
    let (sectors, grain, run) = (le64(&head, 12), le64(&head, 20), le32(&head, 44));
    let fits =
        grain.is_power_of_two() && (8..=1 << 16).contains(&grain) && (1..=4096).contains(&run);
    ensure!(fits, "it has sizes that make no sense");
    let grain = grain * 512;
    let size = sectors
        .checked_mul(512)
        .context("it has sizes that make no sense")?;
    let place = le64(&head, 56)
        .checked_mul(512)
        .context("the image is cut short")?;
    let entries = table(src, place, size.div_ceil(grain * run) * 4)?;
    Ok((
        size,
        Box::new(Grains {
            grain,
            run,
            tables: entries.chunks_exact(4).map(|e| le32(e, 0) * 512).collect(),
            packed: head[77..79] == [1, 0],
            kept: None,
        }),
    ))
}

impl Pieces for Grains {
    fn find(&mut self, src: &mut dyn ReadSeek, pos: u64) -> io::Result<Piece> {
        let i = pos / self.grain;
        let which = i / self.run;
        let mut piece = Piece {
            start: i * self.grain,
            len: self.grain,
            at: At::Nowhere,
        };
        let Some(place) = self.tables.get(which as usize).filter(|at| **at != 0) else {
            return Ok(piece);
        };
        if self.kept.as_ref().is_none_or(|(kept, _)| *kept != which) {
            let entries = table(src, *place, self.run * 4).map_err(io::Error::other)?;
            self.kept = Some((which, entries));
        }
        let (_, entries) = self.kept.as_ref().expect("just read");
        let sector = le32(entries, (i % self.run) as usize * 4);
        piece.at = match sector {
            // One is "zeros".
            0 | 1 => At::Nowhere,
            _ if self.packed => At::Packed {
                at: sector * 512,
                // Its header, and what does not compress grows a little.
                len: self.grain + self.grain / 8 + 1024,
                how: Packing::Grain,
            },
            _ => At::Stored(sector * 512),
        };
        Ok(piece)
    }
}

struct Clusters {
    cluster: u64,
    tables: Vec<u64>,
    kept: VecDeque<(u64, Vec<u8>)>,
}

/// Tables kept, each for 512 MiB of the disk at the usual size.
const TABLES_KEPT: usize = 16;

fn qcow2(src: &mut dyn ReadSeek) -> Found {
    let head = table(src, 0, 104)?;
    let version = be32(&head, 4);
    ensure!(matches!(version, 2 | 3), "a version of QCOW nobody knows");
    ensure!(
        be64(&head, 8) == 0,
        "it holds only the changes to another disk"
    );
    ensure!(be32(&head, 32) == 0, "the image is encrypted");
    // The first bit is "not closed properly", which damages only its count of what is free.
    let needs = if version == 3 {
        be64(&head, 72) & !1
    } else {
        0
    };
    ensure!(
        needs == 0,
        "it uses a feature of QCOW2 that is not read yet"
    );
    let bits = be32(&head, 20);
    ensure!((9..=21).contains(&bits), "it has sizes that make no sense");
    let entries = table(src, be64(&head, 40), be32(&head, 36) * 8)?;
    Ok((
        be64(&head, 24),
        Box::new(Clusters {
            cluster: 1 << bits,
            tables: entries
                .chunks_exact(8)
                .map(|e| be64(e, 0) & PLACE)
                .collect(),
            kept: VecDeque::new(),
        }),
    ))
}

/// The bits of an entry that are a place in the file.
const PLACE: u64 = 0x00FF_FFFF_FFFF_FE00;

impl Pieces for Clusters {
    fn find(&mut self, src: &mut dyn ReadSeek, pos: u64) -> io::Result<Piece> {
        let (i, run) = (pos / self.cluster, self.cluster / 8);
        let which = i / run;
        let mut piece = Piece {
            start: i * self.cluster,
            len: self.cluster,
            at: At::Nowhere,
        };
        let Some(place) = self.tables.get(which as usize).filter(|at| **at != 0) else {
            return Ok(piece);
        };
        if !self.kept.iter().any(|(kept, _)| *kept == which) {
            let entries = table(src, *place, self.cluster).map_err(io::Error::other)?;
            if self.kept.len() == TABLES_KEPT {
                self.kept.pop_front();
            }
            self.kept.push_back((which, entries));
        }
        let mut kept = self.kept.iter();
        let (_, entries) = kept.find(|(kept, _)| *kept == which).expect("just read");
        let entry = be64(entries, (i % run) as usize * 8);
        piece.at = if entry >> 62 & 1 == 1 {
            // Place and length share the rest, by the size of a cluster.
            let split = 62 - (self.cluster.trailing_zeros() - 8);
            let at = entry & ((1 << split) - 1);
            let sectors = (entry & ((1 << 62) - 1)) >> split;
            At::Packed {
                at,
                len: (sectors + 1) * 512 - at % 512,
                how: Packing::Deflate,
            }
        } else if entry & 1 == 1 || entry & PLACE == 0 {
            At::Nowhere
        } else {
            At::Stored(entry & PLACE)
        };
        Ok(piece)
    }
}

fn sparse(src: &mut dyn ReadSeek, len: u64) -> Found {
    let head = table(src, 0, 4096)?;
    ensure!(
        be32(&head, 4) == 3,
        "a version of sparse image nobody knows"
    );
    let (piece, size) = (be32(&head, 8) * 512, be32(&head, 16) * 512);
    ensure!(piece >= 512, "it has sizes that make no sense");
    // Each entry says which piece of the disk is the next one in the file, counted from one.
    let there = (len - 4096).div_ceil(piece);
    let entries = &head[64..];
    ensure!(
        there <= entries.len() as u64 / 4,
        "a sparse image with this much in it is not read yet"
    );
    let count = usize::try_from(size.div_ceil(piece))?;
    ensure!(
        count as u64 * 8 <= TABLE,
        "a table of the image is too large"
    );
    let mut places = vec![0; count];
    for (n, e) in entries.chunks_exact(4).take(there as usize).enumerate() {
        let which = (be32(e, 0) as usize).checked_sub(1);
        if let Some(place) = which.and_then(|w| places.get_mut(w)) {
            *place = 4096 + n as u64 * piece;
        }
    }
    even(size, piece, places)
}

/// Where the disk is in a DiskCopy 4.2 image, which has a header with a name and checksums.
fn disk_copy(head: &[u8]) -> Option<(u64, u64)> {
    let head = head.get(..84)?;
    let name = head[1..].get(..head[0] as usize)?;
    let named = (1..=63).contains(&name.len()) && name.iter().all(|b| *b >= 0x20);
    let size = be32(head, 64);
    // Floppies of each kind, and 20 MB disks.
    let fits = size > 0 && size.is_multiple_of(512) && size <= 32 << 20;
    (named && fits && head[82..84] == [1, 0]).then_some((84, size))
}

/// The plain disk, somewhere in the file.
fn one(at: u64, size: u64, len: u64) -> Found {
    let inside = at.checked_add(size).is_some_and(|end| end <= len);
    ensure!(inside && size > 0, "the image is cut short");
    let piece = Piece {
        start: 0,
        len: size,
        at: At::Stored(at),
    };
    Ok((size, Box::new(Uneven(vec![piece]))))
}

/// Pieces of any size, in order.
struct Uneven(Vec<Piece>);

impl Pieces for Uneven {
    fn find(&mut self, _: &mut dyn ReadSeek, pos: u64) -> io::Result<Piece> {
        let after = self.0.partition_point(|p| p.start <= pos);
        let before = after.checked_sub(1).map(|i| self.0[i]);
        if let Some(piece) = before.filter(|p| pos - p.start < p.len) {
            return Ok(piece);
        }
        // Between two of them there is nothing.
        let start = before.map_or(0, |p| p.start + p.len);
        let end = self.0.get(after).map_or(u64::MAX, |p| p.start);
        Ok(Piece {
            start,
            len: end - start,
            at: At::Nowhere,
        })
    }
}

fn dmg(src: &mut dyn ReadSeek, foot: &[u8], len: u64) -> Found {
    let (data, list) = (be64(foot, 0x18), be64(foot, 0xD8));
    let list_len = be64(foot, 0xE0);
    ensure!(
        list_len > 0,
        "a DMG from before Mac OS X 10.2 is not read yet"
    );
    ensure!(list_len <= 64 << 20, "its table of contents is too large");
    let list = table(src, list, list_len)?;
    let list = String::from_utf8_lossy(&list);
    let list = list
        .split_once("<key>blkx</key>")
        .context("it has no table of pieces")?;
    let list = list.1.split_once("</array>").map_or(list.1, |(all, _)| all);
    let mut pieces = Vec::new();
    for part in list.split("<data>").skip(1) {
        let text = part.split_once("</data>").map_or(part, |(text, _)| text);
        let part = base64(text).context("its table of pieces is damaged")?;
        ensure!(
            part.starts_with(b"mish") && part.len() >= 204,
            "its table of pieces is damaged"
        );
        let (first, base) = (be64(&part, 8), be64(&part, 24));
        for e in part[204..].chunks_exact(40).take(be32(&part, 200) as usize) {
            let how = match be32(e, 0) {
                0 | 2 => None,
                1 => Some(None),
                0x8000_0004 => Some(Some(Packing::Adc)),
                0x8000_0005 => Some(Some(Packing::Zlib)),
                0x8000_0006 => Some(Some(Packing::Bzip2)),
                0x8000_0007 => Some(Some(Packing::Lzfse)),
                0x8000_0008 => Some(Some(Packing::Xz)),
                // A comment, and the end.
                0x7FFF_FFFE | 0xFFFF_FFFF => continue,
                _ => bail!("it is compressed in a way that is not read yet"),
            };
            let sum = |of: &[u64]| of.iter().try_fold(0u64, |a, b| a.checked_add(*b));
            let start = sum(&[first, be64(e, 8)]).and_then(|s| s.checked_mul(512));
            let size = be64(e, 16).checked_mul(512);
            let (at, packed) = (sum(&[data, base, be64(e, 24)]), be64(e, 32));
            let (Some(start), Some(size), Some(at)) = (start, size, at) else {
                bail!("its table of pieces is damaged");
            };
            ensure!(
                start.checked_add(size).is_some(),
                "its table of pieces is damaged"
            );
            let inside = at.checked_add(packed).is_some_and(|end| end <= len);
            ensure!(how.is_none() || inside, "the image is cut short");
            if size > 0 {
                pieces.push(Piece {
                    start,
                    len: size,
                    at: match how {
                        None => At::Nowhere,
                        Some(None) => At::Stored(at),
                        Some(Some(how)) => At::Packed {
                            at,
                            len: packed,
                            how,
                        },
                    },
                });
            }
        }
    }
    pieces.sort_by_key(|p| p.start);
    let size = pieces.last().map(|p| p.start + p.len);
    let size = size.context("it has no table of pieces")?;
    Ok((size, Box::new(Uneven(pieces))))
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut have) = (0u32, 0);
    for b in text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
    {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | six as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_codings_are_undone() {
        assert_eq!(base64("aGVs\n bG8=").unwrap(), b"hello");
        assert_eq!(base64("a*"), None);
        // "ab", then six bytes from two back, then two from one back.
        let mut out = Vec::new();
        adc(&[0x81, b'a', b'b', 0x0C, 1, 0x40, 0, 0], 10, &mut out).unwrap();
        assert_eq!(
            out,
            b"abababab".iter().chain(b"bb").copied().collect::<Vec<_>>()
        );
        // A copy of what was never there.
        assert_eq!(adc(&[0x0C, 9], 10, &mut Vec::new()), None);
    }
}
