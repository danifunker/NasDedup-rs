//! 7z. Members are listed from the header with their stored CRC32. Its members
//! are packed together in blocks, so reaching one means decompressing those
//! before it: that is done only when some member looks like an archive itself.

use std::collections::HashMap;

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use sevenz_rust2::{ArchiveEntry, ArchiveReader, Password};

pub struct SevenZ;

impl Handler for SevenZ {
    fn id(&self) -> &str {
        "7z"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["7z"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut archive = ArchiveReader::new(src, Password::empty())?;
        // The scan is parallel across files already.
        archive.set_thread_count(1);
        // Two members may share a name, so each name keeps its entries in order.
        let mut wanted: HashMap<String, Vec<_>> = HashMap::new();
        for file in &archive.archive().files {
            let meta = meta_of(file);
            let id = ctx.emit_entry(meta.clone())?;
            if file.has_stream() && ctx.wants_stream(&meta) {
                wanted.entry(file.name().to_string()).or_default().push(id);
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let mut stopped = None;
        let walked = archive.for_each_entries(|file, stream| {
            let next = wanted.get_mut(file.name()).filter(|ids| !ids.is_empty());
            if let Some(ids) = next {
                if let Err(e) = ctx.emit_child_stream(ids.remove(0), stream) {
                    stopped = Some(e);
                    return Ok(false);
                }
            }
            // Read to the member's end either way: the next one starts there.
            std::io::copy(stream, &mut std::io::sink())?;
            Ok(true)
        });
        match stopped {
            Some(e) => Err(e),
            None => Ok(walked?),
        }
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
        // An empty file has no stream and so no checksum: it is the checksum of nothing.
        crc32: match (f.is_directory(), f.has_stream()) {
            (true, _) => None,
            (false, false) => Some(0),
            (false, true) => f.has_crc.then_some(f.crc as u32),
        },
    }
}
