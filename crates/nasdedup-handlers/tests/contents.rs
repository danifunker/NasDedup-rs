//! Level 3 scans over real archives (docs/PLAN.md milestone 3). Each test names what it covers.
#![cfg(all(
    feature = "zip",
    feature = "tar",
    feature = "sevenz",
    feature = "lha",
    feature = "cab"
))]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use nasdedup_core::query::{containers, contents, Contents};
use nasdedup_core::{
    run_scan, run_scan_monitored, Db, Registry, Rules, ScanMonitor, ScanOptions, ScanReport,
};
use zip::write::SimpleFileOptions;

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tree");
        fs::create_dir(&root).unwrap();
        fs::create_dir(tmp.path().join("scratch")).unwrap();
        Fixture {
            tmp,
            root,
            db: Db::open_in_memory().unwrap(),
        }
    }

    fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }

    fn options(&self, rules: &str) -> ScanOptions {
        let rules = format!("default_level = 3\n{rules}");
        let mut opts = ScanOptions::new(&self.root, Rules::from_toml(&rules).unwrap());
        opts.handlers = nasdedup_handlers::registry(opts.rules.externals());
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        opts
    }

    fn scan(&mut self) -> ScanReport {
        self.scan_with("")
    }

    fn scan_with(&mut self, rules: &str) -> ScanReport {
        let opts = self.options(rules);
        run_scan(&mut self.db, &opts).unwrap()
    }

    fn contents(&self, rel: &str) -> Contents {
        contents(&self.db, &self.root.join(rel)).unwrap()
    }

    fn paths(&self, rel: &str) -> Vec<String> {
        let members = self.contents(rel).members;
        members.into_iter().map(|m| m.path).collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        let deflate = SimpleFileOptions::default();
        w.start_file(*name, deflate).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(1_000_000_000);
        b.append_data(&mut h, name, *data).unwrap();
    }
    b.into_inner().unwrap()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

/// Bytes that do not compress, and are not any known format.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let step = |_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    };
    (0..len).map(step).collect()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (std::time::SystemTime, Vec<u8>)> {
    let files = fs::read_dir(root).unwrap().map(|e| e.unwrap().path());
    let read = |p: PathBuf| {
        let modified = fs::symlink_metadata(&p).unwrap().modified().unwrap();
        let data = fs::read(&p).unwrap();
        (p, (modified, data))
    };
    files.map(read).collect()
}

// Acceptance: ten identical copies store one member listing. And nothing scanned is modified.
#[test]
fn ten_copies_store_one_listing_and_the_tree_is_untouched() {
    let mut fx = Fixture::new();
    let data = zip_of(&[("a.txt", b"alpha"), ("dir/b.txt", b"bravo")]);
    for i in 0..10 {
        fx.write(&format!("copy{i}.zip"), &data);
    }
    let before = snapshot(&fx.root);
    let first = fx.scan();
    assert!(snapshot(&fx.root) == before, "the scanned tree changed");
    assert_eq!((first.counts.containers, first.counts.members), (1, 2));
    assert_eq!(fx.count("SELECT COUNT(*) FROM containers"), 1);
    assert_eq!(fx.count("SELECT COUNT(*) FROM members"), 2);
    assert_eq!(containers(&fx.db).unwrap().len(), 10, "found at every copy");
    assert_eq!(fx.paths("copy7.zip"), ["a.txt", "dir/b.txt"]);

    // Containers are re-indexed only when their hash changes: not for a rescan or a rename.
    fs::rename(fx.root.join("copy0.zip"), fx.root.join("renamed.zip")).unwrap();
    assert_eq!(fx.scan().counts.containers, 0);
    assert_eq!(fx.paths("renamed.zip").len(), 2);
    fx.write("copy1.zip", &zip_of(&[("c.txt", b"charlie")]));
    assert_eq!(fx.scan().counts.containers, 1);
    assert_eq!(fx.paths("copy1.zip"), ["c.txt"]);
}

// Acceptance: what a "fully extracted" report needs is stored without unpacking the ZIP:
// every member's size and stored CRC32, to match the files on disk by.
#[test]
fn zip_members_match_their_extracted_files_without_being_unpacked() {
    let mut fx = Fixture::new();
    let files: [(&str, &[u8]); 2] = [("a.txt", b"alpha"), ("sub/b.txt", b"bravo, longer")];
    fx.write("x.zip", &zip_of(&files));
    for (name, data) in files {
        fx.write(&format!("out/{name}"), data);
    }
    fx.write("out/unrelated.txt", b"charlie");
    fx.scan();
    let matched = fx.count(
        "SELECT COUNT(*) FROM members m JOIN entries e
             ON e.size = m.size AND e.crc32 = m.crc32 AND e.deleted_in_scan IS NULL",
    );
    assert_eq!(matched, 2);
    assert_eq!(
        fx.count("SELECT expanded_bytes FROM containers WHERE handler_id = 'zip'"),
        0,
        "nothing was decompressed"
    );
}

// Recursion: a ZIP in a tar.gz in a ZIP, listed with its chain of parents.
#[test]
fn archives_inside_archives_are_listed_with_their_parents() {
    let mut fx = Fixture::new();
    let inner = zip_of(&[("deep.txt", b"deep")]);
    let middle = gzip(&tar_of(&[("notes.txt", b"n"), ("in/inner.zip", &inner)]));
    fx.write(
        "outer.zip",
        &zip_of(&[("m.tar.gz", &middle), ("top.txt", b"t")]),
    );
    fx.write("alone.zip", &inner);
    let report = fx.scan();
    assert_eq!(report.counts.errors, 0);
    assert_eq!(
        fx.paths("outer.zip"),
        [
            "m.tar.gz",
            "m.tar.gz/notes.txt",
            "m.tar.gz/in/inner.zip",
            "m.tar.gz/in/inner.zip/deep.txt",
            "top.txt"
        ]
    );
    // The inner ZIP is the same content as the one lying beside it: one listing for both.
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM members WHERE path = 'deep.txt'"),
        1
    );
    let scratch = fs::read_dir(fx.tmp.path().join("scratch")).unwrap().count();
    assert_eq!(scratch, 0, "scratch is empty afterwards");
}

