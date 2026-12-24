//! RAR, all versions from 1.5 on. The headers are read here: they hold every
//! member's name, size and CRC32, which is all a listing needs.
//!
//! Members that look like containers themselves are then unpacked by the `rars`
//! crate and opened, in one pass, since in a solid archive each needs those
//! before it. Without the `rar` feature only members stored uncompressed are.
//! Encrypted members, and those that cross into another volume, are only listed.
//! Archives with encrypted headers list nothing.
//!
//! Format references: `technote.txt` of RAR 4, and "RAR 5.0 archive format" on
//! rarlab.com. Every length comes from the file and is not trusted: headers are
//! at most [`HEADER_LIMIT`] and their checksums must match.

use std::io::{Read, SeekFrom};

use anyhow::{bail, ensure, Context, Result};
use nasdedup_core::handler::{Confidence, EntryId, EntryMeta, Handler, IndexCtx, ReadSeek};

const MARK_4: &[u8] = b"Rar!\x1A\x07\x00";
const MARK_5: &[u8] = b"Rar!\x1A\x07\x01\x00";

/// The largest header RAR 5 allows.
const HEADER_LIMIT: usize = 2 << 20;

pub struct Rar;

impl Handler for Rar {
    fn id(&self) -> &str {
        "rar"
    }

    fn version(&self) -> u32 {
        4
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if head.starts_with(MARK_4) || head.starts_with(MARK_5) {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["rar"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let len = src.seek(SeekFrom::End(0))?;
        src.rewind()?;
        let mut mark = [0; 7];
        src.read_exact(&mut mark)?;
        let mut packed = Packed::default();
        let listed = if mark == MARK_4 {
            list_4(src, len, ctx, &mut packed)
        } else {
            src.read_exact(&mut mark[..1])?;
            list_5(src, len, ctx, &mut packed)
        };
        // What was listed of a damaged archive can still be there.
        unpack(src, ctx, packed)?;
        listed
    }
}

/// Members still to be unpacked.
#[derive(Default)]
struct Packed {
    /// Files and folders passed so far, which is how `rars` counts members too.
    seen: usize,
    wanted: Vec<Wanted>,
}

struct Wanted {
    place: usize,
    entry: EntryId,
    size: Option<u64>,
}

#[cfg(not(feature = "rar"))]
fn unpack(_: &mut dyn ReadSeek, ctx: &mut dyn IndexCtx, packed: Packed) -> Result<()> {
    for w in packed.wanted {
        ctx.note_entry(w.entry, "not opened: compressed inside a RAR");
    }
    Ok(())
}

#[cfg(feature = "rar")]
use unpack::unpack;

#[cfg(feature = "rar")]
mod unpack {
    use std::cell::RefCell;
    use std::io::{self, Write};

    use nasdedup_core::lend;
    use rars::{ArchiveReadOptions, ArchiveReader, ExtractionDecision, ExtractionErrorAction};

    use super::*;

    /// Larger ones, which need as much memory, are left to outside programs.
    const DICTIONARY: u64 = 1 << 30;
    const WORKSPACE: u64 = 3 << 29;

    struct Unpacking<'a> {
        ctx: &'a mut dyn IndexCtx,
        /// The member on its way, or none while one is only gone over.
        now: Option<EntryId>,
        /// The scan is to stop.
        stop: Option<anyhow::Error>,
    }

    impl Unpacking<'_> {
        /// The last member came to its end, or failed.
        fn end(&mut self, failed: Option<&io::Error>) -> bool {
            if self.now.take().is_some() && self.stop.is_none() {
                self.stop = self.ctx.child_ends(failed).err();
            }
            self.stop.is_none()
        }
    }

    struct Through<'c, 'a>(&'c RefCell<Unpacking<'a>>);

