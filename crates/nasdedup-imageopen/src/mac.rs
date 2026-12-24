//! Archives of the classic Mac: StuffIt (all versions but StuffIt X, and self-extracting ones),
//! Compact Pro, and the header of a MacBinary file. The unpackers are rusty-backup's (`arc-mac`);
//! they take one file's fork at a time in memory, so one larger than [`LARGEST`] is only listed.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{Read, Seek, SeekFrom};

use anyhow::{bail, ensure, Result};
use arc_mac::data::ArchiveBytes;
use arc_mac::stuffit::{self, ForkCodec, ForkInfo, StuffItEntry};
use arc_mac::{compactpro, macbinary, stuffit5};

const LARGEST: u32 = 256 << 20;

/// The archive, a piece at a time.
struct Bytes<R>(RefCell<R>, u64);

impl<R: Read + Seek> ArchiveBytes for Bytes<R> {
    fn total(&self) -> u64 {
        self.1
    }

    fn bytes_at(&self, offset: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let end = offset.checked_add(len as u64);
        ensure!(
            end.is_some_and(|end| end <= self.1),
            "the archive was cut short"
        );
        let mut src = self.0.borrow_mut();
        src.seek(SeekFrom::Start(offset))?;
        let mut out = vec![0; len];
        src.read_exact(&mut out)?;
        Ok(Cow::Owned(out))
    }
}

/// One file or folder of an archive. Dates are seconds since the Mac's first day in 1904, in its
/// owner's time zone, and 0 when not known.
#[derive(Debug, Clone)]
pub struct MacFile {
    /// The folders it is in, and its own name.
    pub path: Vec<String>,
    pub folder: bool,
    /// Bytes of its two forks.
    pub data: u64,
    pub resource: u64,
    pub created: u32,
    pub modified: u32,
}

/// An open StuffIt or Compact Pro archive.
pub struct MacArchive<R> {
    bytes: Bytes<R>,
    entries: Vec<StuffItEntry>,
    /// What is wrong with it as a whole.
    pub notes: Vec<String>,
}

fn size(fork: &Option<ForkInfo>) -> u32 {
    fork.as_ref().map_or(0, |f| f.uncompressed_len)
}

/// Whether a file begins like StuffIt; `sea` is whether its name says that it unpacks itself, and
/// `compact` that it is Compact Pro's, which begins with a single 1 only.
pub fn is_mac_archive(head: &[u8], sea: bool, compact: bool) -> bool {
    stuffit::is_stuffit(head)
        || stuffit5::is_stuffit5(head)
        || is_stuffit_x(head)
        || (compact && head.first() == Some(&1))
        // It has a program in front.
        || (sea && stuffit::find_sea_archive(head).is_some())
}

fn is_stuffit_x(head: &[u8]) -> bool {
    head.starts_with(b"StuffIt!") || head.starts_with(b"StuffIt?")
}

impl<R: Read + Seek> MacArchive<R> {
    pub fn open(mut src: R) -> Result<Self> {
        let len = src.seek(SeekFrom::End(0))?;
        let bytes = Bytes(RefCell::new(src), len);
        let head = bytes.bytes_at(0, len.min(64 << 10) as usize)?.into_owned();
        if is_stuffit_x(&head) {
            bail!("StuffIt X is not read yet");
        }
        let archive = if stuffit5::is_stuffit5(&head) {
            stuffit5::parse(&bytes)?
        } else if head.first() == Some(&1) && compactpro::is_compactpro_in(&bytes) {
            compactpro::parse(&bytes)?
        } else {
            stuffit::parse(&bytes)?
        };
        let mut notes = Vec::new();
        if let Some(cut) = &archive.truncated {
            notes.push(format!("{} bytes are missing at its end", cut.missing()));
        }
        for gap in &archive.damage {
            let (skipped, at) = (gap.skipped, gap.offset);
            notes.push(format!("damaged: {skipped} bytes at {at} are no file"));
        }
        Ok(MacArchive {
            bytes,
            entries: archive.entries,
            notes,
        })
    }

    pub fn files(&self) -> Vec<MacFile> {
        let file = |e: &StuffItEntry| MacFile {
            path: e.path.clone(),
            folder: e.is_dir,
            data: size(&e.data).into(),
            resource: size(&e.rsrc).into(),
            created: e.create_date,
            modified: e.mod_date,
        };
        self.entries.iter().map(file).collect()
    }

    /// Why a file cannot be read, by its number in [`Self::files`].
    pub fn trouble(&self, file: usize) -> Option<String> {
        let entry = &self.entries[file];
        let forks = || [&entry.data, &entry.rsrc].into_iter().flatten();
        if forks().any(|f| f.encrypted) {
            return Some("encrypted".into());
        }
        if forks().any(|f| f.uncompressed_len > LARGEST) {
            return Some("not read: too large for this kind of archive".into());
        }
        let first = forks().next()?;
        let ForkCodec::CompactPro { .. } = first.codec else {
            return None;
        };
        // Its one checksum is for both parts together.
        let both = self.fork(file, true).and_then(|resource| {
            let data = self.fork(file, false)?;
            compactpro::verify_entry_crc(&resource, &data, first.crc32)
        });
        both.err().map(|e| format!("could not be read: {e:#}"))
    }

    /// The contents of one fork, unpacked and checked.
    pub fn fork(&self, file: usize, resource: bool) -> Result<Vec<u8>> {
        let entry = &self.entries[file];
        let fork = if resource { &entry.rsrc } else { &entry.data };
        let Some(fork) = fork.as_ref().filter(|f| f.uncompressed_len > 0) else {
            return Ok(Vec::new());
        };
        let packed = self
            .bytes
            .bytes_at(fork.offset, fork.compressed_len as usize)?;
        let here = ForkInfo {
            offset: 0,
            ..fork.clone()
        };
        stuffit::decompress_fork(&packed, &here)
    }
}

/// Where a MacBinary file has its two forks, as offset and length.
pub struct MacBinary {
    pub name: String,
    pub data: (u64, u64),
    pub resource: (u64, u64),
    pub created: u32,
    pub modified: u32,
}

/// Whether a file begins like one. Its first version has nothing to be known by but a sound header.
pub fn is_macbinary(head: &[u8]) -> bool {
    macbinary::is_macbinary_sized(head, 128).is_some()
}

/// Reads the header of a file `len` bytes long; `None` when the file was cut short.
pub fn macbinary(head: &[u8; 128], len: u64) -> Option<MacBinary> {
    let file = macbinary::layout_lenient(head, len)?;
    Some(MacBinary {
        name: file.filename,
        data: file.data_fork,
        resource: file.rsrc_fork,
        created: file.create_date,
        modified: file.modify_date,
    })
}