#[test]
fn every_tar_flavour_and_a_single_compressed_file_are_listed() {
    let mut fx = Fixture::new();
    let tar = tar_of(&[("a.txt", b"alpha"), ("b.txt", b"bravo")]);
    fx.write("plain.tar", &tar);
    fx.write("z.tgz", &gzip(&tar));
    #[cfg(feature = "zstd")]
    fx.write("z.tar.zst", &zstd::encode_all(&tar[..], 1).unwrap());
    fx.write("notes.txt.gz", &gzip(b"just notes"));
    fx.write("fake.zip", b"not an archive at all");
    let report = fx.scan();
    assert_eq!(report.counts.containers_incomplete, 0);
    for name in ["plain.tar", "z.tgz"] {
        assert_eq!(fx.paths(name), ["a.txt", "b.txt"], "{name}");
    }
    #[cfg(feature = "zstd")]
    assert_eq!(fx.paths("z.tar.zst").len(), 2);
    let single = fx.contents("notes.txt.gz").members;
    assert_eq!((single[0].path.as_str(), single[0].size), ("notes.txt", 10));
    assert!(
        single[0].sha256.is_some(),
        "no stored checksum, so it is hashed"
    );
    assert_eq!(single[0].note, None, "an unstated size is not a wrong one");
    // The extension alone never makes an archive.
    assert!(contents(&fx.db, &fx.root.join("fake.zip")).is_err());
    assert_eq!(
        fx.scan().counts.containers,
        0,
        "and it is not looked at again"
    );
}

#[test]
fn a_7z_lists_stored_checksums_and_opens_what_is_inside() {
    let mut fx = Fixture::new();
    let inner = zip_of(&[("deep.txt", b"deep")]);
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    for (name, data) in [
        ("a.txt", &b"alpha"[..]),
        ("i.zip", &inner),
        ("z.txt", b"zulu"),
    ] {
        let entry = sevenz_rust2::ArchiveEntry::new_file(name);
        w.push_archive_entry(entry, Some(data)).unwrap();
    }
    fx.write("x.7z", &w.finish().unwrap().into_inner());
    fx.scan();
    let got = fx.contents("x.7z");
    assert!(got.complete, "{:?}", got.note);
    assert_eq!(
        fx.paths("x.7z"),
        ["a.txt", "i.zip", "i.zip/deep.txt", "z.txt"]
    );
    assert_eq!(got.members[0].crc32, Some(crc32fast_of(b"alpha")));
}

