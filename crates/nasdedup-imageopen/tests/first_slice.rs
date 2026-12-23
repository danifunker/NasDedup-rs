//! The first slice end to end, on images built in memory with rusty-backup's
//! own formatters: bare FAT, FAT behind an MBR, FAT behind a GPT, and a
//! partition nothing can read.

use std::io::Cursor;

use disk_core::filesystem::{
    CreateDirectoryOptions, CreateFileOptions, EditableFilesystem, Filesystem,
};
use fs_pc::fat::{create_blank_fat, FatFilesystem};
use nasdedup_imageopen::{
    open_volume, read_partition_map, EntryKind, MemSource, Opened, Scheme, Volume, VolumeEntry,
};
use part_tables::gpt::{build_minimal_gpt, Gpt, Guid};
use part_tables::mbr::build_minimal_mbr;

const MIB: usize = 1024 * 1024;
const HELLO: &[u8] = b"hello from inside a disk image\n";

/// A 16 MiB FAT volume holding `HELLO.TXT` and `SUB/NOTE.TXT`.
fn fat_volume() -> Vec<u8> {
    let mut image = create_blank_fat(16 * MIB as u64, Some("NASDEDUP")).unwrap();
    {
        let mut fs = FatFilesystem::open(Cursor::new(&mut image), 0).unwrap();
        let root = fs.root().unwrap();
        let opts = CreateFileOptions::default();
        fs.create_file(
            &root,
            "HELLO.TXT",
            &mut &HELLO[..],
            HELLO.len() as u64,
            &opts,
        )
        .unwrap();
        let sub = fs
            .create_directory(&root, "SUB", &CreateDirectoryOptions::default())
            .unwrap();
        fs.create_file(&sub, "NOTE.TXT", &mut &b"note"[..], 4, &opts)
            .unwrap();
        fs.sync_metadata().unwrap();
    }
    image
}

fn listing(vol: &mut Volume) -> Vec<VolumeEntry> {
    let mut out = Vec::new();
    vol.walk(
        &mut |e| {
            out.push(e.clone());
            Ok(())
        },
        &mut |path, why| panic!("unreadable folder {path}: {why}"),
    )
    .unwrap();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn expect_the_fat_volume(opened: Opened) {
    let Opened::Volume(mut vol) = opened else {
        panic!("expected a filesystem");
    };
    assert_eq!(vol.driver(), "fat");
    assert!(vol.fs_type().starts_with("FAT"), "{}", vol.fs_type());
    let entries = listing(&mut vol);
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["HELLO.TXT", "SUB", "SUB/NOTE.TXT"]);
    assert_eq!(entries[1].kind, EntryKind::Dir);
    assert_eq!(entries[0].size, HELLO.len() as u64);
    let mut data = Vec::new();
    assert_eq!(
        vol.copy_data(&entries[0], &mut data).unwrap(),
        HELLO.len() as u64
    );
    assert_eq!(data, HELLO);
}

#[test]
fn a_bare_fat_volume_is_one_partition_and_its_files_are_read() {
    let src = MemSource::new(fat_volume());
    let map = read_partition_map(&src).unwrap();
    assert_eq!(map.scheme, Scheme::None);
    assert_eq!(map.partitions.len(), 1);
    assert_eq!(map.partitions[0].offset, 0);
    expect_the_fat_volume(open_volume(&src, &map.partitions[0]).unwrap());
}

#[test]
fn a_fat_partition_behind_an_mbr_is_found_at_its_offset() {
    let fat = fat_volume();
    let sectors = (fat.len() / 512) as u32;
    let mut disk = vec![0u8; MIB];
    disk[..512].copy_from_slice(&build_minimal_mbr(
        0x1234_5678,
        &[(0x06, 2048, sectors, true)],
        16,
        63,
    ));
    disk.extend_from_slice(&fat);

    let src = MemSource::new(disk);
    let map = read_partition_map(&src).unwrap();
    assert_eq!(map.scheme, Scheme::Mbr);
    assert_eq!(map.partitions.len(), 1);
    assert_eq!(map.partitions[0].offset, MIB as u64);
    assert_eq!(map.partitions[0].size, fat.len() as u64);
    assert_eq!(map.partitions[0].mbr_type, Some(0x06));
    expect_the_fat_volume(open_volume(&src, &map.partitions[0]).unwrap());
}

