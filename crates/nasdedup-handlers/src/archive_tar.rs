//! tar, plain or compressed, and single compressed files.
//!
//! tar stores no checksums, so every member is read once and hashed. A
//! compressed stream is decompressed as it is read: when it holds a tar, the
//! tar's members are listed directly, so `x.tar.gz` is one archive and not two;
//! otherwise it is an archive of one file, named after it (`x.txt.gz` holds
//! `x.txt`).
//!
//! GNU tar can store a file with holes under a made-up name, behind a map of the
//! holes. The tar crate does not put that together, so such a file is listed as what
//! it is and not hashed.

use std::io::{Cursor, Read};

use anyhow::{bail, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use tar::EntryType;

use crate::codec;

const BLOCK: usize = 512;

/// Whether `head` starts with a tar header: its checksum covers the whole first block,
/// which holds for every tar, also the old ones without the `ustar` mark.
fn is_tar(head: &[u8]) -> bool {
    let Some(block) = head.get(..BLOCK) else {
        return false;
    };
    let Some(field) = std::str::from_utf8(&block[148..156]).ok() else {
        return false;
    };
    let digits = field.trim_matches(|c| c == ' ' || c == '\0');
    let Ok(stored) = u32::from_str_radix(digits, 8) else {
        return false;
    };
    // The field itself counts as spaces.
    let sum: u32 = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                *b as u32
            }
        })
        .sum();
    // A header of extended fields may have no name, and then has the newer mark.
    (block[0] != 0 || block[257..].starts_with(b"ustar")) && sum == stored
}

fn list_tar(src: impl Read, ctx: &mut dyn IndexCtx) -> Result<()> {
    let mut tar = tar::Archive::new(src);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let header = entry.header();
        let kind = match header.entry_type() {
            EntryType::Directory => "dir",
            EntryType::Symlink => "symlink",
            EntryType::Link => "hardlink",
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => "file",
            // Devices, pipes and headers that describe other entries.
            _ => {
                crate::skip(&mut entry, ctx)?;
                continue;
            }
        };
        let mtime = header.mtime().ok();
        let sparse = sparse_file(&mut entry)?;
        let holes = sparse.is_some();
        let (path, size) = sparse.unwrap_or_else(|| {
            let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            (path, entry.size())
        });
        let meta = EntryMeta {
            path: crate::clean_path(&path),
            kind,
            size: (kind == "file").then_some(size),
            mtime_ns: mtime.map(|t| (t as i64).saturating_mul(1_000_000_000)),
            crc32: None,
            ..EntryMeta::default()
        };
        let id = ctx.emit_entry(meta)?;
        if holes {
            ctx.note_entry(id, "not hashed: a sparse file");
            crate::skip(&mut entry, ctx)?;
        } else if kind == "file" {
            ctx.emit_child_stream(id, &mut entry)?;
        }
    }
    Ok(())
}

/// The real name and size of a file GNU tar stored with a map of its holes.
fn sparse_file(entry: &mut tar::Entry<'_, impl Read>) -> Result<Option<(String, u64)>> {
    let stored = entry.size();
    let own = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
    let Some(fields) = entry.pax_extensions()? else {
        return Ok(None);
    };
    let (mut sparse, mut name, mut size) = (false, own, stored);
    for field in fields.flatten() {
        let Some(key) = field.key_bytes().strip_prefix(b"GNU.sparse.") else {
            continue;
        };
        sparse = true;
        let value = String::from_utf8_lossy(field.value_bytes());
        match key {
            b"name" => name = value.into_owned(),
            b"realsize" | b"size" => size = value.parse().unwrap_or(size),
            _ => {}
        }
    }
    Ok(sparse.then_some((name, size)))
}

pub struct Tar;

impl Handler for Tar {
    fn id(&self) -> &str {
        "tar"
    }

    fn version(&self) -> u32 {
        2
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if is_tar(head) {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["tar"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        list_tar(src, ctx)
    }
}

/// gzip, bzip2, xz and Zstandard streams.
pub struct Compressed;

impl Handler for Compressed {
    fn id(&self) -> &str {
        "compressed"
    }

    fn version(&self) -> u32 {
        2
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let (codec, confidence) = codec::sniff(head, name);
        if codec.is_some_and(|c| c.available()) {
            return confidence;
        }
        crate::by_extension(name, &["tbz", "tbz2", "txz", "tzst"])
    }

    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut magic = Vec::new();
        src.take(16).read_to_end(&mut magic)?;
        src.rewind()?;
        let Some(codec) = codec::sniff(&magic, name).0 else {
            anyhow::bail!("not a compressed stream");
        };
        let mut plain = codec::decoder(codec, src)?;
        let mut head = Vec::new();
        let peeked = (&mut plain).take(BLOCK as u64).read_to_end(&mut head);
        let tar = is_tar(&head);
        // What was peeked at goes back in front; an error met while peeking is met again.
        let whole = Cursor::new(head).chain(plain);
        if tar {
            return list_tar(whole, ctx);
        }
        let meta = EntryMeta {
            path: inner_name(name),
            kind: "file",
            size: None,
            mtime_ns: None,
            crc32: None,
            ..EntryMeta::default()
        };
        let id = ctx.emit_entry(meta)?;
        peeked?;
        let mut whole = crate::Remembers::new(whole);
        ctx.emit_child_stream(id, &mut whole)?;
        // It is all there is in here, so what is wrong with it is wrong with the whole.
        match whole.failed {
            Some(e) => bail!("damaged or cut short: {e}"),
            None => Ok(()),
        }
    }
}

/// `notes.txt.gz` -> `notes.txt`; a name without a known ending is kept.
fn inner_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ending in [".gz", ".bz2", ".xz", ".zst"] {
        if lower.ends_with(ending) && name.len() > ending.len() {
            return name[..name.len() - ending.len()].to_string();
        }
    }
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compressed_file_is_named_without_its_ending() {
        assert_eq!(inner_name("notes.TXT.GZ"), "notes.TXT");
        assert_eq!(inner_name(".gz"), ".gz");
        assert_eq!(inner_name("data"), "data");
    }

    #[test]
    fn a_tar_is_known_by_its_checksum_and_nothing_else_is() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_old();
        h.set_size(1);
        h.set_cksum();
        b.append_data(&mut h, "a", &b"x"[..]).unwrap();
        let bytes = b.into_inner().unwrap();
        assert!(is_tar(&bytes));
        assert!(!is_tar(&bytes[..100]));
        assert!(!is_tar(&[0; 1024]));
        assert!(!is_tar(&[b' '; 1024]));
    }
}