fn crc32fast_of(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

// Limits: an archive bomb is stopped by its ratio, and the scan goes on.
#[test]
fn a_bomb_is_stopped_and_noted() {
    let mut fx = Fixture::new();
    let zeros = vec![0u8; 80 << 20];
    fx.write("bomb.gz", &gzip(&zeros));
    fx.write("fine.gz", &gzip(b"fine"));
    let report = fx.scan_with("[limits]\nratio = 100\n");
    assert!(report.completed);
    assert_eq!(report.counts.containers_incomplete, 1);
    let bomb = fx.contents("bomb.gz");
    assert!(!bomb.complete);
    assert!(bomb.note.unwrap().contains("expands more"));
    assert!(fx.contents("fine.gz").complete);
    assert_eq!(
        fx.count("SELECT COUNT(*) FROM containers WHERE complete = 0"),
        1
    );
    assert_eq!(
        containers(&fx.db).unwrap()[0].path.rsplit('/').next(),
        Some("bomb.gz")
    );
}

#[test]
fn each_other_limit_stops_what_it_should() {
    let nest = |levels: usize| {
        (0..levels).fold(zip_of(&[("core.txt", b"core")]), |inner, i| {
            zip_of(&[(&format!("n{i}.zip"), &inner)])
        })
    };
    let mut fx = Fixture::new();
    fx.write("deep.zip", &nest(4));
    fx.scan_with("[limits]\ndepth = 3\n");
    let deep = fx.contents("deep.zip");
    assert_eq!(deep.members.len(), 3);
    let last = deep.members.last().unwrap();
    assert_eq!(last.note.as_deref(), Some("not opened: nested too deeply"));

    let mut fx = Fixture::new();
    fx.write(
        "many.zip",
        &zip_of(&[("a", b"1"), ("b", b"2"), ("c", b"3")]),
    );
    fx.scan_with("[limits]\nmembers = 2\n");
    assert_eq!(fx.paths("many.zip"), ["a", "b"]);
    assert!(!fx.contents("many.zip").complete);

    let mut fx = Fixture::new();
    let big = zip_of(&[("noise.bin", &noise(300_000))]);
    fx.write(
        "outer.zip",
        &zip_of(&[("big.zip", &big), ("after.txt", b"x")]),
    );
    fx.scan_with("[limits]\nscratch_bytes = 100000\n");
    let outer = fx.contents("outer.zip");
    assert!(outer.complete, "only the inner one stays closed");
    assert!(outer.members[0].note.as_ref().unwrap().contains("scratch"));
    assert!(
        outer.members[0].sha256.is_some(),
        "it is hashed all the same"
    );

    let mut fx = Fixture::new();
    fx.write(
        "x.tar",
        &tar_of(&[("a.bin", &noise(200_000)), ("b.bin", &noise(200_000))]),
    );
    fx.scan_with("[limits]\ncontainer_bytes = 250000\n");
    let note = fx.contents("x.tar").note.unwrap();
    assert!(note.contains("one container"), "{note}");
}

// A handler error is a note; the scan completes, and what was listed first is kept.
#[test]
fn damaged_archives_are_listed_as_far_as_they_go() {
    let mut fx = Fixture::new();
    let tar = tar_of(&[("a.bin", &noise(50_000)), ("b.bin", &noise(50_000))]);
    let packed = gzip(&tar);
    fx.write("cut.tar.gz", &packed[..packed.len() * 3 / 4]);
    let zip = zip_of(&[("a.txt", b"alpha")]);
    fx.write("cut.zip", &zip[..zip.len() - 10]);
    let mut flipped = zip_of(&[("in.zip", &zip_of(&[("deep.txt", b"deep")]))]);
    flipped[45] ^= 0xFF;
    fx.write("flipped.zip", &flipped);
    let report = fx.scan();
    assert!(report.completed);
    assert_eq!(
        report.counts.errors, 0,
        "damage is a note, not a scan error"
    );
    assert_eq!(report.counts.containers_incomplete, 2);

    let cut = fx.contents("cut.tar.gz");
    assert!(!cut.complete && cut.note.is_some());
    assert_eq!(cut.members[0].path, "a.bin");
    assert!(cut.members[0].sha256.is_some());
    assert_eq!(cut.members[1].sha256, None, "half a file has no hash");
    assert!(cut.members[1].note.is_some());
    assert!(!fx.contents("cut.zip").complete);
    let flipped = fx.contents("flipped.zip");
    assert!(flipped.members[0].note.is_some());

    assert_eq!(fx.scan().counts.containers, 0, "and none is tried again");
}

/// Claims files that start with its letter, and lists one member named after its version.
struct Toy {
    id: &'static str,
    letter: u8,
    version: u32,
    runs: AtomicU32,
}

impl Handler for Toy {
    fn id(&self) -> &str {
        self.id
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn sniff(&self, head: &[u8], _: &str) -> Confidence {
        match head.first() {
            Some(b) if *b == self.letter => Confidence::Yes,
            _ => Confidence::No,
        }
    }
    fn index(&self, _: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        ctx.emit_entry(EntryMeta {
            path: format!("v{}", self.version),
            kind: "file",
            ..EntryMeta::default()
        })?;
        assert!(self.version != 13, "on purpose");
        Ok(())
    }
}

fn toy(id: &'static str, letter: u8, version: u32) -> Arc<Toy> {
    Arc::new(Toy {
        id,
        letter,
        version,
        runs: AtomicU32::new(0),
    })
}

// Bumping a version re-indexes only that handler's files; a new handler looks at the rest.
#[test]
fn a_new_handler_version_reindexes_only_its_own() {
    let mut fx = Fixture::new();
    fx.write("a", b"A file");
    fx.write("b", b"B file");
    fx.write("c", b"C file");
    let mut scan = |handlers: Vec<Arc<Toy>>| {
        let mut opts = fx.options("");
        let all = handlers.iter().map(|h| h.clone() as Arc<dyn Handler>);
        opts.handlers = Registry::new(all.collect());
        run_scan(&mut fx.db, &opts).unwrap();
        let runs = handlers.iter().map(|h| h.runs.load(Ordering::SeqCst));
        runs.collect::<Vec<_>>()
    };
    assert_eq!(scan(vec![toy("a", b'A', 1), toy("b", b'B', 1)]), [1, 1]);
    assert_eq!(scan(vec![toy("a", b'A', 1), toy("b", b'B', 1)]), [0, 0]);
    assert_eq!(scan(vec![toy("a", b'A', 2), toy("b", b'B', 1)]), [1, 0]);
    let with_c = vec![toy("a", b'A', 2), toy("b", b'B', 1), toy("c", b'C', 1)];
    assert_eq!(scan(with_c), [0, 0, 1]);
    assert_eq!(fx.paths("a"), ["v2"], "the old listing is replaced");
}

#[test]
fn a_handler_that_panics_is_a_note() {
    let mut fx = Fixture::new();
    fx.write("a", b"A file");
    let mut opts = fx.options("");
    opts.handlers = Registry::new(vec![toy("a", b'A', 13)]);
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert!(report.completed);
    let a = fx.contents("a");
    assert_eq!(a.note.as_deref(), Some("the handler failed on this file"));
    assert_eq!(a.members.len(), 1);
}

struct StopAfter(AtomicU32, u32);

impl ScanMonitor for StopAfter {
    fn cancelled(&self) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst) >= self.1
    }
}

// A scan stopped inside an archive stores no half listing, and the next scan makes it.
#[test]
fn a_cancel_inside_an_archive_leaves_it_for_the_next_scan() {
    // How often a scan asks differs between systems, so this goes on until one gets to its end.
    for after in (0..).step_by(3) {
        assert!(after < 3000, "a scan of two files that never ends");
        let mut fx = Fixture::new();
        let inner = zip_of(&[("deep.bin", &noise(100_000))]);
        let files: [(&str, &[u8]); 2] = [("a.bin", &noise(200_000)), ("in.zip", &inner)];
        fx.write("x.tar", &tar_of(&files));
        let mut opts = fx.options("");
        opts.threads = 1;
        let stop = StopAfter(AtomicU32::new(0), after);
        let cut = run_scan_monitored(&mut fx.db, &opts, &stop).unwrap();
        assert_eq!(cut.counts.errors, 0, "stopped after {after} checks");
        assert_eq!(
            fx.count("SELECT COUNT(*) FROM containers WHERE complete = 0"),
            0
        );
        assert!(fx.scan().completed);
        assert_eq!(fx.paths("x.tar"), ["a.bin", "in.zip", "in.zip/deep.bin"]);
        if cut.completed {
            println!("a whole scan asked at most {after} times");
            break;
        }
    }
}

