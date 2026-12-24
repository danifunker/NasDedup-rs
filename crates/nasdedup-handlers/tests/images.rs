//! Discs and disk images (docs/PLAN.md milestone 4), made here byte by byte or by rusty-backup's
//! own formatters. Real ones are in the set of `scripts/nas-test-set.py`.
#![cfg(all(
    feature = "zip",
    feature = "chd",
    feature = "disc",
    feature = "rb-disk"
))]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use disk_core::filesystem::{
    CreateDirectoryOptions, CreateFileOptions, EditableFilesystem, Filesystem,
};
use fs_mac::hfs::{create_blank_hfs, HfsFilesystem};
use fs_pc::fat::{create_blank_fat, FatFilesystem};
use nasdedup_core::duplicates::extracted;
use nasdedup_core::query::{contents, MemberRow};
use nasdedup_core::{run_scan, Db, Rules, ScanOptions};

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
    rules: Rules,
}

/// What a scan found inside one image: the kind of each member, and whether it was read.
type Listed = BTreeMap<String, (String, bool)>;

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tree");
        fs::create_dir(&root).unwrap();
        fs::create_dir(tmp.path().join("scratch")).unwrap();
        let db = Db::open_in_memory().unwrap();
        let rules = Rules::builtin();
        Fixture {
            tmp,
            root,
            db,
            rules,
        }
    }

    fn write(&self, name: &str, data: &[u8]) {
        fs::write(self.root.join(name), data).unwrap();
    }

    /// With the built-in rules, which have to know the names.
    fn scan(&mut self) {
        let mut opts = ScanOptions::new(&self.root, self.rules.clone());
        opts.handlers = nasdedup_handlers::registry(&[]);
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        let report = run_scan(&mut self.db, &opts).unwrap();
        assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
    }

    /// Members of members are listed below them.
    fn listed(&self, name: &str) -> Listed {
        let found = contents(&self.db, &self.root.join(name)).unwrap();
        let read = |m: &MemberRow| m.sha256.is_some();
        let rows = found.members.iter();
        rows.map(|m| (m.path.clone(), (m.kind.clone(), read(m))))
            .collect()
    }

    fn unpacked(&self) -> Vec<String> {
        let rows = extracted(&self.db).unwrap();
        let name = |p: &str| p.rsplit('/').next().unwrap().to_string();
        let mut out: Vec<String> = rows.iter().map(|r| name(&r.path)).collect();
        out.sort();
        out
    }
}

fn names(listed: &Listed) -> Vec<&str> {
    listed.keys().map(String::as_str).collect()
}

fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };
    (0..len).map(|_| next()).collect()
}

/// A file from `tests/data`, unpacked.
fn data(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}.gz", env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    let packed = fs::File::open(path).unwrap();
    flate2::read::GzDecoder::new(packed)
        .read_to_end(&mut out)
        .unwrap();
    out
}

// --- making images ----------------------------------------------------------

fn both_endian(n: u32) -> Vec<u8> {
    [n.to_le_bytes(), n.to_be_bytes()].concat()
}

fn record(name: &[u8], sector: u32, bytes: usize, flags: u8) -> Vec<u8> {
    let mut r = vec![0, 0];
    r.extend(both_endian(sector));
    r.extend(both_endian(bytes as u32));
    r.extend([120, 1, 2, 3, 4, 5, 0, flags, 0, 0, 1, 0, 0, 1]);
    r.push(name.len() as u8);
    r.extend(name);
    if r.len() % 2 == 1 {
        r.push(0);
    }
    r[0] = r.len() as u8;
    r
}

