//! Partition-table detection. The stand-in for rusty-backup's
//! `PartitionTable::detect`, covering MBR, GPT, Apple's map and the bare-volume case.
//!
//! A FAT or NTFS boot sector ends in the same 0xAA55 as an MBR, so the
//! signature alone proves nothing. A sector is taken for an MBR only when all
//! four boot flags are 0x00 or 0x80 and at least one entry lies inside the
//! image; otherwise the image is treated as one bare volume and left to
//! filesystem detection.

use std::io::{Read, Seek, SeekFrom};

use anyhow::Result;
use part_tables::apm::Apm;
use part_tables::gpt::Gpt;
use part_tables::mbr::{parse_ebr_chain, Mbr, MbrPartitionEntry};

use crate::source::{ImageSource, ReadSeek};
use crate::SECTOR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// No table: the image is one volume (a floppy, a superfloppy, a bare filesystem).
    None,
    Mbr,
    Gpt,
    /// Apple's partition map, as on every Mac disk before Intel.
    Apm,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::None => "none",
            Scheme::Mbr => "mbr",
            Scheme::Gpt => "gpt",
            Scheme::Apm => "apm",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    /// Position in the table, from 0, empty slots counted. Logical MBR partitions follow the
    /// four primary slots.
    pub index: u32,
    /// Byte offset of the partition within the image.
    pub offset: u64,
    pub size: u64,
    /// What the table calls it. A label for reports, never used to pick a driver.
    pub type_name: String,
    /// The MBR type byte, when the scheme has one.
    pub mbr_type: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionMap {
    pub scheme: Scheme,
    pub partitions: Vec<Partition>,
}

impl PartitionMap {
    /// Whether the image is one volume without a table.
    pub fn is_bare(&self) -> bool {
        self.scheme == Scheme::None
    }
}

/// What the first 64 KiB of a file say about it being an image of a disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// It has the signature of a table or file system.
    Sure,
    /// It could begin with a boot sector, of which there is little to go by.
    Weak,
    None,
}

pub fn looks_like(head: &[u8]) -> Mark {
    let is = |at: usize, mark: &[u8]| head.get(at..at + mark.len()) == Some(mark);
    let apple_map = |block: usize| is(block, b"PM\0\0") && is(block + 4, &[0, 0]);
    if is(512, b"EFI PART")
        || is(3, b"NTFS    ")
        || is(3, b"EXFAT   ")
        || (is(0, b"ER") && apple_map(512))
        || [512, 2048].into_iter().any(apple_map)
    {
        return Mark::Sure;
    }
    // Two bytes are a mark that turns up by chance.
    let volume = [b"BD", b"H+", b"HX", &[0xD2, 0xD7]]
        .into_iter()
        .any(|m| is(1024, m));
    if volume || is(1024 + 56, &[0x53, 0xEF]) || is(510, &[0x55, 0xAA]) {
        return Mark::Weak;
    }
    // A floppy made on another system may lack even the 55 AA.
    let floppy = matches!(head.first(), Some(0xEB | 0xE9)) && is(11, &[0, 2]);
    if floppy {
        Mark::Weak
    } else {
        Mark::None
    }
}

fn bare(len: u64) -> PartitionMap {
    PartitionMap {
        scheme: Scheme::None,
        partitions: vec![Partition {
            index: 0,
            offset: 0,
            size: len,
            type_name: "whole image".into(),
            mbr_type: None,
        }],
    }
}

/// Read the partition table of an image. Never fails on a table it does not
/// recognise: that is a bare volume.
pub fn read_partition_map(src: &dyn ImageSource) -> Result<PartitionMap> {
    read_partition_map_in(&mut *src.open()?, src.size()?)
}

