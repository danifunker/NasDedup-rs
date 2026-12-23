//! Hard disk and floppy images: every partition, every file system a driver of
//! rusty-backup reads, and every file on it, through `nasdedup-imageopen`.
//!
//! A Mac file has two parts. Its data is a member like any other; its resource
//! fork is one beside it, named as macOS names it (`..namedfork/rsrc`) and of a
//! kind of its own, since on another disk it has no file to be compared with.
//!
//! A partition nothing can read is listed with the hash of its bytes, so that it
//! can still be the same as another, and never by its files.

use std::io::{self, Read, SeekFrom};

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use nasdedup_imageopen::{self as image, EntryKind, Opened, Partition, Volume};

pub struct Disk;

impl Handler for Disk {
    fn id(&self) -> &str {
        "disk"
    }

    fn version(&self) -> u32 {
        1
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        const NAMES: &[&str] = &[
            "img", "ima", "dsk", "hda", "hdf", "hds", "hfs", "hfv", "image", "raw", "dd", "vfd",
            "iso", "bin",
        ];
        let named = crate::by_extension(name, NAMES);
        match image::looks_like(head) {
            image::Mark::Sure => Confidence::Yes,
            // Boot sectors have little to be known by, so the name has to agree.
            image::Mark::Weak if named != Confidence::No => Confidence::Yes,
            _ => named,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let size = src.seek(SeekFrom::End(0))?;
        let map = image::read_partition_map_in(&mut *image::borrow(src), size)?;
        let several = map.partitions.len() > 1;
        for partition in &map.partitions {
            // Of several, each is a folder of its own.
            let top = match several {
                true => format!(
                    "{} {}/",
                    partition.index + 1,
                    partition.type_name.replace('/', ":")
                ),
                false => String::new(),
            };
            let reason = match image::open_volume_in(image::borrow(src), partition)? {
                Opened::Volume(mut volume) => {
                    list(&mut volume, &top, ctx)?;
                    continue;
                }
                Opened::Unparsed { reason } => reason,
            };
            if map.is_bare() {
                ctx.emit_note(&reason);
                continue;
            }
            unread(src, size, partition, &top, &reason, ctx)?;
        }
        Ok(())
    }
}

fn unread(
    src: &mut dyn ReadSeek,
    size: u64,
    partition: &Partition,
    top: &str,
    reason: &str,
    ctx: &mut dyn IndexCtx,
) -> Result<()> {
    let bytes = partition.size.min(size.saturating_sub(partition.offset));
    let name = match top.trim_end_matches('/') {
        "" => partition.type_name.replace('/', ":"),
        top => top.to_string(),
    };
    let id = ctx.emit_entry(EntryMeta {
        path: name,
        kind: "partition",
        size: Some(bytes),
        ..EntryMeta::default()
    })?;
    ctx.note_entry(id, reason);
    src.seek(SeekFrom::Start(partition.offset))?;
    ctx.emit_child_stream(id, &mut src.take(bytes))
}

fn list(volume: &mut Volume<'_>, top: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
    let mut entries = Vec::new();
    let mut troubles = Vec::new();
    // Listed first and read after: the driver does one thing at a time.
    let mut stopped = false;
    let walked = volume.walk(
        &mut |entry| {
            stopped = entries.len() % 1024 == 0 && ctx.cancelled();
            anyhow::ensure!(!stopped, "cancelled");
            entries.push(entry.clone());
            Ok(())
        },
        &mut |path, why| troubles.push(format!("the folder /{path} could not be read: {why}")),
    );
    for trouble in troubles {
        ctx.emit_note(&trouble);
    }
    for entry in &entries {
        let path = format!("{top}{}", entry.path);
        let kind = match entry.kind {
            EntryKind::File => "file",
            EntryKind::Dir => "dir",
            EntryKind::Symlink => "symlink",
            EntryKind::Special => continue,
        };
        let seconds = entry.mtime_unix.and_then(|t| i64::try_from(t).ok());
        let meta = EntryMeta {
            path: path.clone(),
            kind,
            size: (kind == "file").then_some(entry.size),
            mtime_ns: seconds.and_then(|t| t.checked_mul(1_000_000_000)),
            crc32: None,
            ..EntryMeta::default()
        };
        let id = ctx.emit_entry(meta.clone())?;
        if kind != "file" {
            continue;
        }
        ctx.emit_child_written(id, &mut |out| {
            let written = volume.copy_data(entry, out);
            written.map(drop).map_err(io::Error::other)
        })?;
        if entry.resource_fork_size > 0 {
            let id = ctx.emit_entry(EntryMeta {
                path: format!("{path}/..namedfork/rsrc"),
                kind: "fork",
                size: Some(entry.resource_fork_size),
                ..meta
            })?;
            ctx.emit_child_written(id, &mut |out| {
                let written = volume.copy_resource_fork(entry, out);
                written.map(drop).map_err(io::Error::other)
            })?;
        }
    }
    walked
}