/// An ISO with `READ.ME` in the root and `DIR/BIG.DAT`, the latter in two pieces.
fn iso(small: &[u8], big: &[u8]) -> Vec<u8> {
    const S: usize = 2048;
    let cut = S * 2;
    let mut image = vec![0; 22 * S];
    let mut put = |sector: usize, data: &[u8]| {
        let end = sector * S + data.len().next_multiple_of(S);
        if image.len() < end {
            image.resize(end, 0);
        }
        image[sector * S..sector * S + data.len()].copy_from_slice(data);
    };
    let mut descriptor = b"\x01CD001\x01".to_vec();
    descriptor.resize(156, 0);
    descriptor.extend(record(&[0], 18, S, 2));
    put(16, &descriptor);
    put(17, b"\xffCD001\x01");
    let own = [record(&[0], 18, S, 2), record(&[1], 18, S, 2)].concat();
    let root = [
        own,
        record(b"DIR", 19, S, 2),
        record(b"READ.ME;1", 20, small.len(), 0),
    ];
    put(18, &root.concat());
    let dir = [
        record(&[0], 19, S, 2),
        record(&[1], 18, S, 2),
        record(b"BIG.DAT;1", 21, cut, 0x80),
        record(b"BIG.DAT;1", 30, big.len() - cut, 0),
    ];
    put(19, &dir.concat());
    put(20, small);
    put(21, &big[..cut]);
    put(30, &big[cut..]);
    image
}

/// The same disc in raw sectors, and then sound.
fn raw(iso: &[u8], sound: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, data) in iso.chunks(2048).enumerate() {
        out.extend([0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0]);
        out.extend([(n / 4500) as u8, (n / 75 % 60) as u8, (n % 75) as u8, 1]);
        out.extend(data);
        out.extend([0x5A; 288]);
    }
    out.extend(sound);
    out
}

/// A CHD that is not compressed.
fn chd(content: &[u8], hunk: usize, unit: u32, tracks: &[&str]) -> Vec<u8> {
    let hunks = content.len().div_ceil(hunk);
    let map = 124;
    let first = (map + hunks * 4).next_multiple_of(hunk);
    let data_end = first + hunks * hunk;
    let mut out = b"MComprHD".to_vec();
    out.extend(124u32.to_be_bytes());
    out.extend(5u32.to_be_bytes());
    out.extend([0; 16]);
    out.extend((content.len() as u64).to_be_bytes());
    out.extend((map as u64).to_be_bytes());
    let meta = if tracks.is_empty() { 0 } else { data_end };
    out.extend((meta as u64).to_be_bytes());
    out.extend((hunk as u32).to_be_bytes());
    out.extend(unit.to_be_bytes());
    out.resize(map, 0);
    for n in 0..hunks {
        out.extend(((first / hunk + n) as u32).to_be_bytes());
    }
    out.resize(first, 0);
    out.extend(content);
    out.resize(data_end, 0);
    for (n, track) in tracks.iter().enumerate() {
        let text = [track.as_bytes(), &[0]].concat();
        let next = match n + 1 < tracks.len() {
            true => out.len() + 16 + text.len(),
            false => 0,
        };
        out.extend(b"CHT2");
        out.extend((0x0100_0000 | text.len() as u32).to_be_bytes());
        out.extend((next as u64).to_be_bytes());
        out.extend(text);
    }
    out
}

/// What `chdman createcd` puts in a CHD: 2448 bytes a frame, sound turned, tracks filled up.
fn cd_frames(sectors: &[u8], size: usize, sound: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for sector in sectors.chunks(size) {
        let start = out.len();
        out.extend(sector);
        if sound {
            out[start..].chunks_exact_mut(2).for_each(|s| s.swap(0, 1));
        }
        out.resize(start + 2448, 0);
    }
    let frames = out.len() / 2448;
    out.resize(frames.next_multiple_of(4) * 2448, 0);
    out
}

fn fill(fs: &mut dyn EditableFilesystem, files: &[(&str, &[u8])]) {
    let root = fs.root().unwrap();
    let sub = fs
        .create_directory(&root, "SUB", &CreateDirectoryOptions::default())
        .unwrap();
    for (name, data) in files {
        let options = CreateFileOptions::default();
        let (folder, name) = match name.strip_prefix("SUB:") {
            Some(name) => (&sub, name),
            None => (&root, *name),
        };
        let len = data.len() as u64;
        fs.create_file(folder, name, &mut &data[..], len, &options)
            .unwrap();
    }
}

