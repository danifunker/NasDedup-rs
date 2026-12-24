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
use fs_amiga::{affs, pfs3, sfs};
use fs_apfs::apfs;
use fs_apple2::prodos;
use fs_hpfs::hpfs;
use fs_mac::{hfs, hfsplus, mfs};
use fs_pc::{exfat, fat, ntfs};
use fs_squashfs::squashfs;
use fs_unix::{bfs, btrfs, efs, ext, jfs, minix, reiserfs, ufs};
use fs_xfs::xfs;

use crate::partition::Partition;
use crate::source::{ImageSource, ReadSeek};

/// Directory nesting past this is taken for a loop in a damaged filesystem.
const MAX_DEPTH: usize = 256;

type Probe = fn(&mut dyn ReadSeek, u64, &[u8; 512]) -> bool;
type Open =
    for<'a> fn(Box<dyn ReadSeek + 'a>, u64) -> Result<Box<dyn Filesystem + 'a>, FilesystemError>;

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
        name: "squashfs",
        probe: |_, _, s| &s[..4] == b"hsqs",
        open: |r, off| Ok(Box::new(squashfs::SquashfsFilesystem::open(r, off)?)),
    },
    // Its boot sector would pass for one of FAT.
    Driver {
        name: "hpfs",
        probe: |mut r, off, _| hpfs::looks_like_hpfs(&mut r, off),
        open: |r, off| Ok(Box::new(hpfs::HpfsFilesystem::open(r, off)?)),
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
    Driver {
        name: "xfs",
        probe: |_, _, s| &s[..4] == b"XFSB",
        open: |r, off| Ok(Box::new(xfs::XfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "apfs",
        probe: |_, _, s| apfs::detect_apfs(s),
        open: |r, off| Ok(Box::new(apfs::ApfsFilesystem::open(r, off)?)),
    },
    // An HFS volume that only wraps an HFS+ one is opened as that.
    Driver {
        name: "hfsplus",
        probe: |r, off, _| {
            let mark = bytes_at::<128>(r, off + 1024);
            matches!(&mark[..2], b"H+" | b"HX") || (&mark[..2] == b"BD" && &mark[124..126] == b"H+")
        },
        open: |r, off| Ok(Box::new(hfsplus::HfsPlusFilesystem::open(r, off)?)),
    },
    Driver {
        name: "hfs",
        probe: |r, off, _| &bytes_at::<2>(r, off + 1024) == b"BD",
        open: |r, off| Ok(Box::new(hfs::HfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "mfs",
        probe: |r, off, _| bytes_at::<2>(r, off + 1024) == [0xD2, 0xD7],
        open: |r, off| Ok(Box::new(mfs::MfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "ext",
        probe: |r, off, _| bytes_at::<2>(r, off + 1024 + 56) == [0x53, 0xEF],
        open: |r, off| Ok(Box::new(ext::ExtFilesystem::open(r, off)?)),
    },
    Driver {
        name: "prodos",
        probe: |r, off, _| {
            let b = bytes_at::<37>(r, off + 1024);
            b[..2] == [0, 0] && b[4] >> 4 == 15 && b[4] & 15 != 0 && b[35..] == [39, 13]
        },
        open: |r, off| Ok(Box::new(prodos::ProDosFilesystem::open(r, off)?)),
    },
    Driver {
        name: "minix",
        probe: |r, off, _| minix::detect_magic(&bytes_at::<512>(r, off + 1024)).is_some(),
        open: |r, off| Ok(Box::new(minix::MinixFilesystem::open(r, off)?)),
    },
    Driver {
        name: "efs",
        probe: |r, off, _| {
            let mark = bytes_at::<4>(r, off + 512 + 28);
            matches!(u32::from_be_bytes(mark), 0x0007_2959 | 0x0007_295A)
        },
        open: |r, off| Ok(Box::new(efs::EfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "bfs",
        probe: |mut r, off, _| {
            bfs::BfsFilesystem::<Box<dyn ReadSeek>>::detect(&mut r, off).is_some()
        },
        open: |r, off| Ok(Box::new(bfs::BfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "affs",
        probe: |_, _, s| &s[..3] == b"DOS" && s[3] <= 7,
        open: |r, off| Ok(Box::new(affs::AffsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "pfs3",
        probe: |mut r, off, _| pfs3::looks_like_pfs3(&mut r, off),
        open: |r, off| Ok(Box::new(pfs3::Pfs3Filesystem::open(r, off)?)),
    },
    Driver {
        name: "sfs",
        probe: |mut r, off, _| sfs::looks_like_sfs(&mut r, off),
        open: |r, off| Ok(Box::new(sfs::SfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "btrfs",
        probe: |r, off, _| &bytes_at::<8>(r, off + 0x1_0040) == b"_BHRfS_M",
        open: |r, off| Ok(Box::new(btrfs::BtrfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "reiserfs",
        probe: |r, off, _| {
            let mark = bytes_at::<9>(r, off + 0x1_0000 + 52);
            mark.starts_with(b"ReIsErFs") || &mark == b"ReIsEr2Fs"
        },
        open: |r, off| Ok(Box::new(reiserfs::ReiserFsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "ufs",
        probe: |r, off, _| {
            [8192, 65536]
                .into_iter()
                .any(|at| ufs::is_ufs_magic(bytes_at::<4>(r, off + at + 1372), at == 8192))
        },
        open: |r, off| Ok(Box::new(ufs::UfsFilesystem::open(r, off)?)),
    },
    Driver {
        name: "jfs",
        probe: |r, off, _| &bytes_at::<4>(r, off + 0x8000) == b"JFS1",
        open: |r, off| Ok(Box::new(jfs::JfsFilesystem::open(r, off)?)),
    },
];

/// Zeros where the image has no such place.
fn bytes_at<const N: usize>(r: &mut dyn ReadSeek, at: u64) -> [u8; N] {
    let mut out = [0; N];
    let read = r
        .seek(SeekFrom::Start(at))
        .and_then(|_| r.read_exact(&mut out));
    match read {
        Ok(()) => out,
        Err(_) => [0; N],
    }
}

/// What opening a partition produced.
pub enum Opened<'a> {
    Volume(Volume<'a>),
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
pub struct Volume<'a> {
    fs: Box<dyn Filesystem + 'a>,
    driver: &'static str,
}

/// Detect and open the filesystem on one partition of an image.
pub fn open_volume(src: &dyn ImageSource, partition: &Partition) -> Result<Opened<'static>> {
    open_volume_in(src.open()?, partition)
}

/// The same on a reader of the whole image.
pub fn open_volume_in<'a>(
    mut reader: Box<dyn ReadSeek + 'a>,
    partition: &Partition,
) -> Result<Opened<'a>> {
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

impl Volume<'_> {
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
                // A Mac name may hold a slash, which macOS itself shows as a colon.
                let name = child.name.replace('/', ":");
                let path = if dir_path.is_empty() {
                    name
                } else {
                    format!("{dir_path}/{name}")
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