    impl Write for Through<'_, '_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let mut u = self.0.borrow_mut();
            let taken = match u.now {
                Some(_) => u.ctx.child_bytes(data),
                None => u.ctx.skipped(data.len() as u64),
            };
            taken.map_err(|e| {
                u.stop = Some(e);
                io::Error::other("stopped")
            })?;
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub fn unpack(src: &mut dyn ReadSeek, ctx: &mut dyn IndexCtx, packed: Packed) -> Result<()> {
        let Some(last) = packed.wanted.last().map(|w| w.place) else {
            return Ok(());
        };
        let state = RefCell::new(Unpacking {
            ctx,
            now: None,
            stop: None,
        });
        let run = lend::reader(src, |src| {
            lend::writer(&mut Through(&state), |out| {
                let options = ArchiveReadOptions::new()
                    .with_max_rar50_dictionary_bytes(DICTIONARY)
                    .with_max_reader_workspace_bytes(WORKSPACE);
                let archive = ArchiveReader::read_reader_with_options(src, options)?;
                let solid = archive.has_solid_flag();
                let mut place = 0;
                archive.extract_with_control_and_errors(
                    options,
                    |member| {
                        let here = place;
                        place += 1;
                        let mut u = state.borrow_mut();
                        if !u.end(None) || here > last {
                            return Ok(ExtractionDecision::Stop);
                        }
                        let wanted = packed.wanted.iter().find(|w| w.place == here);
                        // Both count alike unless the archive is damaged between them.
                        let same = |w: &&Wanted| {
                            w.size.is_none_or(|size| size == member.meta.unpacked_size)
                        };
                        if let Some(w) = wanted.filter(same) {
                            u.ctx.child_starts(w.entry);
                            u.now = Some(w.entry);
                        } else if !solid || !member.meta.has_payload() {
                            return Ok(ExtractionDecision::Skip);
                        }
                        Ok(ExtractionDecision::Extract(Box::new(out.clone())))
                    },
                    |_, e| {
                        let mut u = state.borrow_mut();
                        Ok(match u.end(Some(&io::Error::other(why(e)))) {
                            true => ExtractionErrorAction::Continue,
                            false => ExtractionErrorAction::Abort,
                        })
                    },
                )
            })
        });
        let mut u = state.into_inner();
        let failed = run.err().map(|e| io::Error::other(why(&e)));
        // Whoever was on its way when all ended hears why.
        if u.now.is_none() && u.stop.is_none() {
            if let Some(e) = &failed {
                u.ctx
                    .emit_note(&format!("not all of it could be unpacked: {e}"));
            }
        }
        u.end(failed.as_ref());
        match u.stop {
            Some(stop) => Err(stop),
            None => Ok(()),
        }
    }

    /// Without the member's name, which its line has already.
    fn why(e: &rars::Error) -> String {
        e.root_cause().to_string()
    }
}

/// One file as either format describes it.
struct Member {
    meta: EntryMeta,
    encrypted: bool,
    /// Packed without compression, so its bytes can be read as they are.
    stored: bool,
    starts_earlier: bool,
    goes_on: bool,
}

/// Go over the data behind a header, which must be there: seeking past the end is no error.
fn pass_over(src: &mut dyn ReadSeek, len: u64, data: u64) -> Result<()> {
    let left = len.saturating_sub(src.stream_position()?);
    ensure!(data <= left, "the archive was cut short");
    // Relative, so the reader keeps its buffer over small members.
    Ok(src.seek_relative(i64::try_from(data)?)?)
}

/// Report a member whose packed data starts here, and leave `src` behind that data.
fn emit(
    src: &mut dyn ReadSeek,
    len: u64,
    ctx: &mut dyn IndexCtx,
    mut m: Member,
    packed: u64,
    later: &mut Packed,
) -> Result<()> {
    let place = later.seen;
    later.seen += 1;
    if m.goes_on {
        // The checksum of a file split over volumes is only right in the last of them.
        m.meta.crc32 = None;
    }
    let wanted = ctx.wants_stream(&m.meta);
    let size = m.meta.size;
    let id = ctx.emit_entry(m.meta)?;
    let whole = !m.starts_earlier && !m.goes_on;
    if m.starts_earlier {
        ctx.note_entry(id, "starts in another volume");
    }
    if m.goes_on {
        ctx.note_entry(id, "goes on in another volume");
    }
    if m.encrypted {
        ctx.note_entry(id, "encrypted");
    } else if wanted && whole && m.stored {
        let start = src.stream_position()?;
        ctx.emit_child_stream(id, &mut (&mut *src).take(packed))?;
        src.seek(SeekFrom::Start(start))?;
    } else if wanted && whole {
        later.wanted.push(Wanted {
            place,
            entry: id,
            size,
        });
    }
    pass_over(src, len, packed)
}