/// An HFS volume with a file that has both forks.
fn hfs(text: &[u8], fork: &[u8]) -> Vec<u8> {
    let mut image = create_blank_hfs(4 << 20, 4096, "Small Disk").unwrap();
    let mut fs = HfsFilesystem::open(Cursor::new(&mut image), 0).unwrap();
    fill(&mut fs, &[("CD/DVD Driver", text), ("SUB:Note", b"note")]);
    let root = fs.root().unwrap();
    let all = fs.list_directory(&root).unwrap();
    let file = all.iter().find(|e| e.name.contains("Driver")).unwrap();
    fs.write_resource_fork(file, &mut &fork[..], fork.len() as u64)
        .unwrap();
    fs.sync_metadata().unwrap();
    drop(fs);
    image
}

/// Apple's partition map with one partition that holds `volume`.
fn mac_disk(volume: &[u8]) -> Vec<u8> {
    let blocks = (volume.len() / 512) as u32;
    let mut out = vec![0; 64 * 512];
    out[..2].copy_from_slice(b"ER");
    out[2..4].copy_from_slice(&512u16.to_be_bytes());
    out[4..8].copy_from_slice(&(64 + blocks).to_be_bytes());
    let entries = [
        ("Apple", "Apple_partition_map", 1, 63),
        ("MacOS", "Apple_HFS", 64, blocks),
        ("Odd", "Apple_UNIX_SVR2", 64 + blocks, 8),
    ];
    for (n, (name, kind, start, count)) in entries.iter().enumerate() {
        let at = 512 * (n + 1);
        out[at..at + 2].copy_from_slice(b"PM");
        out[at + 4..at + 8].copy_from_slice(&(entries.len() as u32).to_be_bytes());
        out[at + 8..at + 12].copy_from_slice(&start.to_be_bytes());
        out[at + 12..at + 16].copy_from_slice(&count.to_be_bytes());
        out[at + 16..at + 16 + name.len()].copy_from_slice(name.as_bytes());
        out[at + 48..at + 48 + kind.len()].copy_from_slice(kind.as_bytes());
        out[at + 84..at + 88].copy_from_slice(&count.to_be_bytes());
    }
    out.extend(volume);
    out.extend(noise(8 * 512, 7));
    out
}

fn zip_of(name: &str, data: &[u8]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    z.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(data).unwrap();
    z.finish().unwrap().into_inner()
}

// --- the tests --------------------------------------------------------------

// Milestone 4: "Optical images (ISO, BIN/CUE, CHD)", and one disc in every form is one disc.
#[test]
fn a_disc_is_the_same_as_an_iso_a_bin_and_a_chd() {
    let mut fx = Fixture::new();
    let (small, big) = (b"read me".to_vec(), noise(9000, 1));
    let iso = iso(&small, &big);
    let sound = noise(2352 * 3, 2);
    let bin = raw(&iso, &sound);
    let data_frames = iso.len() / 2048;
    let frames = [
        cd_frames(&bin[..data_frames * 2352], 2352, false),
        cd_frames(&sound, 2352, true),
    ]
    .concat();
    let data = format!("TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{data_frames} PREGAP:0");
    let audio = "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:3 PREGAP:0";
    fx.write("game.iso", &iso);
    fx.write("game.bin", &bin);
    fx.write("game.chd", &chd(&frames, 2448 * 4, 2448, &[&data, audio]));
    let cooked = cd_frames(&iso, 2048, false);
    let plain = format!("TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{data_frames} PREGAP:0");
    fx.write("plain.chd", &chd(&cooked, 2448 * 4, 2448, &[&plain]));
    fx.write("dir-big.dat", &big);
    fx.scan();

    let files = ["DIR", "DIR/BIG.DAT", "READ.ME"];
    assert_eq!(names(&fx.listed("game.iso")), files);
    let bin = fx.listed("game.bin");
    assert_eq!(
        names(&bin),
        [
            "track 01.iso",
            "track 01.iso/DIR",
            "track 01.iso/DIR/BIG.DAT",
            "track 01.iso/READ.ME",
            "track 02.audio"
        ]
    );
    let of_chd = fx.listed("game.chd");
    assert!(
        of_chd.contains_key("game.bin/track 01.iso/DIR/BIG.DAT"),
        "{of_chd:?}"
    );
    assert!(fx.listed("plain.chd").contains_key("plain.iso/READ.ME"));
    // Each CHD is known to hold no more than an image that lies beside it.
    assert_eq!(fx.unpacked(), ["game.chd", "plain.chd"]);
    // A file inside is known by its contents, also one that is in two pieces.
    let hash = "SELECT COUNT(*) FROM members m JOIN entries e ON e.content_hash = m.content_hash
                WHERE m.path = 'DIR/BIG.DAT' AND e.name = 'dir-big.dat'";
    let found: i64 = fx.db.conn.query_row(hash, [], |r| r.get(0)).unwrap();
    assert_eq!(found, 1);
}

