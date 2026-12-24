//! Archives of the classic Mac: StuffIt (all versions but StuffIt X, and self-extracting ones),
//! Compact Pro, and the two forms a single Mac file was sent in, BinHex and MacBinary.
//!
//! A Mac file has two parts. As on a Mac's disk (`image_disk.rs`), its data is a member like
//! any other and its resource fork is one beside it. BinHex and MacBinary mostly hold
//! an archive, which is then opened like any archive inside another.
//!
//! The unpackers for StuffIt and Compact Pro are in `nasdedup-imageopen`.

use std::io::{self, Read, SeekFrom};

use anyhow::{ensure, Context, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use nasdedup_imageopen::{is_mac_archive, is_macbinary, macbinary, MacArchive};

/// Seconds from the Mac's first day, in 1904, to that of Unix.
const EPOCH: i64 = 2_082_844_800;

fn time_of(seconds: u32) -> Option<i64> {
    let since_1970 = (seconds as i64 - EPOCH).checked_mul(1_000_000_000);
    since_1970.filter(|_| seconds != 0)
}

/// Both parts of one Mac file.
fn emit_forks(
    ctx: &mut dyn IndexCtx,
    meta: EntryMeta,
    resource: u64,
    mut read: impl FnMut(&mut dyn IndexCtx, nasdedup_core::handler::EntryId, bool) -> Result<()>,
) -> Result<()> {
    // One without data is still a file: many programs have only resources.
    let id = ctx.emit_entry(meta.clone())?;
    read(ctx, id, false)?;
    if resource > 0 {
        let id = ctx.emit_entry(EntryMeta {
            path: format!("{}/..namedfork/rsrc", meta.path),
            kind: "fork",
            size: Some(resource),
            ..meta
        })?;
        read(ctx, id, true)?;
    }
    Ok(())
}

// --- StuffIt and Compact Pro -------------------------------------------------

pub struct StuffIt;

impl Handler for StuffIt {
    fn id(&self) -> &str {
        "stuffit"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let named = |ends: &[&str]| crate::by_extension(name, ends) != Confidence::No;
        if is_mac_archive(head, named(&["sea"]), named(&["cpt", "sea"])) {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["sit", "sitx", "sea", "cpt"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let archive = MacArchive::open(src)?;
        for note in &archive.notes {
            ctx.emit_note(note);
        }
        for (n, file) in archive.files().into_iter().enumerate() {
            // A Mac name may hold a slash.
            let names: Vec<String> = file.path.iter().map(|n| n.replace('/', ":")).collect();
            let meta = EntryMeta {
                path: names.join("/"),
                kind: if file.folder { "dir" } else { "file" },
                size: (!file.folder).then_some(file.data),
                mtime_ns: time_of(file.modified),
                created_ns: time_of(file.created),
                local_time: true,
                crc32: None,
            };
            if file.folder {
                ctx.emit_entry(meta)?;
                continue;
            }
            let trouble = archive.trouble(n);
            emit_forks(ctx, meta, file.resource, |ctx, id, resource| {
                if let Some(why) = &trouble {
                    ctx.note_entry(id, why);
                    return Ok(());
                }
                ctx.emit_child_written(id, &mut |out| {
                    let data = archive.fork(n, resource);
                    out.write_all(&data.map_err(|e| io::Error::other(format!("{e:#}")))?)
                })
            })?;
        }
        Ok(())
    }
}

// --- MacBinary ---------------------------------------------------------------

pub struct MacBinary;

impl Handler for MacBinary {
    fn id(&self) -> &str {
        "macbinary"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        match is_macbinary(head) {
            true => Confidence::Yes,
            false => crate::by_extension(name, &["macbin"]),
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let len = src.seek(SeekFrom::End(0))?;
        src.rewind()?;
        let mut head = [0; 128];
        src.read_exact(&mut head)?;
        let file = macbinary(&head, len).context("the file was cut short")?;
        let meta = EntryMeta {
            path: file.name.replace('/', ":"),
            kind: "file",
            size: Some(file.data.1),
            mtime_ns: time_of(file.modified),
            created_ns: time_of(file.created),
            local_time: true,
            crc32: None,
        };
        emit_forks(ctx, meta, file.resource.1, |ctx, id, resource| {
            let (at, len) = if resource { file.resource } else { file.data };
            src.seek(SeekFrom::Start(at))?;
            ctx.emit_child_stream(id, &mut (&mut *src).take(len))
        })
    }
}

// --- BinHex ------------------------------------------------------------------

pub struct BinHex;

const BANNER: &[u8] = b"(This file must be converted with BinHex";

impl Handler for BinHex {
    fn id(&self) -> &str {
        "binhex"
    }

    fn version(&self) -> u32 {
        1
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        // Mails and posts have some lines in front.
        let named = crate::by_extension(name, &["hqx", "hcx"]);
        let place = head.windows(BANNER.len()).position(|w| w == BANNER);
        match place {
            Some(0) => Confidence::Yes,
            Some(_) if named != Confidence::No => Confidence::Yes,
            _ => named,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut text = Letters::after_banner(src)?;
        let mut len = [0; 1];
        text.read_exact(&mut len)?;
        ensure!((1..=63).contains(&len[0]), "its header is damaged");
        // The name, a zero, type and creator, flags, both sizes, and the header's checksum.
        let mut head = vec![0; len[0] as usize + 1 + 8 + 2 + 8 + 2];
        text.read_exact(&mut head)?;
        let (name, rest) = head.split_at(len[0] as usize);
        let be32 = |at: usize| u32::from_be_bytes(rest[at..at + 4].try_into().expect("four"));
        let sum = crc(crc(0, &len), &head[..head.len() - 2]);
        let stored = u16::from_be_bytes([rest[19], rest[20]]);
        ensure!(sum == stored, "its header's checksum does not match");
        let (data, resource) = (be32(11) as u64, be32(15) as u64);
        let meta = EntryMeta {
            path: name_of(name),
            kind: "file",
            size: Some(data),
            ..EntryMeta::default()
        };
        emit_forks(ctx, meta, resource, |ctx, id, is_resource| {
            let size = if is_resource { resource } else { data };
            let mut fork = Summed {
                from: (&mut text).take(size),
                sum: 0,
            };
            ctx.emit_child_stream(id, &mut fork)?;
            let sum = fork.sum;
            let mut stored = [0; 2];
            let there = text.read_exact(&mut stored).is_ok();
            if there && u16::from_be_bytes(stored) != sum {
                ctx.note_entry(id, "its checksum does not match");
            }
            Ok(())
        })
    }
}

/// CRC-16 of the CCITT; what was summed first comes in as `sum`.
fn crc(mut sum: u16, data: &[u8]) -> u16 {
    for b in data {
        sum ^= (*b as u16) << 8;
        for _ in 0..8 {
            sum = sum << 1 ^ if sum & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    sum
}

/// Mac Roman, of which the lower half is ASCII.
fn name_of(name: &[u8]) -> String {
    const UPPER: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
    let letter = |b: &u8| match b {
        b'/' => ':',
        0..=127 => *b as char,
        _ => UPPER.chars().nth(*b as usize - 128).unwrap_or('?'),
    };
    name.iter().map(letter).collect()
}

struct Summed<R> {
    from: R,
    sum: u16,
}

impl<R: Read> Read for Summed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buf)?;
        self.sum = crc(self.sum, &buf[..n]);
        Ok(n)
    }
}

/// The bytes that the letters stand for: six bits each, then runs undone.
struct Letters<'a> {
    from: &'a mut dyn ReadSeek,
    buf: Vec<u8>,
    at: usize,
    bits: u32,
    have: u32,
    last: u8,
    /// How often `last` comes again.
    again: u8,
    ended: bool,
}

const ALPHABET: &[u8; 64] = b"!\"#$%&'()*+,-012345689@ABCDEFGHIJKLMNPQRSTUVXYZ[`abcdefhijklmpqr";

impl<'a> Letters<'a> {
    fn after_banner(src: &'a mut dyn ReadSeek) -> Result<Self> {
        src.rewind()?;
        let mut out = Letters {
            from: src,
            buf: Vec::new(),
            at: 0,
            bits: 0,
            have: 0,
            last: 0,
            again: 0,
            ended: false,
        };
        let mut seen = 0;
        while seen < BANNER.len() {
            let b = out.letter()?.context("BinHex's first line is missing")?;
            // It has no part that is also its beginning, apart from the first letter.
            seen = match b {
                _ if b == BANNER[seen] => seen + 1,
                b'(' => 1,
                _ => 0,
            };
        }
        // The colon that opens the text is the first of its line.
        let mut before = 0;
        loop {
            let b = out.letter()?.context("BinHex's text is missing")?;
            if b == b':' && matches!(before, b'\n' | b'\r') {
                return Ok(out);
            }
            before = b;
        }
    }

    fn letter(&mut self) -> io::Result<Option<u8>> {
        if self.at == self.buf.len() {
            self.buf.resize(64 << 10, 0);
            let n = loop {
                match self.from.read(&mut self.buf) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    read => break read?,
                }
            };
            self.buf.truncate(n);
            self.at = 0;
            if n == 0 {
                return Ok(None);
            }
        }
        self.at += 1;
        Ok(Some(self.buf[self.at - 1]))
    }

    /// Eight bits, or none at the closing colon.
    fn byte(&mut self) -> io::Result<Option<u8>> {
        while self.have < 8 {
            let Some(b) = self.letter()?.filter(|b| *b != b':') else {
                self.ended = true;
                return Ok(None);
            };
            if b.is_ascii_whitespace() {
                continue;
            }
            let Some(six) = ALPHABET.iter().position(|a| *a == b) else {
                return Err(io::Error::other("the BinHex text is damaged"));
            };
            self.bits = self.bits << 6 | six as u32;
            self.have += 6;
        }
        self.have -= 8;
        Ok(Some((self.bits >> self.have) as u8))
    }
}

impl Read for Letters<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        const RUN: u8 = 0x90;
        let mut n = 0;
        while n < out.len() {
            if self.again > 0 {
                self.again -= 1;
            } else {
                if self.ended {
                    break;
                }
                let Some(b) = self.byte()? else {
                    break;
                };
                if b == RUN {
                    match self.byte()? {
                        // The sign itself.
                        Some(0) => self.last = RUN,
                        // How often in all, of which one is out already.
                        Some(times) => {
                            self.again = times - 1;
                            continue;
                        }
                        None => break,
                    }
                } else {
                    self.last = b;
                }
            }
            out[n] = self.last;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_names_are_spelled_as_on_a_mac() {
        assert_eq!(name_of(b"Caf\x8E 1/2"), "Caf\u{e9} 1:2");
        assert_eq!(name_of(&[0xFF, 0x80, 0xCA]), "\u{2c7}\u{c4}\u{a0}");
    }
}
