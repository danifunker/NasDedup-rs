//! Windows cabinets. They store no checksum per file, so members are read and
//! hashed. The reader starts at the beginning of a cabinet's folder for every
//! file, so the work grows with the square of the number of files: past
//! [`WORK_LIMIT`] the rest are listed without a hash, and say so.
//!
//! The reader also finds files by name, so of several with one name only the first
//! can be read.

use std::collections::HashSet;

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};

/// Bytes decompressed to reach members, over what the members themselves hold.
const WORK_LIMIT: u64 = 2 << 30;

pub struct Cab;

impl Handler for Cab {
    fn id(&self) -> &str {
        "cab"
    }

    fn version(&self) -> u32 {
        3
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        if head.starts_with(b"MSCF\0\0\0\0") {
            Confidence::Yes
        } else {
            crate::by_extension(name, &["cab"])
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut cab = cab::Cabinet::new(src)?;
        let mut files = Vec::new();
        for folder in cab.folder_entries() {
            // Files follow one another in a folder, so this is where each one starts.
            let mut start = 0u64;
            for file in folder.file_entries() {
                let size = file.uncompressed_size() as u64;
                let made = file.datetime().map(|t| t.assume_utc().unix_timestamp());
                files.push((file.name().to_string(), start, size, made));
                start += size;
            }
        }
        let mut names = HashSet::new();
        let mut work = 0u64;
        for (name, start, size, made) in files {
            let id = ctx.emit_entry(EntryMeta {
                path: crate::clean_path(&name),
                kind: "file",
                size: Some(size),
                mtime_ns: made.map(|t| t * 1_000_000_000),
                local_time: true,
                crc32: None,
                ..EntryMeta::default()
            })?;
            if !names.insert(name.clone()) {
                ctx.note_entry(id, "not hashed: another member has this name");
                continue;
            }
            work = work.saturating_add(start);
            if work > WORK_LIMIT {
                ctx.note_entry(id, "not hashed: too far into a large cabinet");
                continue;
            }
            match cab.read_file(&name) {
                Ok(mut stream) => ctx.emit_child_stream(id, &mut stream)?,
                Err(e) => ctx.note_entry(id, &format!("could not be read: {e}")),
            }
        }
        Ok(())
    }
}