// Milestone 4: "The same disk image as raw, CHD and zipped raw is recognised as one image", and
// "each file with data fork, resource fork".
#[test]
fn a_mac_disk_is_the_same_raw_as_a_chd_and_zipped() {
    let mut fx = Fixture::new();
    let volume = hfs(b"data", b"the resource fork");
    let disk = mac_disk(&volume);
    fx.write("disk.hda", &disk);
    fx.write("disk.chd", &chd(&disk, 4096, 512, &[]));
    fx.write("disk.zip", &zip_of("disk.hda", &disk));
    fx.write("bare.hfv", &volume);
    fx.write("fork.bin", b"the resource fork");
    fx.scan();
    let raw = fx.listed("disk.hda");
    let expected = [
        ("2 MacOS/CD:DVD Driver", "file"),
        ("2 MacOS/CD:DVD Driver/..namedfork/rsrc", "fork"),
        ("2 MacOS/SUB", "dir"),
        ("2 MacOS/SUB/Note", "file"),
        ("3 Odd", "partition"),
    ];
    for (path, kind) in expected {
        let (found, read) = raw.get(path).unwrap_or_else(|| panic!("{path}: {raw:?}"));
        assert_eq!((found.as_str(), *read), (kind, kind != "dir"), "{path}");
    }
    let with = |above: &str, l: &Listed| -> Vec<String> {
        let inner = l.keys().filter_map(|k| k.strip_prefix(above));
        inner.map(str::to_string).collect()
    };
    let inside = with("", &raw);
    assert_eq!(with("disk.img/", &fx.listed("disk.chd")), inside);
    assert_eq!(with("disk.hda/", &fx.listed("disk.zip")), inside);
    assert!(fx.listed("bare.hfv").contains_key("SUB/Note"));
    assert_eq!(fx.unpacked(), ["disk.chd", "disk.zip"]);
}

#[test]
fn a_floppy_is_opened_and_what_only_has_the_name_of_an_image_is_not() {
    let mut fx = Fixture::new();
    let mut floppy = create_blank_fat(1_474_560, Some("BOOT")).unwrap();
    let mut fs = FatFilesystem::open(Cursor::new(&mut floppy), 0).unwrap();
    fill(&mut fs, &[("A.TXT", b"a"), ("SUB:B.TXT", b"b")]);
    fs.sync_metadata().unwrap();
    drop(fs);
    fx.write("boot.img", &floppy);
    fx.write("firmware.bin", &noise(70_000, 3));
    fx.write("empty.iso", b"");
    fx.write("photo.img", &noise(300, 4));
    fx.scan();
    assert_eq!(names(&fx.listed("boot.img")), ["A.TXT", "SUB", "SUB/B.TXT"]);
    let opened = "SELECT COUNT(*) FROM containers WHERE handler_id <> 'none'";
    let opened: i64 = fx.db.conn.query_row(opened, [], |r| r.get(0)).unwrap();
    assert_eq!(opened, 1);
}

