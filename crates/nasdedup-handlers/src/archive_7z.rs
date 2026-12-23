//! 7z. Members are listed from the header with their stored CRC32. Its members
//! are packed together in blocks, so reaching one means decompressing those
//! before it: that is done only when some member looks like an archive itself, and
//! only in its block and up to it.

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, Password};

pub struct SevenZ;

impl Handler for SevenZ {
    fn id(&self) -> &str {
        "7z"
    }

    fn version(&self) -> u32 {
        3
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["7z"])
        }
    }

    fn index(&self, mut src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let nothing = Password::empty();
        let archive = Archive::read(&mut src, &nothing)?;
        // By place and not by name, which two members may share.
        let mut wanted = Vec::with_capacity(archive.files.len());
        for file in &archive.files {
            let meta = meta_of(file);
            let id = ctx.emit_entry(meta.clone())?;
            wanted.push((file.has_stream() && ctx.wants_stream(&meta)).then_some(id));
        }
        for block in 0..archive.blocks.len() {
            let start = archive.stream_map.block_first_file_index[block];
            let here = &archive.stream_map.file_block_index;
            let last = (0..wanted.len()).rfind(|i| here[*i] == Some(block) && wanted[*i].is_some());
            let Some(last) = last else {
                continue;
            };
            let mut at = start;
            let mut stopped = None;
            // One thread: the scan is parallel across files already.
            let decoder = BlockDecoder::new(1, block, &archive, &nothing, &mut src);
            let walked = decoder.for_each_entries(&mut |_, member| {
                let i = at;
                at += 1;
                let read = match wanted.get(i).copied().flatten() {
                    Some(id) => ctx.emit_child_stream(id, member),
                    None => Ok(()),
                };
                // To the member's end either way: the next one starts there.
                if let Err(e) = read.and_then(|()| crate::skip(member, ctx)) {
                    stopped = Some(e);
                    return Ok(false);
                }
                Ok(i < last)
            });
            if let Some(e) = stopped {
                return Err(e);
            }
            walked?;
        }
        Ok(())
    }
}

fn meta_of(f: &ArchiveEntry) -> EntryMeta {
    let mtime = f
        .has_last_modified_date
        .then(|| crate::from_filetime(f.last_modified_date().into()));
    EntryMeta {
        path: crate::clean_path(f.name()),
        kind: if f.is_directory() { "dir" } else { "file" },
        size: Some(f.size()),
        mtime_ns: mtime,
        created_ns: f
            .has_creation_date
            .then(|| crate::from_filetime(f.creation_date().into())),
        // An empty file has no stream and so no checksum: it is the checksum of nothing.
        crc32: match (f.is_directory(), f.has_stream()) {
            (true, _) => None,
            (false, false) => Some(0),
            (false, true) => f.has_crc.then_some(f.crc as u32),
        },
        ..EntryMeta::default()
    }
}
