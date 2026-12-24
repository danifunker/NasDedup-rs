//! UDF, the file system of DVDs, Blu-ray discs and Windows' own installation discs, read
//! straight from its descriptors (ECMA-167 and OSTA UDF 1.02 to 2.60).
//!
//! What a file entry says is where its pieces are, by partition; a partition may be a
//! plain run of sectors, a file on another one (the metadata partition of Blu-ray), or
//! a table of moved sectors (discs written in several goes). Every number is taken from
//! the disc and not trusted: lists have a largest size, and folders that lead back to
//! themselves are entered once.

use std::collections::HashSet;
use std::io::SeekFrom;

use anyhow::{bail, ensure, Context, Result};
use nasdedup_core::handler::{EntryMeta, IndexCtx, ReadSeek};

use crate::image_disc::{Piece, Pieces, MAX_DEPTH, SECTOR};
use crate::media_disc::Films;

/// A folder, or the list of a file's pieces, in memory.
const LARGEST: u64 = 64 << 20;
/// Pieces of one file.
const MAX_PIECES: usize = 1 << 20;

/// Whether the disc says that it has UDF, in the sectors after the first sixteen.
pub fn is_there(src: &mut dyn ReadSeek) -> bool {
    (16..48).any(|n| {
        let mark = sector(src, n).map(|s| s[1..6].to_vec());
        mark.is_ok_and(|m| m == b"NSR02" || m == b"NSR03")
    })
}

enum Partition {
    /// Its first sector.
    Plain(u64),
    /// The pieces of the file that it is.
    File(Vec<Piece>),
    /// Where each sector is now, on the partition that begins there.
    Moved(u64, Vec<u32>),
}

struct Udf {
    partitions: Vec<Partition>,
}

/// A place on a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Place {
    block: u32,
    partition: u16,
}

/// What a file entry says.
struct Node {
    kind: u8,
    size: u64,
    mtime_ns: Option<i64>,
    created_ns: Option<i64>,
    body: Body,
}

enum Body {
    /// Small files lie in the entry itself.
    Here(Vec<u8>),
    There(Vec<Piece>),
}

fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn le32(b: &[u8], at: usize) -> u32 {
    let four = b.get(at..at + 4).and_then(|b| b.try_into().ok());
    four.map_or(0, u32::from_le_bytes)
}

fn le64(b: &[u8], at: usize) -> u64 {
    le32(b, at) as u64 | (le32(b, at + 4) as u64) << 32
}

fn place(b: &[u8], at: usize) -> Place {
    Place {
        block: le32(b, at + 4),
        partition: le16(b, at + 8),
    }
}

fn read_at(src: &mut dyn ReadSeek, at: u64, len: u64) -> Result<Vec<u8>> {
    ensure!(len <= LARGEST, "a list on the disc is too large");
    let mut out = Vec::new();
    src.seek(SeekFrom::Start(at))?;
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut *src, len), &mut out)?;
    ensure!(out.len() as u64 == len, "the image ends too soon");
    Ok(out)
}

fn sector(src: &mut dyn ReadSeek, n: u64) -> Result<Vec<u8>> {
    read_at(src, n.saturating_mul(SECTOR), SECTOR)
}