// An image is as little to be trusted as an archive: whatever is in it, the scan goes on.
#[test]
fn damaged_images_neither_hang_nor_end_a_scan() {
    let mut fx = Fixture::new();
    let mac = mac_disk(&hfs(b"data", b"fork"));
    let disc = iso(b"read me", &noise(9000, 5));
    let chd = chd(&mac[..1 << 20], 4096, 512, &[]);
    let images = [("hda", &mac), ("iso", &disc), ("chd", &chd)];
    let started = Instant::now();
    for (ending, good) in images {
        fx.write(&format!("short.{ending}"), &good[..good.len() / 3]);
        for n in 0..12u32 {
            let mut bad = good.clone();
            // Where the structures are: near the start, and for a disc from sector 16 on.
            let area = if ending == "iso" {
                32768..45056
            } else {
                512..60_000
            };
            for (i, b) in noise(40, n + 9).chunks(2).enumerate() {
                let far = u16::from_le_bytes([b[0], b[1]]) as usize * (i + 1);
                bad[area.start + far % area.len()] ^= b[0] | 1;
            }
            fx.write(&format!("bad{n}.{ending}"), &bad);
        }
    }
    fx.scan();
    assert!(started.elapsed() < Duration::from_secs(60));
    // A loop: the folder in the root is the root.
    let mut fx = Fixture::new();
    let mut looped = disc.clone();
    let at = looped.windows(3).position(|w| w == b"DIR").unwrap() - 33;
    looped[at + 2..at + 10].copy_from_slice(&both_endian(18));
    fx.write("loop.iso", &looped);
    fx.scan();
    assert_eq!(names(&fx.listed("loop.iso")), ["DIR", "READ.ME"]);
}

// M4: the disks of virtual machines hold what the plain image does, compressed or not.
#[test]
fn a_disk_is_the_same_in_every_form_a_virtual_machine_has_for_it() {
    let mut fx = Fixture::new();
    let forms = [
        "disk.img",
        "disk.vhd",
        "disk.vhdx",
        "disk.vdi",
        "disk.qcow2",
        "disk.vmdk",
    ];
    for name in forms {
        fx.write(name, &data(name));
    }
    fx.scan();
    let plain = contents(&fx.db, &fx.root.join("disk.img")).unwrap().members;
    let hashes = |m: &[MemberRow]| -> Vec<_> {
        m.iter()
            .map(|m| (m.path.clone(), m.sha256.clone()))
            .collect()
    };
    assert!(plain.iter().any(|m| m.path == "in.tar/hello.txt"));
    assert!(plain.iter().any(|m| m.path == "sub/numbers.txt"));
    for name in &forms[1..] {
        let found = contents(&fx.db, &fx.root.join(name)).unwrap();
        assert!(found.complete, "{name}: {:?}", found.note);
        assert_eq!(hashes(&found.members), hashes(&plain), "{name}");
    }
}

