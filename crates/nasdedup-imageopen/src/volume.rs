//! Filesystem detection and opening: the stand-in for rusty-backup's
//! `detect_filesystem_type` and `open_filesystem`.
//!
//! `DRIVERS` is the whole routing table. Each row has a probe and an opener;
//! rows are tried in order and the order is rusty-backup's (NTFS and exFAT by
//! OEM ID before the looser FAT heuristic). To add a filesystem, add its crate
//! and one row, in the position rusty-backup probes it.
//!
//! The FAT probe is copied from rusty-backup: a leading x86 JMP is only FAT
//! when the BPB is plausible, because boot loaders installed on ext volumes
//! start with the same bytes.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{anyhow, Result};
use disk_core::entry::{EntryType, FileEntry};
use disk_core::filesystem::{Filesystem, FilesystemError};
use fs_pc::{exfat, fat, ntfs};

use crate::partition::Partition;
use crate::source::{ImageSource, ReadSeek};

/// Directory nesting past this is taken for a loop in a damaged filesystem.
const MAX_DEPTH: usize = 256;

type Probe = fn(&mut dyn ReadSeek, u64, &[u8; 512]) -> bool;
type Open = fn(Box<dyn ReadSeek>, u64) -> Result<Box<dyn Filesystem>, FilesystemError>;

struct Driver {
    name: &'static str,
    probe: Probe,
    open: Open,
}