/// The same on a reader of an image of `len` bytes.
pub fn read_partition_map_in(mut reader: &mut dyn ReadSeek, len: u64) -> Result<PartitionMap> {
    if len < SECTOR {
        return Ok(bare(len));
    }
    let mut sector0 = [0u8; 512];
    reader.seek(SeekFrom::Start(0))?;
    reader.read_exact(&mut sector0)?;

    if let Some(map) = apple(&mut reader, &sector0, len) {
        return Ok(map);
    }

    let flags_ok = (0..4).all(|i| matches!(sector0[446 + 16 * i], 0x00 | 0x80));
    let Some(mbr) = Mbr::parse(&sector0).ok().filter(|_| flags_ok) else {
        return Ok(bare(len));
    };

    if mbr.is_protective_gpt() {
        // A protective MBR whose GPT does not parse is damage, not a bare volume: say so.
        let gpt = Gpt::parse(&mut reader)?;
        let partitions = gpt
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.is_empty())
            .filter_map(|(i, e)| {
                // An entry that starts outside the image is damage, as in an MBR.
                let offset = e.first_lba.checked_mul(SECTOR).filter(|at| *at < len)?;
                Some(Partition {
                    index: i as u32,
                    offset,
                    size: e.size_bytes(),
                    type_name: e.type_name().to_string(),
                    mbr_type: None,
                })
            })
            .collect();
        return Ok(PartitionMap {
            scheme: Scheme::Gpt,
            partitions,
        });
    }

    let mut entries: Vec<(usize, MbrPartitionEntry)> = Vec::new();
    let mut logical: Vec<MbrPartitionEntry> = Vec::new();
    for (i, e) in mbr
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.is_empty())
    {
        if e.is_extended() {
            // A broken chain loses the logical partitions, not the primaries.
            logical.extend(parse_ebr_chain(&mut reader, e.start_lba).unwrap_or_default());
        } else {
            entries.push((i, e.clone()));
        }
    }
    entries.extend((mbr.entries.len()..).zip(logical));
    let partitions: Vec<Partition> = entries
        .iter()
        .filter(|(_, e)| e.start_lba > 0 && (e.start_lba as u64) * SECTOR < len)
        .map(|(i, e)| Partition {
            index: *i as u32,
            offset: e.start_lba as u64 * SECTOR,
            size: e.size_bytes(),
            type_name: e.partition_type_name().to_string(),
            mbr_type: Some(e.partition_type),
        })
        .collect();
    if partitions.is_empty() {
        return Ok(bare(len));
    }
    Ok(PartitionMap {
        scheme: Scheme::Mbr,
        partitions,
    })
}

/// Apple's map, whose first block may be missing on a disc. Its own entry, drivers and free
/// space are left out: none of them holds files.
fn apple(reader: &mut &mut dyn ReadSeek, sector0: &[u8; 512], len: u64) -> Option<PartitionMap> {
    let map = match &sector0[..2] {
        b"ER" => Apm::parse(reader).ok()?,
        _ => {
            let block = [512u32, 1024, 2048].into_iter().find(|b| {
                let mut mark = [0; 4];
                let read = reader
                    .seek(SeekFrom::Start(*b as u64))
                    .and_then(|_| reader.read_exact(&mut mark));
                read.is_ok() && &mark == b"PM\0\0"
            })?;
            Apm::parse_no_ddr(reader, block).ok()?
        }
    };
    let block = map.ddr.block_size as u64;
    let partitions: Vec<Partition> = map
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_data_partition())
        .filter_map(|(i, e)| {
            let offset = (e.start_block as u64)
                .checked_mul(block)
                .filter(|at| *at < len)?;
            Some(Partition {
                index: i as u32,
                offset,
                size: e.size_bytes(map.ddr.block_size),
                type_name: match e.name.trim() {
                    "" => e.partition_type.clone(),
                    name => name.to_string(),
                },
                mbr_type: None,
            })
        })
        .collect();
    (!partitions.is_empty()).then_some(PartitionMap {
        scheme: Scheme::Apm,
        partitions,
    })
}