/// List everything on the disc.
pub fn index(src: &mut dyn ReadSeek, films: &mut Films, ctx: &mut dyn IndexCtx) -> Result<()> {
    let (udf, root) = Udf::open(src)?;
    let mut entered = HashSet::from([root]);
    let mut folders = vec![(root, String::new(), 0)];
    while let Some((folder, path, depth)) = folders.pop() {
        let files = match udf.folder(src, folder) {
            Ok(files) => files,
            Err(e) if depth == 0 => return Err(e.context("reading the first folder")),
            Err(e) => {
                ctx.emit_note(&format!("the folder /{path} could not be read: {e:#}"));
                continue;
            }
        };
        for (name, at) in files {
            let path = match path.is_empty() {
                true => name,
                false => format!("{path}/{name}"),
            };
            let node = match udf.node(src, at) {
                Ok(node) => node,
                Err(e) => {
                    ctx.emit_note(&format!("/{path} could not be read: {e:#}"));
                    continue;
                }
            };
            let kind = match node.kind {
                4 => "dir",
                12 => "symlink",
                // Files, and the kinds that are for sound and pictures.
                0 | 5 | 249 => "file",
                _ => continue,
            };
            let id = ctx.emit_entry(EntryMeta {
                path: path.clone(),
                kind,
                size: (kind == "file").then_some(node.size),
                mtime_ns: node.mtime_ns,
                created_ns: node.created_ns,
                ..EntryMeta::default()
            })?;
            match (kind, node.body) {
                ("file", Body::Here(data)) => films.watch(&path, &mut &data[..], |file| {
                    ctx.emit_child_stream(id, file)
                })?,
                ("file", Body::There(pieces)) => {
                    films.watch(&path, &mut Pieces::new(src, &pieces), |file| {
                        ctx.emit_child_stream(id, file)
                    })?;
                }
                ("dir", _) if depth + 1 >= MAX_DEPTH => ctx.note_entry(id, "nested too deeply"),
                ("dir", _) if entered.insert(at) => folders.push((at, path, depth + 1)),
                _ => {}
            }
        }
    }
    Ok(())
}

impl Udf {
    fn open(src: &mut dyn ReadSeek) -> Result<(Self, Place)> {
        let sectors = src.seek(SeekFrom::End(0))? / SECTOR;
        // The start of everything is at one of these places.
        let anchors = [
            256,
            sectors.saturating_sub(257),
            sectors.saturating_sub(1),
            512,
        ];
        let mut found = anchors.into_iter().filter_map(|n| sector(src, n).ok());
        let anchor = found.find(|s| le16(s, 0) == 2);
        let anchor = anchor.context("UDF's anchor is missing")?;
        let (len, first) = (le32(&anchor, 16) as u64, le32(&anchor, 20) as u64);
        let mut plain = Vec::new();
        let mut volume = None;
        for n in 0..(len / SECTOR).min(256) {
            let d = sector(src, first + n)?;
            match le16(&d, 0) {
                5 => plain.push((le16(&d, 22), le32(&d, 188) as u64)),
                6 => volume = Some(d),
                8 => break,
                _ => {}
            }
        }
        let volume = volume.context("UDF's volume is not described")?;
        ensure!(
            le32(&volume, 212) as u64 == SECTOR,
            "its sectors have an unusual size"
        );
        let mut udf = Udf {
            partitions: Vec::new(),
        };
        let mut maps = volume.get(440..).unwrap_or_default();
        for _ in 0..le32(&volume, 268).min(16) {
            let len = maps.get(1).copied().unwrap_or(0) as usize;
            let map = maps.get(..len).filter(|m| m.len() >= 6);
            let map = map.context("UDF's partitions are not described")?;
            maps = &maps[len..];
            let number = le16(map, if map[0] == 1 { 4 } else { 38 });
            let start = plain.iter().find(|(n, _)| *n == number).map(|(_, at)| *at);
            let start = start.context("one of UDF's partitions is missing")?;
            let kind = map.get(5..28).unwrap_or_default();
            let partition = if map[0] == 1 || kind.starts_with(b"*UDF Sparable") {
                // Moved sectors only matter on a damaged rewritable disc.
                Partition::Plain(start)
            } else if kind.starts_with(b"*UDF Metadata") {
                let plain = Udf {
                    partitions: vec![Partition::Plain(start)],
                };
                let whole = |at: usize| Place {
                    block: le32(map, at),
                    partition: 0,
                };
                let node = plain.node(src, whole(40));
                let node = node.or_else(|_| plain.node(src, whole(44)))?;
                match node.body {
                    Body::There(pieces) => Partition::File(pieces),
                    Body::Here(_) => bail!("UDF's metadata is damaged"),
                }
            } else if kind.starts_with(b"*UDF Virtual") {
                Partition::Moved(start, moved(src, start, sectors)?)
            } else {
                bail!("a kind of partition that is not read yet");
            };
            udf.partitions.push(partition);
        }
        let set = udf.block(src, place(&volume, 248))?;
        ensure!(le16(&set, 0) == 256, "UDF's first folder is not described");
        Ok((udf, place(&set, 400)))
    }