const DRIVERS: &[Driver] = &[
    Driver {
        name: "ntfs",
        probe: |_, _, s| &s[3..11] == b"NTFS    ",
        open: |r, off| Ok(Box::new(ntfs::NtfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "exfat",
        probe: |_, _, s| &s[3..11] == b"EXFAT   ",
        open: |r, off| Ok(Box::new(exfat::ExfatFilesystem::open(r, off)?)),
    },
    Driver {
        name: "fat",
        probe: |_, _, s| {
            let bytes_per_sector = u16::from_le_bytes([s[11], s[12]]);
            let jmp = s[0] == 0xEB || s[0] == 0xE9;
            (jmp && bytes_per_sector != 0 && bytes_per_sector <= 4096 && s[13] != 0)
                || (!jmp && fat::has_fat_boot_start(s))
        },
        open: |r, off| Ok(Box::new(fat::FatFilesystem::open(r, off)?)),
    },
];

/// What opening a partition produced.
pub enum Opened {
    Volume(Volume),
    /// No driver could read it. Keep its raw hash; never compare it by file contents.
    Unparsed {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    /// Devices, sockets, FIFOs recorded inside the filesystem.
    Special,
}

/// One file or folder inside a volume.
#[derive(Debug, Clone)]
pub struct VolumeEntry {
    /// Path inside the volume, `/`-separated, without a leading slash.
    pub path: String,
    pub kind: EntryKind,
    /// Data-fork size in bytes.
    pub size: u64,
    pub mtime_unix: Option<u64>,
    /// Classic Mac type and creator codes, as the raw four bytes.
    pub type_code: Option<[u8; 4]>,
    pub creator_code: Option<[u8; 4]>,
    pub resource_fork_size: u64,
    /// The driver's own handle; private so no rusty-backup type crosses the seam.
    handle: FileEntry,
}

/// An opened filesystem.
pub struct Volume {
    fs: Box<dyn Filesystem>,
    driver: &'static str,
}

/// Detect and open the filesystem on one partition of an image.
pub fn open_volume(src: &dyn ImageSource, partition: &Partition) -> Result<Opened> {
    let mut reader = src.open()?;
    let mut sector0 = [0u8; 512];
    let readable = reader
        .seek(SeekFrom::Start(partition.offset))
        .and_then(|_| reader.read_exact(&mut sector0));
    if let Err(e) = readable {
        return Ok(Opened::Unparsed {
            reason: format!("cannot read the first sector: {e}"),
        });
    }
    let Some(driver) = DRIVERS
        .iter()
        .find(|d| (d.probe)(&mut *reader, partition.offset, &sector0))
    else {
        return Ok(Opened::Unparsed {
            reason: "no filesystem recognised".into(),
        });
    };
    match (driver.open)(reader, partition.offset) {
        Ok(fs) => Ok(Opened::Volume(Volume {
            fs,
            driver: driver.name,
        })),
        // Looked like one and would not open: damaged, or a format variant the driver lacks.
        Err(e) => Ok(Opened::Unparsed {
            reason: format!("{} did not open: {e}", driver.name),
        }),
    }
}

impl Volume {
    /// The driver that opened it: `fat`, `ntfs`, `exfat`.
    pub fn driver(&self) -> &'static str {
        self.driver
    }

    /// The filesystem's own name for itself, e.g. `FAT16`.
    pub fn fs_type(&self) -> String {
        self.fs.fs_type().to_string()
    }

    pub fn label(&self) -> Option<String> {
        self.fs.volume_label().map(str::to_string)
    }

    pub fn total_size(&self) -> u64 {
        self.fs.total_size()
    }

    pub fn used_size(&self) -> u64 {
        self.fs.used_size()
    }

    /// Visit every entry, parents before children. A directory that cannot be
    /// listed is reported through `on_error` and skipped; the walk goes on.
    pub fn walk(
        &mut self,
        visit: &mut dyn FnMut(&VolumeEntry) -> Result<()>,
        on_error: &mut dyn FnMut(&str, &str),
    ) -> Result<()> {
        let root = self
            .fs
            .root()
            .map_err(|e| anyhow!("reading the root: {e}"))?;
        // Folders entered, by where they are: a damaged one may lead back to itself many times.
        let mut entered = HashSet::from([root.location]);
        let mut stack: Vec<(FileEntry, String, usize)> = vec![(root, String::new(), 0)];
        while let Some((dir, dir_path, depth)) = stack.pop() {
            let children = match self.fs.list_directory(&dir) {
                Ok(c) => c,
                Err(e) => {
                    on_error(&dir_path, &e.to_string());
                    continue;
                }
            };
            for child in children {
                if child.name == "." || child.name == ".." {
                    continue;
                }
                let path = if dir_path.is_empty() {
                    child.name.clone()
                } else {
                    format!("{dir_path}/{}", child.name)
                };
                let kind = match child.entry_type {
                    EntryType::File => EntryKind::File,
                    EntryType::Directory => EntryKind::Dir,
                    EntryType::Symlink => EntryKind::Symlink,
                    EntryType::Special => EntryKind::Special,
                };
                let resource_fork_size = if kind == EntryKind::File {
                    self.fs.resource_fork_size(&child)
                } else {
                    0
                };
                let entry = VolumeEntry {
                    path: path.clone(),
                    kind,
                    size: child.size,
                    mtime_unix: child.modified_unix,
                    type_code: child.type_code,
                    creator_code: child.creator_code,
                    resource_fork_size,
                    handle: child,
                };
                visit(&entry)?;
                if kind == EntryKind::Dir {
                    if depth + 1 >= MAX_DEPTH {
                        on_error(&path, "nested too deep; taken for a loop and not entered");
                    } else if !entered.insert(entry.handle.location) {
                        on_error(
                            &path,
                            "a folder seen before; taken for a loop and not entered",
                        );
                    } else {
                        stack.push((entry.handle, path, depth + 1));
                    }
                }
            }
        }
        Ok(())
    }

    /// Stream a file's data fork into `out`. Returns the bytes written.
    pub fn copy_data(&mut self, entry: &VolumeEntry, out: &mut dyn Write) -> Result<u64> {
        self.fs
            .write_file_to(&entry.handle, out)
            .map_err(|e| anyhow!("{}: {e}", entry.path))
    }

    /// Stream a file's resource fork into `out`; zero bytes where there is none.
    pub fn copy_resource_fork(&mut self, entry: &VolumeEntry, out: &mut dyn Write) -> Result<u64> {
        self.fs
            .write_resource_fork_to(&entry.handle, out)
            .map_err(|e| anyhow!("{} (resource fork): {e}", entry.path))
    }
}