// Archives are opened where files are hashed, and not in a level 1 build tree.
#[test]
fn the_built_in_rules_open_archives_but_not_in_build_trees() {
    let mut fx = Fixture::new();
    let data = zip_of(&[("a.txt", b"alpha")]);
    fx.write("Docs/X.ZIP", &data);
    fx.write("proj/target/y.zip", &data);
    let mut opts = fx.options("");
    opts.rules = Rules::builtin();
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!(report.counts.containers, 1);
    assert_eq!(report.counts.hashed_files, 1);
    assert_eq!(fx.paths("Docs/X.ZIP"), ["a.txt"]);
}

/// A RAR 4 block: its checksum covers everything after the checksum itself.
fn rar4_block(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut b = vec![kind];
    b.extend(flags.to_le_bytes());
    b.extend((7 + body.len() as u16).to_le_bytes());
    b.extend(body);
    let crc = crc32fast_of(&b) as u16;
    [&crc.to_le_bytes()[..], &b].concat()
}

fn rar4_file(name: &str, data: &[u8], method: u8, flags: u16) -> Vec<u8> {
    let mut f = Vec::new();
    f.extend((data.len() as u32).to_le_bytes());
    f.extend((data.len() as u32).to_le_bytes());
    f.push(2);
    f.extend(crc32fast_of(data).to_le_bytes());
    f.extend(0u32.to_le_bytes());
    f.extend([29, method]);
    f.extend((name.len() as u16).to_le_bytes());
    f.extend(0x20u32.to_le_bytes());
    f.extend(name.as_bytes());
    [&rar4_block(0x74, 0x8000 | flags, &f), data].concat()
}

fn rar4_of(files: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"Rar!\x1A\x07\x00".to_vec();
    out.extend(rar4_block(0x73, 0, &[0; 6]));
    out.extend(files.concat());
    out.extend(rar4_block(0x7B, 0x4000, &[]));
    out
}

/// A RAR 5 block. Every number here is below 128, so it is a single byte.
fn rar5_block(fields: &[u8], data: &[u8]) -> Vec<u8> {
    let head = [&[fields.len() as u8], fields].concat();
    [&crc32fast_of(&head).to_le_bytes()[..], &head, data].concat()
}

fn rar5_file(name: &str, data: &[u8]) -> Vec<u8> {
    let n = data.len() as u8;
    // File block with data: flags, sizes, then CRC32, no compression, host, name.
    let mut f = vec![2, 2, n, 4, n, 0];
    f.extend(crc32fast_of(data).to_le_bytes());
    f.extend([0, 0, name.len() as u8]);
    f.extend(name.as_bytes());
    rar5_block(&f, data)
}

// RAR in both formats, by its headers alone. Compared with 7-Zip on 40 real files by hand.
#[test]
fn both_rar_formats_are_listed_and_stored_archives_inside_opened() {
    let mut fx = Fixture::new();
    let inner = tar_of(&[("deep.txt", b"deep")]);
    fx.write(
        "old.rar",
        &rar4_of(&[
            rar4_file("dir\\a.txt", b"alpha", 0x33, 0),
            rar4_file("in.tar", &inner, 0x30, 0),
            rar4_file("packed.zip", b"compressed bytes", 0x33, 0),
            rar4_file("secret.txt", b"?", 0x33, 0x04),
            rar4_file("half.bin", b"half", 0x33, 0x02),
        ]),
    );
    let mut new = b"Rar!\x1A\x07\x01\x00".to_vec();
    new.extend(rar5_block(&[1, 0, 0], &[]));
    new.extend(rar5_file("b.txt", b"bravo"));
    new.extend(rar5_block(&[5, 0, 0], &[]));
    fx.write("new.rar", &new);
    fx.write("cut.rar", &new[..new.len() - 9]);
    let mut wrong = new.clone();
    wrong[30] ^= 1;
    fx.write("wrong.rar", &wrong);
    let report = fx.scan();
    assert_eq!(
        (report.counts.errors, report.counts.containers_incomplete),
        (0, 2)
    );

    let old = fx.contents("old.rar");
    assert!(old.complete, "{:?}", old.note);
    let paths: Vec<_> = old.members.iter().map(|m| m.path.as_str()).collect();
    let want = [
        "dir/a.txt",
        "in.tar",
        "in.tar/deep.txt",
        "packed.zip",
        "secret.txt",
        "half.bin",
    ];
    assert_eq!(paths, want);
    assert_eq!(old.members[0].crc32, Some(crc32fast_of(b"alpha")));
    let note = |i: usize| old.members[i].note.clone().unwrap_or_default();
    assert!(note(3).contains("could not be read"), "{}", note(3));
    assert_eq!(note(4), "encrypted");
    assert_eq!(
        old.members[5].crc32, None,
        "half a file's checksum is no use"
    );

    let new = fx.contents("new.rar");
    assert!(new.complete);
    assert_eq!(
        (new.members[0].path.as_str(), new.members[0].size),
        ("b.txt", 5)
    );
    let cut = fx.contents("cut.rar");
    assert!(cut.note.unwrap().contains("cut short"));
    assert_eq!(cut.members.len(), 1);
    assert!(fx.contents("wrong.rar").note.unwrap().contains("checksum"));
}

/// A level 0 header for a file stored as it is.
fn lha_file(name: &str, data: &[u8], crc16: u16) -> Vec<u8> {
    let mut h = b"-lh0-".to_vec();
    h.extend((data.len() as u32).to_le_bytes());
    h.extend((data.len() as u32).to_le_bytes());
    h.extend([0, 0, 0, 0, 0x20, 0, name.len() as u8]);
    h.extend(name.as_bytes());
    h.extend(crc16.to_le_bytes());
    let sum = h.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    [&[h.len() as u8, sum], &h[..], data].concat()
}