    /// The sector on the disc.
    fn sector_of(&self, at: Place) -> Result<u64> {
        let partition = self.partitions.get(at.partition as usize);
        let block = at.block as u64;
        match partition.context("a partition that is not there")? {
            Partition::Plain(start) => Ok(start + block),
            Partition::Moved(start, table) => {
                let now = table.get(at.block as usize).copied().unwrap_or(u32::MAX);
                ensure!(now != u32::MAX, "a sector that is not there");
                Ok(start + now as u64)
            }
            Partition::File(pieces) => {
                let mut left = block;
                for p in pieces {
                    let here = (p.bytes as u64).div_ceil(SECTOR);
                    if left < here {
                        return Ok(p.sector.context("a sector that is not there")? as u64 + left);
                    }
                    left -= here;
                }
                bail!("a sector that is not there")
            }
        }
    }

    fn block(&self, src: &mut dyn ReadSeek, at: Place) -> Result<Vec<u8>> {
        sector(src, self.sector_of(at)?)
    }

    fn node(&self, src: &mut dyn ReadSeek, at: Place) -> Result<Node> {
        let e = self.block(src, at)?;
        // The longer form has more dates.
        let (mtime, created, rest) = match le16(&e, 0) {
            261 => (84, None, 168),
            266 => (92, Some(104), 208),
            _ => bail!("its entry is damaged"),
        };
        let start = rest + 8 + le32(&e, rest) as usize;
        let list = start.checked_add(le32(&e, rest + 4) as usize);
        let list = list.and_then(|end| e.get(start..end));
        let list = list.context("its entry is damaged")?;
        let form = le16(&e, 34) & 7;
        let size = le64(&e, 56);
        Ok(Node {
            kind: e[27],
            size,
            mtime_ns: time_of(&e[mtime..mtime + 12]),
            created_ns: created.and_then(|at| time_of(&e[at..at + 12])),
            body: match form {
                3 => Body::Here(list[..list.len().min(size as usize)].to_vec()),
                0 | 1 => Body::There(self.pieces(src, list.to_vec(), form, at.partition, size)?),
                _ => bail!("its pieces are listed in a way that is not read yet"),
            },
        })
    }

    fn pieces(
        &self,
        src: &mut dyn ReadSeek,
        mut list: Vec<u8>,
        form: u16,
        partition: u16,
        size: u64,
    ) -> Result<Vec<Piece>> {
        let step = if form == 0 { 8 } else { 16 };
        let mut out: Vec<Piece> = Vec::new();
        let mut left = size;
        // Each list may name another one that goes on.
        for _ in 0..4096 {
            let mut next = None;
            for d in list.chunks_exact(step) {
                let (len, kind) = (le32(d, 0) & 0x3FFF_FFFF, le32(d, 0) >> 30);
                if len == 0 || left == 0 {
                    break;
                }
                let at = Place {
                    block: le32(d, 4),
                    partition: if form == 0 { partition } else { le16(d, 8) },
                };
                if kind == 3 {
                    next = Some(at);
                    break;
                }
                ensure!(out.len() < MAX_PIECES, "it is in too many pieces");
                let bytes = u64::from(len).min(left) as u32;
                left -= bytes as u64;
                // One that was never written is zeros.
                let sector = match kind {
                    0 => Some(u32::try_from(self.sector_of(at)?)?),
                    _ => None,
                };
                out.push(Piece { sector, bytes });
            }
            let Some(at) = next else {
                return Ok(out);
            };
            let more = self.block(src, at)?;
            ensure!(le16(&more, 0) == 258, "the list of its pieces is damaged");
            let end = 24usize.saturating_add(le32(&more, 20) as usize);
            list = more[24..end.min(more.len())].to_vec();
        }
        bail!("the list of its pieces has no end")
    }