// Fill `buf`, or `false` when the file ends exactly here.
fn read_or_end(src: &mut dyn ReadSeek, buf: &mut [u8]) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match src.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => bail!("the archive ends inside a header"),
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

/// Reads numbers off the front of a header.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, rest) = self
            .0
            .split_at_checked(n)
            .context("a header is cut short")?;
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into()?))
    }

    /// RAR 5's number: seven bits a byte, lowest first, the top bit set on all but the last.
    fn vint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.u8()?;
            let bits = (b & 0x7F) as u64;
            ensure!(shift < 63 || bits <= 1, "a number is too large");
            out |= bits << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
        }
        bail!("a number is too long")
    }
}

// --- RAR 1.5 to 4 -----------------------------------------------------------

const MAIN_4: u8 = 0x73;
const FILE_4: u8 = 0x74;
const END_4: u8 = 0x7B;

fn list_4(
    src: &mut dyn ReadSeek,
    len: u64,
    ctx: &mut dyn IndexCtx,
    later: &mut Packed,
) -> Result<()> {
    loop {
        let mut head = vec![0; 7];
        if !read_or_end(src, &mut head)? {
            // Old versions write no end block.
            return Ok(());
        }
        let mut f = Fields(&head);
        let (crc, kind, flags, size) = (f.u16()?, f.u8()?, f.u16()?, f.u16()? as usize);
        ensure!(size >= 7, "a header is too small");
        // Few kinds have a checksum that is sure to cover them, so damage shows here.
        ensure!((0x72..=END_4).contains(&kind), "a header is damaged");
        head.resize(size, 0);
        src.read_exact(&mut head[7..])
            .context("the archive ends inside a header")?;
        // With an old-style comment inside, the checksum covers only part of the header.
        let has_comment =
            flags & 0x08 != 0 && kind == FILE_4 || flags & 0x02 != 0 && kind == MAIN_4;
        if matches!(kind, MAIN_4 | FILE_4) && !has_comment {
            let sum = crc32(&head[2..]) as u16;
            ensure!(sum == crc, "a header's checksum does not match");
        }
        let mut f = Fields(&head[7..]);
        match kind {
            MAIN_4 if flags & 0x80 != 0 => bail!("the file names are encrypted"),
            FILE_4 => {
                let (member, packed) = file_4(&mut f, flags)?;
                emit(src, len, ctx, member, packed, later)?;
            }
            END_4 => return Ok(()),
            _ if flags & 0x8000 != 0 => {
                let more = f.u32()?;
                pass_over(src, len, more as u64)?;
            }
            _ => {}
        }
    }
}

fn file_4(f: &mut Fields<'_>, flags: u16) -> Result<(Member, u64)> {
    let (mut packed, mut size) = (f.u32()? as u64, f.u32()? as u64);
    let (host, crc) = (f.u8()?, f.u32()?);
    let dos = f.u32()?;
    let (_version, method, name_size, attributes) = (f.u8()?, f.u8()?, f.u16()?, f.u32()?);
    if flags & 0x100 != 0 {
        packed |= (f.u32()? as u64) << 32;
        size |= (f.u32()? as u64) << 32;
    }
    let name = f.bytes(name_size as usize)?;
    let name = if flags & 0x200 != 0 {
        unicode_name(name)
    } else {
        String::from_utf8_lossy(name).into_owned()
    };
    const UNIX: u8 = 3;
    let kind = if flags & 0xE0 == 0xE0 {
        "dir"
    } else if host == UNIX && attributes & 0xF000 == 0xA000 {
        "symlink"
    } else {
        "file"
    };
    let member = Member {
        meta: EntryMeta {
            path: crate::clean_path(&name),
            kind,
            size: Some(size),
            mtime_ns: crate::from_dos((dos >> 16) as u16, dos as u16),
            local_time: true,
            crc32: (kind == "file").then_some(crc),
            ..EntryMeta::default()
        },
        encrypted: flags & 0x04 != 0,
        stored: method == 0x30,
        starts_earlier: flags & 0x01 != 0,
        goes_on: flags & 0x02 != 0,
    };
    Ok((member, packed))
}

