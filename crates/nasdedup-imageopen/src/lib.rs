//! Open a disk image, list its partitions, open a filesystem on one, and walk
//! its files. **A stopgap**: this is the routing that lives in rusty-backup's
//! application (`src/fs/mod.rs`, `src/partition/mod.rs`,
//! `src/model/source_reader.rs`) and not yet in any of its crates. When
//! rusty-backup grows a crate for it, this one is deleted and the same API is
//! implemented by calling that crate. It is `publish = false` on purpose.
//!
//! # The seam
//!
//! The rest of NasDedup uses only what this file re-exports: [`ImageSource`],
//! [`read_partition_map`], [`open_volume`], [`Volume`] and [`VolumeEntry`]. No
//! rusty-backup type appears in a public signature, so swapping the
//! implementation does not touch a caller. Keep it that way: if a caller needs
//! something new, add it here as a plain type, not by exporting a
//! `disk_core` one.
//!
//! # What it covers today
//!
//! - Sources: a raw image file, or bytes in memory. Container formats (VHD,
//!   VMDK, QCOW2, DMG, CHD, compressed raw) are not decoded yet.
//! - Partition schemes: MBR (with logical partitions), GPT, and a bare volume.
//!   512-byte sectors are assumed.
//! - Filesystems: FAT12/16/32, exFAT, NTFS. Anything else comes back as
//!   [`Opened::Unparsed`], which is what the brief asks for: such a partition is
//!   stored with its raw hash and never called a duplicate on file contents.
//!
//! Adding a filesystem is one [`volume`] registry row plus its crate in
//! `Cargo.toml`; the order of the rows is the order rusty-backup probes in and
//! matters. Detection always goes by content: an MBR type byte is a hint that
//! disks often get wrong, so it is recorded but not trusted.
//!
//! Everything here reads. No source is ever opened for writing.

mod partition;
mod source;
mod volume;

pub use partition::{read_partition_map, Partition, PartitionMap, Scheme};
pub use source::{FileSource, ImageSource, MemSource, ReadSeek};
pub use volume::{open_volume, EntryKind, Opened, Volume, VolumeEntry};

/// Sector size assumed for partition tables. 4Kn images are not handled yet.
pub const SECTOR: u64 = 512;