    /// The names in a folder, and where each entry is.
    fn folder(&self, src: &mut dyn ReadSeek, at: Place) -> Result<Vec<(String, Place)>> {
        let node = self.node(src, at)?;
        ensure!(node.size <= LARGEST, "the folder is too large");
        let list = match node.body {
            Body::Here(data) => data,
            Body::There(pieces) => {
                let mut out = Vec::new();
                std::io::Read::read_to_end(&mut Pieces::new(src, &pieces), &mut out)?;
                out
            }
        };
        let mut out = Vec::new();
        let mut rest = &list[..];
        while rest.len() >= 38 && le16(rest, 0) == 257 {
            let (flags, name_len) = (rest[18], rest[19] as usize);
            let from = 38 + le16(rest, 36) as usize;
            let Some(name) = rest.get(from..from + name_len) else {
                bail!("the folder is damaged");
            };
            // Removed ones, and the way back up.
            if flags & (4 | 8) == 0 {
                out.push((name_of(name).replace('/', ":"), place(rest, 20)));
            }
            rest = rest
                .get((from + name_len).next_multiple_of(4)..)
                .unwrap_or_default();
        }
        Ok(out)
    }
}

/// The table of moved sectors is the last thing written.
fn moved(src: &mut dyn ReadSeek, start: u64, sectors: u64) -> Result<Vec<u32>> {
    let plain = Udf {
        partitions: vec![Partition::Plain(start)],
    };
    for back in 1..=64.min(sectors) {
        let n = sectors - back;
        let Ok(e) = sector(src, n) else {
            continue;
        };
        if !matches!(le16(&e, 0), 261 | 266) || e[27] != 248 || n < start {
            continue;
        }
        let at = Place {
            block: u32::try_from(n - start)?,
            partition: 0,
        };
        let node = plain.node(src, at)?;
        ensure!(node.size <= LARGEST, "UDF's table of sectors is too large");
        let table = match node.body {
            Body::Here(data) => data,
            Body::There(pieces) => {
                let mut out = Vec::new();
                std::io::Read::read_to_end(&mut Pieces::new(src, &pieces), &mut out)?;
                out
            }
        };
        let entries = table.get(le16(&table, 0) as usize..).unwrap_or_default();
        return Ok(entries.chunks_exact(4).map(|e| le32(e, 0)).collect());
    }
    bail!("UDF's table of sectors is missing")
}

/// The first byte says how wide a letter is.
fn name_of(b: &[u8]) -> String {
    match b.split_first() {
        Some((8, letters)) => letters.iter().map(|b| *b as char).collect(),
        Some((16, units)) => {
            let units = units
                .chunks_exact(2)
                .map(|u| u16::from_be_bytes([u[0], u[1]]));
            let letters = char::decode_utf16(units);
            letters
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

fn time_of(b: &[u8]) -> Option<i64> {
    let at = |i: usize| b[i] as i64;
    let year = le16(b, 2) as i16 as i64;
    let clock = crate::on_the_clock([year, at(4), at(5)], [at(6), at(7), at(8)])?;
    // Minutes east in twelve bits with a sign; the least of them is "not known".
    let east = ((le16(b, 0) << 4) as i16 >> 4) as i64;
    let east = if east == -2047 { 0 } else { east };
    clock.checked_sub(east * 60_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_dates_of_udf_are_read() {
        assert_eq!(name_of(b"\x08abc\xE9"), "abc\u{e9}");
        assert_eq!(name_of(&[16, 0x04, 0x10, 0, b'x']), "\u{410}x");
        // 2020-01-02 03:04:05, an hour east; then the same with no zone stated.
        let day = [
            2020u16.to_le_bytes()[0],
            2020u16.to_le_bytes()[1],
            1,
            2,
            3,
            4,
            5,
            0,
            0,
            0,
        ];
        let with = |zone: u16| time_of(&[&zone.to_le_bytes()[..], &day].concat()).unwrap();
        assert_eq!(with(0x1000 | 60) / 1_000_000_000, 1_577_930_645);
        assert_eq!(with(0x1801) / 1_000_000_000, 1_577_934_245);
    }
}
