//! LHA and LZH. Its checksum is a CRC16, which nothing else can be matched by,
//! so every member is read and hashed. Methods the decoder does not know are
//! listed with a note.

use anyhow::{anyhow, bail, Result};
use delharc::header::{OsType, TimestampResult};
use delharc::LhaDecodeReader;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};

pub struct Lha;

impl Handler for Lha {
    fn id(&self) -> &str {
        "lha"
    }

    fn version(&self) -> u32 {
        3
    }

    fn streams(&self) -> bool {
        true
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        // The method of the first member: `-lh5-`, `-lz4-`, `-pm2-`.
        match head.get(2..7) {
            Some([b'-', b'l', b'h' | b'z', _, b'-'] | [b'-', b'p', b'm', _, b'-']) => {
                Confidence::Yes
            }
            _ => crate::by_extension(name, &["lha", "lzh"]),
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        // Its errors carry the reader, which does not outlive this call.
        let mut lha = LhaDecodeReader::new(src).map_err(|e| anyhow!("{e}"))?;
        // The library takes the end of the file for the end of the archive, wherever it comes.
        let mut damaged = 0;
        loop {
            let header = lha.header();
            let size = header.original_size;
            let is_dir = header.is_directory();
            let (mtime_ns, local_time) = match header.parse_last_modified() {
                TimestampResult::Utc(t) => (t.timestamp_nanos_opt(), false),
                TimestampResult::Naive(t) => (t.and_utc().timestamp_nanos_opt(), true),
                TimestampResult::None => (None, false),
            };
            let meta = EntryMeta {
                path: crate::clean_path(&readable(
                    &header.parse_pathname_to_str(),
                    header.parse_os_type() == Ok(OsType::Amiga),
                )),
                kind: if is_dir { "dir" } else { "file" },
                size: Some(size),
                mtime_ns,
                local_time,
                crc32: None,
                ..EntryMeta::default()
            };
            let id = ctx.emit_entry(meta)?;
            if !is_dir {
                if lha.is_decoder_supported() {
                    let mut member = crate::Remembers::new(&mut lha);
                    ctx.emit_child_stream(id, &mut member)?;
                    if member.failed.is_some() || member.bytes < size {
                        damaged += 1;
                    }
                    if lha.crc_check().is_err() {
                        ctx.note_entry(id, "its checksum does not match");
                    }
                } else {
                    ctx.note_entry(id, "could not be read: its compression is not supported");
                }
            }
            if !lha.next_file().map_err(|e| anyhow!("{e}"))? {
                break;
            }
        }
        if damaged > 0 {
            bail!("{damaged} members are damaged or cut short");
        }
        Ok(())
    }
}

/// The library spells bytes outside ASCII as `%e0`. Put back what they stood for where that
/// is known: UTF-8, or Latin-1 from an Amiga. Any other code page stays spelled out.
fn readable(name: &str, amiga: bool) -> String {
    let mut bytes = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((first, tail)) = rest.split_first() {
        let code = (*first == b'%')
            .then(|| std::str::from_utf8(tail.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .filter(|b| *b >= 0x80);
        match code {
            Some(b) => {
                bytes.push(b);
                rest = &tail[2..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    match String::from_utf8(bytes) {
        Ok(text) => text,
        // Latin-1 is the first 256 characters of Unicode.
        Err(e) if amiga => e.into_bytes().into_iter().map(char::from).collect(),
        Err(_) => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accented_names_are_put_back_where_the_code_page_is_known() {
        assert_eq!(readable("catal%e0/x", true), "catal\u{e0}/x");
        assert_eq!(readable("catal%e0/x", false), "catal%e0/x");
        assert_eq!(readable("caf%c3%a9", false), "caf\u{e9}");
        assert_eq!(readable("100%20off%", true), "100%20off%");
    }
}