#[test]
fn a_fat_partition_behind_a_gpt_is_found_at_its_offset() {
    let fat = fat_volume();
    let disk_len = (MIB + fat.len() + MIB) as u64;
    let basic_data = Guid::from_string("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7").unwrap();
    let last_lba = 2048 + (fat.len() / 512) as u64 - 1;
    let gpt = build_minimal_gpt(&[(basic_data, 2048, last_lba, "data".into())], disk_len);

    let mut disk = vec![0u8; disk_len as usize];
    disk[..512].copy_from_slice(&Gpt::build_protective_mbr(disk_len / 512));
    let primary = gpt.build_primary_gpt(disk_len / 512);
    disk[512..512 + primary.len()].copy_from_slice(&primary);
    disk[MIB..MIB + fat.len()].copy_from_slice(&fat);

    let src = MemSource::new(disk);
    let map = read_partition_map(&src).unwrap();
    assert_eq!(map.scheme, Scheme::Gpt);
    assert_eq!(map.partitions.len(), 1);
    assert_eq!(map.partitions[0].offset, MIB as u64);
    expect_the_fat_volume(open_volume(&src, &map.partitions[0]).unwrap());
}

// A damaged table must not send the reader outside the image, nor move the other entries.
#[test]
fn an_entry_outside_the_image_is_left_out_and_the_rest_keep_their_places() {
    let disk_len = 4 * MIB as u64;
    let data = Guid::from_string("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7").unwrap();
    let far = u64::MAX / 512 + 2048;
    let parts = [
        (data, far, far + 10, "far".to_string()),
        (data, 2048, 4095, "here".to_string()),
    ];
    let gpt = build_minimal_gpt(&parts, disk_len);
    let mut disk = vec![0u8; disk_len as usize];
    disk[..512].copy_from_slice(&Gpt::build_protective_mbr(disk_len / 512));
    let primary = gpt.build_primary_gpt(disk_len / 512);
    disk[512..512 + primary.len()].copy_from_slice(&primary);
    let map = read_partition_map(&MemSource::new(disk)).unwrap();
    let found: Vec<_> = map.partitions.iter().map(|p| (p.index, p.offset)).collect();
    assert_eq!(found, [(1, MIB as u64)]);
}

// Brief: a partition no filesystem crate can parse is stored as `unparsed`, not guessed at.
#[test]
fn a_partition_nothing_recognises_is_unparsed_not_an_error() {
    let mut disk = vec![0u8; 2 * MIB];
    disk[..512].copy_from_slice(&build_minimal_mbr(1, &[(0x83, 2048, 2048, false)], 16, 63));
    for (i, b) in disk[MIB..].iter_mut().enumerate() {
        *b = (i * 31 % 251) as u8;
    }
    let src = MemSource::new(disk);
    let map = read_partition_map(&src).unwrap();
    assert_eq!(map.scheme, Scheme::Mbr);
    match open_volume(&src, &map.partitions[0]).unwrap() {
        Opened::Unparsed { reason } => assert_eq!(reason, "no filesystem recognised"),
        Opened::Volume(v) => panic!("opened as {}", v.fs_type()),
    }
}

#[test]
fn an_image_too_small_for_a_table_is_a_bare_volume() {
    let src = MemSource::new(vec![0u8; 100]);
    let map = read_partition_map(&src).unwrap();
    assert_eq!(map.scheme, Scheme::None);
    assert!(matches!(
        open_volume(&src, &map.partitions[0]).unwrap(),
        Opened::Unparsed { .. }
    ));
}