/// RAR 4's Unicode names: an 8-bit name, a zero, then the difference to UTF-16, packed as
/// two-bit codes. Without the zero the whole field is UTF-8.
fn unicode_name(field: &[u8]) -> String {
    let Some(zero) = field.iter().position(|b| *b == 0) else {
        return String::from_utf8_lossy(field).into_owned();
    };
    let (plain, packed) = (&field[..zero], &field[zero + 1..]);
    let mut out: Vec<u16> = Vec::with_capacity(plain.len());
    let mut bytes = packed.iter().map(|b| *b as u16);
    let high = bytes.next().unwrap_or(0) << 8;
    let same = |at: usize| plain.get(at).map_or(0, |b| *b as u16);
    'codes: while let Some(codes) = bytes.next() {
        for shift in [6, 4, 2, 0] {
            let Some(b) = bytes.next() else {
                break 'codes;
            };
            match codes >> shift & 3 {
                0 => out.push(b),
                1 => out.push(high | b),
                2 => match bytes.next() {
                    Some(top) => out.push(top << 8 | b),
                    None => break 'codes,
                },
                // A run copied from the 8-bit name, shifted by a correction or not.
                _ if b & 0x80 != 0 => {
                    let Some(shift_by) = bytes.next() else {
                        break 'codes;
                    };
                    for _ in 0..(b & 0x7F) + 2 {
                        out.push(high | (same(out.len()) + shift_by) & 0xFF);
                    }
                }
                _ => {
                    for _ in 0..b + 2 {
                        out.push(same(out.len()));
                    }
                }
            }
        }
    }
    String::from_utf16_lossy(&out)
}

// --- RAR 5 ------------------------------------------------------------------

const FILE_5: u64 = 2;
const ENCRYPTION_5: u64 = 4;
const END_5: u64 = 5;

fn list_5(
    src: &mut dyn ReadSeek,
    len: u64,
    ctx: &mut dyn IndexCtx,
    later: &mut Packed,
) -> Result<()> {
    loop {
        let mut crc = [0; 4];
        if !read_or_end(src, &mut crc)? {
            bail!("the archive has no end: it was cut short");
        }
        // The size is a number of one to three bytes, and part of what the checksum covers.
        let mut head = Vec::new();
        while head.len() < 3 && head.last().is_none_or(|b| b & 0x80 != 0) {
            let mut b = [0];
            src.read_exact(&mut b)
                .context("the archive ends inside a header")?;
            head.push(b[0]);
        }
        let size = Fields(&head).vint()? as usize;
        ensure!(
            size > 0 && size <= HEADER_LIMIT,
            "a header has an impossible size"
        );
        let start = head.len();
        head.resize(start + size, 0);
        src.read_exact(&mut head[start..])
            .context("the archive ends inside a header")?;
        ensure!(
            crc32(&head) == u32::from_le_bytes(crc),
            "a header's checksum does not match"
        );
        let mut f = Fields(&head[start..]);
        let (kind, flags) = (f.vint()?, f.vint()?);
        let extra = if flags & 1 != 0 {
            f.vint()? as usize
        } else {
            0
        };
        let data = if flags & 2 != 0 { f.vint()? } else { 0 };
        match kind {
            FILE_5 => {
                let split = f.0.len().checked_sub(extra);
                let split = split.context("a header is cut short")?;
                let (mut fields, extra) = (Fields(&f.0[..split]), &f.0[split..]);
                let mut member = file_5(&mut fields)?;
                extras_5(Fields(extra), &mut member)?;
                member.starts_earlier = flags & 0x08 != 0;
                member.goes_on = flags & 0x10 != 0;
                emit(src, len, ctx, member, data, later)?;
            }
            ENCRYPTION_5 => bail!("the file names are encrypted"),
            END_5 => return Ok(()),
            _ => pass_over(src, len, data)?,
        }
    }
}