/// A DMG with one piece of each kind it can be made of here.
fn dmg(disk: &[u8]) -> Vec<u8> {
    const PIECE: usize = 1 << 19;
    let mut out = Vec::new();
    let mut table = b"mish\0\0\0\x01".to_vec();
    table.resize(200, 0);
    let pieces: Vec<&[u8]> = disk.chunks(PIECE).collect();
    table.extend((pieces.len() as u32 + 1).to_be_bytes());
    for (i, piece) in pieces.iter().enumerate() {
        let (kind, packed) = match i % 3 {
            _ if piece.iter().all(|b| *b == 0) => (2u32, Vec::new()),
            0 => (1, piece.to_vec()),
            1 => {
                let mut w = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
                w.write_all(piece).unwrap();
                (0x8000_0005, w.finish().unwrap())
            }
            _ => {
                let mut w = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
                w.write_all(piece).unwrap();
                (0x8000_0006, w.finish().unwrap())
            }
        };
        table.extend(kind.to_be_bytes());
        table.extend([0; 4]);
        let sectors = |n: usize| (n as u64 / 512).to_be_bytes();
        table.extend(sectors(i * PIECE));
        table.extend(sectors(piece.len()));
        table.extend((out.len() as u64).to_be_bytes());
        table.extend((packed.len() as u64).to_be_bytes());
        out.extend(packed);
    }
    table.extend(0xFFFF_FFFFu32.to_be_bytes());
    table.extend([0; 36]);
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for three in table.chunks(3) {
        let n = three.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - three.len()));
        for i in 0..=three.len() {
            text.push(LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    let list = format!("<plist><key>blkx</key><array><data>\n{text}\n</data></array></plist>");
    let at = out.len() as u64;
    out.extend(list.bytes());
    let mut foot = b"koly\0\0\0\x04\0\0\x02\0".to_vec();
    foot.resize(0xD8, 0);
    foot.extend(at.to_be_bytes());
    foot.extend((list.len() as u64).to_be_bytes());
    foot.resize(512, 0);
    out.extend(foot);
    out
}

// M4: a DMG, whose pieces are packed each in its own way. LZFSE and XZ only by hand, on a real one.
#[test]
fn a_dmg_is_read_piece_by_piece() {
    let mut fx = Fixture::new();
    let disk = data("disk.img");
    fx.write("disk.img", &disk);
    let packed = dmg(&disk);
    assert!(packed.len() < disk.len());
    fx.write("disk.dmg", &packed);
    // One that was never packed is the disk itself.
    fx.write("plain.dmg", &disk);
    fx.write("cut.dmg", &packed[..packed.len() - 600]);
    fx.scan();
    assert!(fx.listed("disk.img").contains_key("sub/numbers.txt"));
    assert_eq!(fx.listed("disk.dmg"), fx.listed("disk.img"));
    assert_eq!(fx.listed("plain.dmg"), fx.listed("disk.img"));
}

// M4: what rests on another file, or was not closed, is said to be so and never half read.
#[test]
fn an_image_that_is_not_whole_says_why() {
    let mut fx = Fixture::new();
    let mut child = data("disk.qcow2");
    child[8..16].copy_from_slice(&500u64.to_be_bytes());
    fx.write("child.qcow2", &child);
    let mut open = data("disk.vhdx");
    for head in [64 << 10, 128 << 10] {
        open[head + 48] = 1;
    }
    fx.write("open.vhdx", &open);
    fx.write("list.vmdk", b"# Disk DescriptorFile\nversion=1\n");
    fx.scan();
    for (name, why) in [
        ("child.qcow2", "changes to another disk"),
        ("open.vhdx", "not closed properly"),
        ("list.vmdk", "in other files"),
    ] {
        let found = contents(&fx.db, &fx.root.join(name)).unwrap();
        assert!(!found.complete && found.members.is_empty(), "{name}");
        assert!(found.note.unwrap().contains(why), "{name}");
    }
}

// M4: UDF as Windows writes it, and both sides of a disc for Mac and PC.
#[test]
fn udf_and_the_mac_side_of_a_disc_are_read() {
    let mut fx = Fixture::new();
    fx.write("udf.iso", &data("win250.iso"));
    fx.write("hybrid.iso", &data("hybrid.iso"));
    fx.scan();
    let udf = fx.listed("udf.iso");
    let want = [
        "hello.txt",
        "in.tar",
        "in.tar/hello.txt",
        "sub",
        "sub/numbers.txt",
    ];
    assert_eq!(names(&udf), want);
    let hybrid = fx.listed("hybrid.iso");
    for name in want {
        assert!(hybrid.contains_key(name), "{name}");
        let mac = format!("Mac side/{name}");
        assert_eq!(hybrid.get(&mac), hybrid.get(name), "{mac}");
    }
}

// M4: a Dreamcast disc. Its files lie in the last track, their list in the third.
#[test]
fn a_dreamcast_disc_is_read_as_one_and_by_track() {
    let mut fx = Fixture::new();
    fx.write("game.chd", &data("dreamcast.chd"));
    // It is nearly empty, unlike a real one, and would pass for an archive bomb.
    let rules = include_str!("../../nasdedup-core/src/default_rules.toml");
    fx.rules = Rules::from_toml(&rules.replace("ratio = 2000", "ratio = 200000")).unwrap();
    fx.scan();
    let game = contents(&fx.db, &fx.root.join("game.chd")).unwrap();
    assert!(game.complete, "{:?}", game.note);
    let of = |path: &str| game.members.iter().find(|m| m.path == path);
    for (track, size) in [
        ("track 01.iso", 300 * 2048),
        ("track 02.raw", 300 * 2352),
        ("track 03.iso", 300 * 2048),
        ("track 04.raw", 300 * 2352),
        ("track 05.iso", 300 * 2048),
    ] {
        assert_eq!(of(track).unwrap().size, size, "{track}");
    }
    let numbers = of("outer part.iso/sub/numbers.txt").unwrap();
    let mut wanted = String::new();
    (1..=3000).for_each(|n| wanted.push_str(&format!("{n}\n")));
    assert_eq!(numbers.size, wanted.len() as u64);
    fx.write("numbers.txt", wanted.as_bytes());
    fx.scan();
    let same = "SELECT COUNT(*) FROM entries e JOIN members m ON m.content_hash = e.content_hash \
                WHERE e.name = 'numbers.txt'";
    let found: i64 = fx.db.conn.query_row(same, [], |r| r.get(0)).unwrap();
    assert!(found > 0);
}

// M5: a Dreamcast game kept as a CHD and as the track files of a GDI is known to be one game.
#[test]
fn a_dreamcast_chd_is_its_gdi_packed() {
    let mut fx = Fixture::new();
    for folder in ["chd", "gdi"] {
        fs::create_dir(fx.root.join(folder)).unwrap();
    }
    fx.write("chd/game.chd", &data("gdi.chd"));
    for track in ["01.bin", "02.raw"] {
        fx.write(&format!("gdi/track{track}"), &data(&format!("gdi{track}")));
    }
    let rules = include_str!("../../nasdedup-core/src/default_rules.toml");
    fx.rules = Rules::from_toml(&rules.replace("ratio = 2000", "ratio = 200000")).unwrap();
    fx.scan();
    // One track is missing.
    assert_eq!(extracted(&fx.db).unwrap().len(), 0);
    fx.write("gdi/track03.bin", &data("gdi03.bin"));
    fx.scan();
    let found = extracted(&fx.db).unwrap();
    let game = found.iter().find(|r| r.path.ends_with("game.chd"));
    let game = game.expect("the CHD was not matched with its tracks");
    assert_eq!(game.files, 3);
    assert_eq!(game.method, "every file matched by SHA-256");
    let place = game.extracted_to.as_ref().unwrap();
    assert!(place.path.ends_with("/gdi"), "{place:?}");
}

// M3: archives inside a RAR are unpacked, those behind others in a solid one too.
#[test]
fn archives_inside_a_rar_are_opened() {
    let mut fx = Fixture::new();
    for name in ["solid4.rar", "solid5.rar"] {
        fx.write(name, &data(name));
    }
    fx.scan();
    for name in ["solid4.rar", "solid5.rar"] {
        let rar = fx.listed(name);
        let want = [
            "first.tar",
            "first.tar/hello.txt",
            "note.txt",
            "second.tar",
            "second.tar/sub/numbers.txt",
        ];
        assert_eq!(names(&rar), want, "{name}");
        // A plain file has its checksum in the listing already, and is left packed.
        assert_eq!(rar["note.txt"], ("file".to_string(), false));
    }
}