#[test]
fn lha_members_are_read_and_hashed() {
    let mut fx = Fixture::new();
    // CRC16 of "123456789" is the algorithm's published check value.
    let good = lha_file("a.txt", b"123456789", 0xBB3D);
    let bad = lha_file("b.txt", b"123456789", 0);
    fx.write("x.lha", &[good, bad, vec![0]].concat());
    fx.scan();
    let x = fx.contents("x.lha");
    assert!(x.complete, "{:?}", x.note);
    assert_eq!(x.members[0].crc32, Some(crc32fast_of(b"123456789")));
    assert!(x.members[0].sha256.is_some());
    assert_eq!(x.members[0].note, None);
    assert_eq!(
        x.members[1].note.as_deref(),
        Some("its checksum does not match")
    );
}

#[test]
fn cab_members_are_read_and_hashed_and_archives_inside_opened() {
    let mut fx = Fixture::new();
    let inner = zip_of(&[("deep.txt", b"deep")]);
    let files: [(&str, &[u8]); 2] = [("sub\\a.txt", b"alpha"), ("in.zip", &inner)];
    let mut b = cab::CabinetBuilder::new();
    let folder = b.add_folder(cab::CompressionType::MsZip);
    for (name, _) in files {
        folder.add_file(name);
    }
    let mut w = b.build(Cursor::new(Vec::new())).unwrap();
    for (_, data) in files {
        w.next_file().unwrap().unwrap().write_all(data).unwrap();
    }
    fx.write("x.cab", &w.finish().unwrap().into_inner());
    fx.scan();
    assert_eq!(
        fx.paths("x.cab"),
        ["sub/a.txt", "in.zip", "in.zip/deep.txt"]
    );
    assert_eq!(
        fx.contents("x.cab").members[0].crc32,
        Some(crc32fast_of(b"alpha"))
    );
}

#[cfg(feature = "zstd")]
#[test]
fn a_member_compressed_with_zstandard_is_opened() {
    // The writer has no Zstandard either: store the frame, then change the method to 93.
    let inner = tar_of(&[("deep.txt", b"deep")]);
    let packed = zstd::encode_all(&inner[..], 1).unwrap();
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file("in.tar", stored).unwrap();
    w.write_all(&packed).unwrap();
    let mut zip = w.finish().unwrap().into_inner();
    let central = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
    for (method, crc, size) in [(8, 14, 22), (central + 10, central + 16, central + 24)] {
        zip[method..method + 2].copy_from_slice(&93u16.to_le_bytes());
        zip[crc..crc + 4].copy_from_slice(&crc32fast_of(&inner).to_le_bytes());
        zip[size..size + 4].copy_from_slice(&(inner.len() as u32).to_le_bytes());
    }
    let mut fx = Fixture::new();
    fx.write("x.zip", &zip);
    fx.scan();
    assert_eq!(fx.paths("x.zip"), ["in.tar", "in.tar/deep.txt"]);
    assert_eq!(fx.contents("x.zip").members[0].note, None);
}

