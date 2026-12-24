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
//! - Sources: a raw image file, bytes in memory, or a reader that is lent; and what virtual
//!   machines and Macs pack disks in (`packed.rs`): VHD, VHDX, VMDK, VDI, QCOW2, DMG, sparse
//!   images, 2IMG and DiskCopy 4.2. CHD and compressed raw images are archives with the image
//!   inside, to `nasdedup-handlers`.
//! - Partition schemes: MBR (with logical partitions), GPT, Apple's map, the Amiga's, SGI's and
//!   Sun's, and a bare volume. 512-byte sectors are assumed.
//! - Archives of the classic Mac (`mac.rs`), whose unpackers are rusty-backup's too.
//! - Filesystems: the table in `volume.rs`. Anything else comes back as
//!   [`Opened::Unparsed`], which is what the brief asks for: such a partition is
//!   stored with its raw hash and never called a duplicate on file contents.
//!
//! Adding a filesystem is one [`volume`] registry row plus its crate in
//! `Cargo.toml`; the order of the rows is the order rusty-backup probes in and
//! matters. Detection always goes by content: an MBR type byte is a hint that
//! disks often get wrong, so it is recorded but not trusted.
//!
//! Everything here reads. No source is ever opened for writing.

mod mac;
mod packed;
mod partition;
mod source;
mod volume;

pub use mac::{is_mac_archive, is_macbinary, macbinary, MacArchive, MacBinary, MacFile};
pub use packed::{is_packed, unpack, Disk};
pub use partition::{
    looks_like, read_partition_map, read_partition_map_in, Mark, Partition, PartitionMap, Scheme,
};
pub use source::{borrow, FileSource, ImageSource, MemSource, ReadSeek};
pub use volume::{open_volume, open_volume_in, EntryKind, Opened, Volume, VolumeEntry};

/// Sector size assumed for partition tables. 4Kn images are not handled yet.
pub const SECTOR: u64 = 512;