fn file_5(f: &mut Fields<'_>) -> Result<Member> {
    let flags = f.vint()?;
    let (size, _attributes) = (f.vint()?, f.vint()?);
    let mtime = if flags & 2 != 0 { Some(f.u32()?) } else { None };
    let crc = if flags & 4 != 0 { Some(f.u32()?) } else { None };
    let (compression, _host, name_size) = (f.vint()?, f.vint()?, f.vint()?);
    let name = String::from_utf8_lossy(f.bytes(name_size as usize)?);
    let is_dir = flags & 1 != 0;
    Ok(Member {
        meta: EntryMeta {
            path: crate::clean_path(&name),
            kind: if is_dir { "dir" } else { "file" },
            size: (flags & 8 == 0).then_some(size),
            mtime_ns: mtime.map(|t| t as i64 * 1_000_000_000),
            crc32: crc.filter(|_| !is_dir),
            ..EntryMeta::default()
        },
        encrypted: false,
        stored: compression >> 7 & 7 == 0,
        starts_earlier: false,
        goes_on: false,
    })
}

// The records after a file's own fields: encryption, exact times, links.
fn extras_5(mut f: Fields<'_>, m: &mut Member) -> Result<()> {
    while !f.0.is_empty() {
        let size = f.vint()? as usize;
        let mut r = Fields(f.bytes(size)?);
        match r.vint()? {
            1 => {
                m.encrypted = true;
                let (_version, flags) = (r.vint()?, r.vint()?);
                if flags & 2 != 0 {
                    // The checksum is mixed with the password, so it matches nothing else.
                    m.meta.crc32 = None;
                }
            }
            3 => {
                let flags = r.vint()?;
                if flags & 2 != 0 {
                    m.meta.mtime_ns = Some(if flags & 1 != 0 {
                        r.u32()? as i64 * 1_000_000_000
                    } else {
                        crate::from_filetime(r.u64()?)
                    });
                }
                if flags & 4 != 0 {
                    m.meta.created_ns = Some(if flags & 1 != 0 {
                        r.u32()? as i64 * 1_000_000_000
                    } else {
                        crate::from_filetime(r.u64()?)
                    });
                }
            }
            5 => {
                m.meta.kind = match r.vint()? {
                    1..=3 => "symlink",
                    // A hard link, or a copy RAR stores as a reference to the first.
                    _ => "hardlink",
                };
                m.meta.crc32 = None;
            }
            _ => {}
        }
    }
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_any_length_are_read_and_absurd_ones_refused() {
        assert_eq!(Fields(&[0x7F]).vint().unwrap(), 127);
        assert_eq!(Fields(&[0x80, 0x01]).vint().unwrap(), 128);
        let max = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1];
        assert_eq!(Fields(&max).vint().unwrap(), u64::MAX);
        assert!(Fields(&[0xFF; 12]).vint().is_err());
        assert!(Fields(&[0x80]).vint().is_err());
    }

    #[test]
    fn old_unicode_names_are_unpacked() {
        assert_eq!(unicode_name("n\u{e9}".as_bytes()), "n\u{e9}");
        // Codes 0 (low byte), 1 (with the common high byte), 2 (both bytes), 3 (a run of two).
        let packed = [
            b'?',
            b'?',
            b'?',
            b'd',
            b'e',
            0,
            0x04,
            0b0001_1011,
            b'a',
            0x10,
            0xAC,
            0x20,
            0,
        ];
        assert_eq!(unicode_name(&packed), "a\u{410}\u{20AC}de");
        // Damage must not panic or read past the end.
        for len in 0..packed.len() {
            unicode_name(&packed[..len]);
        }
    }
}