/// Rules naming a program that prints the file it is given: a file of protocol lines
/// then lists itself.
fn printing(name: &str, extra: &str) -> String {
    let (program, args) = if cfg!(windows) {
        (
            "C:/Windows/System32/cmd.exe",
            r#"["/d", "/c", "type", "{file}"]"#,
        )
    } else {
        ("/bin/cat", r#"["{file}"]"#)
    };
    format!(
        "[[external]]\nname = \"{name}\"\nprogram = \"{program}\"\nargs = {args}\n\
         speaks = \"json\"\nextensions = [\"lines\"]\n{extra}"
    )
}

// External handler protocol: one JSON object per line, on a temporary copy.
#[test]
fn an_outside_program_lists_what_the_user_gave_it() {
    let mut fx = Fixture::new();
    fx.write(
        "ok.lines",
        br#"{"type": "entry", "path": "a/b.txt", "size": 5, "crc32": 7}
{"type": "entry", "path": "a", "kind": "dir"}
{"type": "weather", "sky": "blue"}
{"type": "note", "text": "all well"}
"#,
    );
    fx.write(
        "bad.lines",
        b"{\"type\": \"entry\", \"path\": \"x\"}\nnot json\n",
    );
    // Without the program nothing is run, and the files are plain files.
    assert_eq!(fx.scan().counts.containers, 0);

    let before = snapshot(&fx.root);
    let report = fx.scan_with(&printing("p", ""));
    assert!(snapshot(&fx.root) == before);
    assert_eq!(
        (
            report.counts.containers,
            report.counts.containers_incomplete
        ),
        (2, 1)
    );
    let ok = fx.contents("ok.lines");
    assert!(ok.complete);
    assert_eq!(
        (ok.handler.as_str(), ok.note.as_deref()),
        ("external:p", Some("all well"))
    );
    assert_eq!(
        (ok.members[0].path.as_str(), ok.members[0].crc32),
        ("a/b.txt", Some(7))
    );
    assert_eq!(ok.members[1].kind, "dir");
    let bad = fx.contents("bad.lines");
    assert!(!bad.complete && bad.note.unwrap().contains("not the protocol"));
    assert_eq!(bad.members.len(), 1, "what came before is kept");
    let scratch = fs::read_dir(fx.tmp.path().join("scratch")).unwrap().count();
    assert_eq!(scratch, 0, "the copies are gone");

    // A new version of the program lists its files again, and only then.
    assert_eq!(fx.scan_with(&printing("p", "")).counts.containers, 0);
    assert_eq!(
        fx.scan_with(&printing("p", "version = 2\n"))
            .counts
            .containers,
        2
    );
    // With the program gone from the rules, what it listed stays.
    fx.scan();
    assert_eq!(fx.paths("ok.lines").len(), 2);
}

// 7-Zip as the fallback, where it is installed. A WIM is a format nothing here reads.
#[test]
fn seven_zip_lists_a_format_nothing_here_reads() {
    let places = [
        "C:/Program Files/7-Zip/7z.exe",
        "/usr/bin/7z",
        "/usr/bin/7zz",
    ];
    let Some(program) = places.into_iter().find(|p| Path::new(p).is_file()) else {
        println!("skipped, 7-Zip is not installed");
        return;
    };
    let mut fx = Fixture::new();
    fs::create_dir_all(fx.tmp.path().join("in/sub")).unwrap();
    fs::write(fx.tmp.path().join("in/sub/a.txt"), b"alpha").unwrap();
    let made = std::process::Command::new(program)
        .current_dir(fx.tmp.path().join("in"))
        .args(["a", "-twim", "../tree/x.wim", "sub"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let rules = format!(
        "[[external]]\nname = \"7-zip\"\nprogram = \"{program}\"\nspeaks = \"7-zip\"\n\
         extensions = [\"wim\"]\n"
    );
    let report = fx.scan_with(&rules);
    assert_eq!(report.counts.containers_incomplete, 0);
    let x = fx.contents("x.wim").members;
    let file = x
        .iter()
        .find(|m| m.path == "sub/a.txt")
        .expect("it is listed");
    assert_eq!((file.size, file.kind.as_str()), (5, "file"));
    assert!(x.iter().any(|m| m.path == "sub" && m.kind == "dir"));
}

/// Whether a file could be read again from the start, and its bytes.
type Given = (bool, Vec<u8>);

/// Lists nothing, and records how it was given each file.
struct Watcher {
    streams: bool,
    given: Arc<Mutex<Vec<Given>>>,
}

impl Handler for Watcher {
    fn id(&self) -> &str {
        "watcher"
    }
    fn version(&self) -> u32 {
        1
    }
    fn streams(&self) -> bool {
        self.streams
    }
    fn sniff(&self, head: &[u8], _: &str) -> Confidence {
        if head.starts_with(b"watch") {
            Confidence::Yes
        } else {
            Confidence::No
        }
    }
    fn index(&self, src: &mut dyn ReadSeek, _: &str, _: &mut dyn IndexCtx) -> Result<()> {
        let mut all = Vec::new();
        src.read_to_end(&mut all)?;
        let again = src.rewind().is_ok();
        self.given.lock().unwrap().push((again, all));
        Ok(())
    }
}

// Acceptance (milestone 3): a file that is hashed and indexed is read once. A handler that only
// reads forward sees the bytes of the hashing read, which cannot be had again.
#[test]
fn a_file_is_hashed_and_listed_from_one_read() {
    for streams in [true, false] {
        let mut fx = Fixture::new();
        let given = Arc::new(Mutex::new(Vec::new()));
        let handlers = Registry::new(vec![Arc::new(Watcher {
            streams,
            given: Arc::clone(&given),
        })]);
        let data = |c: u8| [&b"watch"[..], &vec![c; 3 << 20]].concat();
        fx.write("a", &data(1));
        fx.write("sub/copy", &data(1));
        let scan = |fx: &mut Fixture| {
            let mut opts =
                ScanOptions::new(&fx.root, Rules::from_toml("default_level = 3").unwrap());
            opts.handlers = handlers.clone();
            run_scan(&mut fx.db, &opts).unwrap()
        };
        let first = scan(&mut fx);
        assert_eq!((first.counts.containers, first.counts.hashed_files), (1, 2));
        let take = || std::mem::take(&mut *given.lock().unwrap());
        assert!(
            take() == [(!streams, data(1))],
            "once, whole, copies not at all"
        );
        // The stored hash is the file's, whoever else got the bytes.
        let hash = nasdedup_core::hash::hash_reader(&data(1)[..])
            .unwrap()
            .sha256;
        let stored = format!(
            "SELECT COUNT(*) FROM entries WHERE hex(content_hash) = '{}'",
            nasdedup_core::hash::hex(&hash).to_uppercase()
        );
        assert_eq!(fx.count(&stored), 2);
        // Touched but the same: nothing new is stored. Changed: read once more, also when the
        // file at this path was listed before, as a nightly backup is.
        fx.write("a", &data(1));
        assert_eq!(scan(&mut fx).counts.containers, 0);
        take();
        fx.write("a", &data(2));
        assert_eq!(scan(&mut fx).counts.containers, 1);
        assert!(take() == [(!streams, data(2))]);
    }
}

// Acceptance: a ZIP whose members exist extracted elsewhere is reported as fully extracted.
#[test]
fn an_archive_whose_files_all_lie_on_disk_is_reported_as_unpacked() {
    let mut fx = Fixture::new();
    let files: [(&str, &[u8]); 3] = [("a.txt", b"alpha"), ("sub/b.txt", b"bravo!"), ("e", b"")];
    let zip = zip_of(&files);
    fx.write("dl/done.zip", &zip);
    fx.write("dl/copy.zip", &zip);
    fx.write(
        "dl/part.zip",
        &zip_of(&[("a.txt", b"alpha"), ("gone.txt", b"not there")]),
    );
    fx.write("dl/damaged.zip", &zip[..zip.len() - 30]);
    fx.write("out/done/a.txt", b"alpha");
    fx.write("out/done/sub/b.txt", b"bravo!");
    // Its files are on disk, but apart; and a decoy with the right name and size.
    fx.write(
        "dl/spread.tar",
        &tar_of(&[("x/a.txt", b"alpha"), ("x/c.txt", b"charlie")]),
    );
    fx.write("else/c.txt", b"charlie");
    fx.write("out/x/c.txt", b"CHARLIE");
    // One compressed file, and an archive that was unpacked together with the one inside it.
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(b"charlie").unwrap();
    fx.write("dl/c.txt.gz", &gz.finish().unwrap());
    fx.write(
        "dl/nested.zip",
        &zip_of(&[("in.tar", &tar_of(&[("a.txt", b"alpha")]))]),
    );
    fx.scan();
    let rows = nasdedup_core::duplicates::extracted(&fx.db).unwrap();
    let mut names: Vec<_> = rows
        .iter()
        .map(|r| r.path.rsplit('/').next().unwrap())
        .collect();
    names.sort();
    let want = [
        "c.txt.gz",
        "copy.zip",
        "done.zip",
        "nested.zip",
        "spread.tar",
    ];
    assert_eq!(names, want);
    let row = |name: &str| rows.iter().find(|r| r.path.ends_with(name)).unwrap();
    let done = row("done.zip");
    let to = done.extracted_to.as_ref().unwrap();
    assert!(to.path.ends_with("out/done"), "{to:?}");
    assert_eq!((done.files, done.unpacked_bytes), (2, 11));
    assert!(done.method.contains("CRC32"));
    assert!(done.high > 0);
    let spread = row("spread.tar");
    assert_eq!(spread.extracted_to, None);
    assert!(spread.method.contains("SHA-256"));
    assert_eq!(
        (row("nested.zip").files, row("nested.zip").unpacked_bytes),
        (1, 5)
    );

    // Once one of them is gone it no longer is.
    fs::remove_file(fx.root.join("out/done/sub/b.txt")).unwrap();
    fx.scan();
    let rows = nasdedup_core::duplicates::extracted(&fx.db).unwrap();
    assert!(!rows.iter().any(|r| r.path.ends_with("done.zip")));
}

// The scan's own limit says nothing about the archive it happened to run out on.
#[test]
fn an_archive_cut_short_by_the_scans_limit_is_opened_by_the_next_scan() {
    let mut fx = Fixture::new();
    for name in ["a", "b", "c"] {
        let inside = noise(100_000 + name.as_bytes()[0] as usize);
        fx.write(&format!("{name}.tar"), &tar_of(&[("x.bin", &inside)]));
    }
    let rules = "[limits]\nscan_bytes = 150000\n";
    let scan = |fx: &mut Fixture| {
        // One at a time, or all three could share what there is and none get to its end.
        let opts = ScanOptions {
            threads: 1,
            ..fx.options(rules)
        };
        run_scan(&mut fx.db, &opts).unwrap()
    };
    let done = "SELECT COUNT(*) FROM containers WHERE complete = 1";
    scan(&mut fx);
    assert!(fx.count(done) < 3);
    for _ in 0..3 {
        scan(&mut fx);
    }
    assert_eq!(fx.count(done), 3, "each scan gets further");
    let again = scan(&mut fx);
    assert_eq!(again.counts.containers, 0, "and then nothing is reopened");
}

fn unpacked_names(fx: &Fixture) -> Vec<String> {
    let rows = nasdedup_core::duplicates::extracted(&fx.db).unwrap();
    let name =
        |r: &nasdedup_core::duplicates::ExtractedRow| r.path.rsplit('/').next().map(String::from);
    rows.iter().filter_map(name).collect()
}

// A part of an archive that was not seen must never let it pass for unpacked: it may be the
// only copy of something.
#[test]
fn members_that_share_a_name_or_state_no_size_are_not_forgotten() {
    let mut fx = Fixture::new();
    fx.write("out/a.txt", b"second");
    // Two members of one name; the ZIP reader knows only the last.
    let mut zip = zip_of(&[("a.txt", b"first!"), ("b.txt", b"second")]);
    while let Some(at) = zip.windows(5).position(|w| w == b"b.txt") {
        zip[at] = b'a';
    }
    fx.write("two.zip", &zip);
    // The same in a cabinet, whose reader finds files by name.
    let mut b = cab::CabinetBuilder::new();
    for _ in 0..2 {
        b.add_folder(cab::CompressionType::None).add_file("a.txt");
    }
    let mut w = b.build(Cursor::new(Vec::new())).unwrap();
    for data in [b"second", b"first!"] {
        w.next_file().unwrap().unwrap().write_all(data).unwrap();
    }
    fx.write("two.cab", &w.finish().unwrap().into_inner());
    // And a program that names a file without its size.
    let crc = crc32fast_of(b"second");
    let lines = format!(
        "{{\"type\": \"entry\", \"path\": \"a.txt\", \"size\": 6, \"crc32\": {crc}}}\n\
         {{\"type\": \"entry\", \"path\": \"b.bin\"}}\n"
    );
    fx.write("x.lines", lines.as_bytes());
    fx.scan_with(&printing("p", ""));

    let zip = fx.contents("two.zip");
    assert!(!zip.complete && zip.note.unwrap().contains("share"));
    let cab = fx.contents("two.cab").members;
    assert_eq!(cab.len(), 2);
    assert!(cab[0].sha256.is_some());
    assert_eq!(cab[1].sha256, None, "not the first one's");
    assert_eq!(fx.contents("x.lines").members.len(), 2);
    assert_eq!(unpacked_names(&fx), Vec::<String>::new());
}

// Whatever is cut short says so, and half a file never gets a hash.
#[test]
fn every_archive_that_was_cut_short_is_incomplete() {
    let mut fx = Fixture::new();
    let data = noise(20_000);
    let tar = tar_of(&[("a.bin", &data)]);
    fx.write("cut.tar", &tar[..10_000]);
    let packed = gzip(&data);
    fx.write("cut.gz", &packed[..packed.len() / 2]);
    let rar = rar4_of(&[rar4_file("a.bin", &data, 0x33, 0)]);
    fx.write("cut.rar", &rar[..10_000]);
    let rar = rar4_of(&[rar4_file("in.tar", &tar, 0x30, 0)]);
    fx.write("cut-inside.rar", &rar[..10_000]);
    fx.write("cut.lha", &lha_file("a.bin", &data, 0)[..10_000]);
    let report = fx.scan();
    assert_eq!(report.counts.errors, 0);
    for name in ["cut.tar", "cut.gz", "cut.rar", "cut-inside.rar", "cut.lha"] {
        let c = fx.contents(name);
        assert!(!c.complete && c.note.is_some(), "{name}: {:?}", c.note);
        assert_eq!(c.members.len(), 1, "{name}");
        assert_eq!(c.members[0].sha256, None, "{name}");
    }
}

// gzip and tape tools pad files with zeros, and may join several streams into one file.
#[test]
fn joined_and_padded_compressed_files_are_read_to_their_end() {
    let mut fx = Fixture::new();
    let bz = |data: &[u8]| {
        let mut w = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        w.write_all(data).unwrap();
        w.finish().unwrap()
    };
    fx.write(
        "g.gz",
        &[gzip(b"one "), gzip(b"two"), vec![0; 700]].concat(),
    );
    fx.write("b.bz2", &[bz(b"one "), bz(b"two"), vec![0; 700]].concat());
    fx.write("junk.gz", &[gzip(b"one two"), b"junk".to_vec()].concat());
    fx.scan();
    for name in ["g.gz", "b.bz2"] {
        let c = fx.contents(name);
        assert!(c.complete, "{name}: {:?} {:?}", c.note, c.members[0].note);
        let whole = Some(crc32fast_of(b"one two"));
        assert_eq!(
            (c.members[0].size, c.members[0].crc32),
            (7, whole),
            "{name}"
        );
    }
    assert!(!fx.contents("junk.gz").complete);
}

// One damaged entry costs that entry, not all that come after it.
#[test]
fn a_zip_with_one_bad_header_still_lists_the_rest() {
    let mut fx = Fixture::new();
    let mut zip = zip_of(&[("a.txt", b"alpha"), ("b.txt", b"bravo")]);
    zip[0..4].copy_from_slice(b"PK\x05\x06");
    fx.write("x.zip", &zip);
    fx.scan();
    let x = fx.contents("x.zip");
    let paths: Vec<_> = x.members.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "b.txt"]);
    assert!(!x.complete && x.members[0].note.is_some());
    assert_eq!(x.members[1].crc32, Some(crc32fast_of(b"bravo")));
}

// GNU tar's newer way to store files with holes: the map in front is not the file.
#[test]
fn a_sparse_file_in_a_tar_has_its_own_name_and_no_false_hash() {
    let mut b = tar::Builder::new(Vec::new());
    let sparse = [
        ("GNU.sparse.major", &b"1"[..]),
        ("GNU.sparse.minor", b"0"),
        ("GNU.sparse.name", b"disk.img"),
        ("GNU.sparse.realsize", b"1048576"),
    ];
    b.append_pax_extensions(sparse).unwrap();
    let mut h = tar::Header::new_ustar();
    h.set_size(5);
    b.append_data(&mut h, "GNUSparseFile.7/disk.img", &b"1\n0\n\n"[..])
        .unwrap();
    let mut h = tar::Header::new_ustar();
    h.set_size(5);
    b.append_data(&mut h, "after.txt", &b"after"[..]).unwrap();
    let mut fx = Fixture::new();
    fx.write("x.tar", &b.into_inner().unwrap());
    fx.scan();
    let x = fx.contents("x.tar").members;
    assert_eq!((x[0].path.as_str(), x[0].size), ("disk.img", 1 << 20));
    assert_eq!((&x[0].sha256, x[0].crc32), (&None, None));
    assert!(x[0].note.as_ref().unwrap().contains("sparse"));
    assert!(x[1].path == "after.txt" && x[1].sha256.is_some());
}

// What is decompressed only to get past it costs time like the rest, and counts like it.
#[test]
fn a_7z_is_decompressed_no_further_than_needed_and_within_the_limits() {
    let seven = |files: &[(&str, &[u8])], solid: bool| {
        let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let entry = |name: &str| sevenz_rust2::ArchiveEntry::new_file(name);
        if solid {
            let readers = files.iter().map(|(_, d)| Cursor::new(*d).into());
            let entries = files.iter().map(|(n, _)| entry(n)).collect();
            w.push_archive_entries(entries, readers.collect()).unwrap();
        } else {
            for (name, data) in files {
                w.push_archive_entry(entry(name), Some(*data)).unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    };
    let big = noise(300_000);
    let inner = zip_of(&[("deep.txt", b"deep")]);
    let mut fx = Fixture::new();
    // Blocks of their own: only the one with the inner archive is touched.
    let files: [(&str, &[u8]); 3] = [("1.dat", &big), ("in.zip", &inner), ("2.dat", &big)];
    fx.write("apart.7z", &seven(&files, false));
    // One block: what lies before the inner archive has to be decompressed.
    fx.write("solid.7z", &seven(&files, true));
    let limit = "[limits]\ncontainer_bytes = 200000\n";
    fx.scan_with(limit);
    let apart = fx.contents("apart.7z");
    assert!(apart.complete, "{:?}", apart.note);
    assert!(fx
        .paths("apart.7z")
        .contains(&"in.zip/deep.txt".to_string()));
    let solid = fx.contents("solid.7z");
    assert!(!solid.complete && solid.note.unwrap().contains("one container"));
    assert!(solid.members.iter().all(|m| !m.path.contains("deep")));
}
