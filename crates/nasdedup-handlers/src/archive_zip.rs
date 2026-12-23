//! ZIP. Members are listed from the central directory with their stored CRC32,
//! so nothing is decompressed except members that look like archives themselves.
//!
//! Not supported, and noted on the member: encryption, and the old Shrink,
//! Reduce and Implode methods. Their names, sizes
//! and checksums are listed all the same.
//!
//! The zip crate finds members by name and forgets all but the last of those that
//! share one, so they are counted here: a ZIP with more is marked incomplete.

use std::io::{BufReader, Read, Seek, SeekFrom};

use anyhow::{bail, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use zip::{CompressionMethod, ExtraField};

use crate::codec::{self, Codec};

/// Decoded here: the zip crate would bring a second libzstd.
#[allow(deprecated)]
const ZSTANDARD: CompressionMethod = CompressionMethod::Unsupported(93);

pub struct Zip;

impl Handler for Zip {
    fn id(&self) -> &str {
        "zip"
    }

    fn version(&self) -> u32 {
        2
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        // A first member, or the end record of an empty archive.
        if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["zip"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut zip = zip::ZipArchive::new(src)?;
        let mut damaged = 0;
        for i in 0..zip.len() {
            let found = zip.by_index_raw(i);
            let found = found.map(|f| (meta_of(&f), f.encrypted(), f.compression()));
            let (meta, encrypted, method) = match found {
                Ok(found) => found,
                Err(e) => {
                    // Its own header is bad; the directory still knows the name.
                    let name = zip.name_for_index(i).unwrap_or_default();
                    let id = ctx.emit_entry(EntryMeta {
                        path: crate::clean_path(name),
                        kind: "file",
                        ..EntryMeta::default()
                    })?;
                    ctx.note_entry(id, &format!("could not be read: {e}"));
                    damaged += 1;
                    continue;
                }
            };
            let id = ctx.emit_entry(meta.clone())?;
            if encrypted {
                ctx.note_entry(id, "encrypted");
            } else if ctx.wants_stream(&meta) {
                let zstd = method == ZSTANDARD && Codec::Zstd.available();
                let opened: Result<Box<dyn Read + '_>> = if zstd {
                    let raw = zip.by_index_raw(i).map_err(anyhow::Error::from);
                    raw.and_then(|raw| codec::decoder(Codec::Zstd, raw))
                } else {
                    let plain = zip.by_index(i).map_err(anyhow::Error::from);
                    plain.map(|f| Box::new(f) as Box<dyn Read + '_>)
                };
                match opened {
                    Ok(mut f) => ctx.emit_child_stream(id, &mut *f)?,
                    Err(e) => ctx.note_entry(id, &format!("could not be read: {e}")),
                }
            }
        }
        if damaged > 0 {
            bail!("{damaged} members have a damaged header");
        }
        let (known, start) = (zip.len(), zip.central_directory_start());
        let all = count_members(zip.into_inner(), start)?;
        if all > known {
            bail!(
                "{} members share the name of another and are not listed",
                all - known
            );
        }
        Ok(())
    }
}

/// How many entries the central directory really has.
fn count_members(src: &mut dyn ReadSeek, start: u64) -> Result<usize> {
    let mut src = BufReader::new(src);
    src.seek(SeekFrom::Start(start))?;
    let mut n = 0;
    let mut head = [0; 46];
    while src.read_exact(&mut head).is_ok() && head.starts_with(b"PK\x01\x02") {
        n += 1;
        let len = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]) as i64;
        // The name, the extra fields and the comment.
        src.seek_relative(len(28) + len(30) + len(32))?;
    }
    Ok(n)
}

fn meta_of<R: std::io::Read>(f: &zip::read::ZipFile<'_, R>) -> EntryMeta {
    let kind = if f.is_dir() {
        "dir"
    } else if f.is_symlink() {
        "symlink"
    } else {
        "file"
    };
    // The extended timestamp is UTC. The old DOS one is local time in an unknown zone, two
    // seconds coarse: better none than a wrong one.
    let mtime = f.extra_data_fields().find_map(|x| match x {
        ExtraField::ExtendedTimestamp(t) => t.mod_time(),
        _ => None,
    });
    EntryMeta {
        path: crate::clean_path(f.name()),
        kind,
        size: Some(f.size()),
        mtime_ns: mtime.map(|t| t as i64 * 1_000_000_000),
        // WinZip's encryption stores 0 in place of the checksum.
        crc32: (kind == "file" && !(f.encrypted() && f.crc32() == 0)).then(|| f.crc32()),
    }
}
