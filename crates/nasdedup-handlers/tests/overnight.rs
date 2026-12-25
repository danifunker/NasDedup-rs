//! Reading files in full after a quick scan opens them as a full scan would (docs/PLAN.md
//! milestone 7, "Opened overnight").
#![cfg(all(
    feature = "zip",
    feature = "tar",
    feature = "music",
    feature = "photos"
))]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use nasdedup_core::compare::{compare, compare_and_open, CompareOptions, CompareReport};
use nasdedup_core::scan::Counts;
use nasdedup_core::{run_scan, Db, Rules, ScanMonitor, ScanOptions};

/// Morning comes after so many batches of files.
struct Night(AtomicU64);

impl Night {
    fn of(batches: u64) -> Self {
        Night(AtomicU64::new(batches))
    }
}

impl ScanMonitor for Night {
    fn enough(&self) -> bool {
        self.0.load(Ordering::Relaxed) == 0
    }
    fn progress(&self, _: &str, _: &Counts) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn data(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}.gz", env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    let packed = fs::File::open(path).unwrap();
    let mut packed = flate2::read::GzDecoder::new(packed);
    packed.read_to_end(&mut out).unwrap();
    out
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, *data).unwrap();
    }
    tar.into_inner().unwrap()
}

fn write(root: &Path, name: &str, data: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn snapshot(folder: &Path, out: &mut BTreeMap<PathBuf, (SystemTime, Vec<u8>)>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            snapshot(&path, out);
        } else {
            let changed = fs::metadata(&path).unwrap().modified().unwrap();
            out.insert(path.clone(), (changed, fs::read(&path).unwrap()));
        }
    }
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let mut stmt = db.conn.prepare(sql).unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

/// All that was found inside files.
fn found(db: &Db) -> Vec<String> {
    let mut out = rows(
        db,
        "SELECT hex(content_hash) || handler_id || members || complete || COALESCE(note, '')
         FROM containers ORDER BY 1",
    );
    out.extend(rows(
        db,
        "SELECT hex(container_hash) || path || size || COALESCE(hex(content_hash), '')
         FROM members ORDER BY 1",
    ));
    out
}

#[test]
fn some_nights_of_reading_come_to_what_a_full_scan_finds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tree");
    let scratch = tmp.path().join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let inner = zip_of(&[("deep.txt", b"deep")]);
    let large = vec![5u8; 300_000];
    let nested = tar_of(&[("inner.zip", &inner), ("large.bin", &large)]);
    write(&root, "a/nested.tar", &nested);
    write(&root, "b/copy of nested.tar", &nested);
    write(
        &root,
        "a/plain.zip",
        &zip_of(&[("one.txt", b"one"), ("two.txt", b"two")]),
    );
    write(&root, "a/not really.zip", b"no archive at all");
    write(&root, "music/song.flac", &data("song.flac"));
    // Closed, whoever reads it: the rules keep build trees at level 1.
    write(
        &root,
        "web/node_modules/kept.zip",
        &zip_of(&[("no.txt", b"no")]),
    );
    // Hashed by the first look, since two files have that size.
    let small = zip_of(&[("small.txt", b"small")]);
    write(&root, "small.zip", &small);
    write(&root, "small.bin", &vec![3; small.len()]);
    let mut before = BTreeMap::new();
    snapshot(&root, &mut before);

    let options = |quick: bool| {
        let mut opts = ScanOptions::new(&root, Rules::builtin());
        opts.handlers = nasdedup_handlers::registry(&[]);
        opts.scratch_dir = Some(scratch.clone());
        opts.quick = quick;
        opts
    };
    let mut full = Db::open_in_memory().unwrap();
    run_scan(&mut full, &options(false)).unwrap();
    assert!(found(&full).iter().any(|f| f.contains("deep.txt")));

    let mut db = Db::open_in_memory().unwrap();
    run_scan(&mut db, &options(true)).unwrap();
    let everything = CompareOptions {
        confirm: true,
        everything: true,
        threads: 1,
        ..CompareOptions::default()
    };
    let first = CompareOptions::default();
    let r = compare(&mut db, &first, &Night::of(u64::MAX)).unwrap();
    assert!(r.hashed > 0 && r.opened == 0);
    assert_eq!(found(&db), Vec::<String>::new());

    let night = |db: &mut Db, batches: u64| -> CompareReport {
        // Every night begins with a look at what is there.
        run_scan(db, &options(true)).unwrap();
        compare_and_open(db, &everything, &options(true), &Night::of(batches)).unwrap()
    };
    let r = night(&mut db, 1);
    assert!(!r.completed && r.opened > 0, "{r:?}");
    assert_ne!(found(&db), found(&full), "the night was too short");
    let r = night(&mut db, u64::MAX);
    assert!(r.completed && r.errors == 0, "{r:?}");
    assert_eq!(found(&db), found(&full));
    assert!(!found(&db).iter().any(|f| f.contains("no.txt")));
    let r = night(&mut db, u64::MAX);
    assert_eq!((r.opened, r.hashed), (0, 0), "nothing is read twice");

    // A newer version of what reads ZIPs looks at them again.
    let older = "UPDATE containers SET handler_version = 0, members = 0 WHERE handler_id = 'zip'
                 AND content_hash IN (SELECT content_hash FROM entries)";
    db.conn.execute_batch(older).unwrap();
    let r = night(&mut db, u64::MAX);
    assert!(r.opened >= 2 && r.hashed == 0, "{r:?}");
    assert_eq!(found(&db), found(&full));

    let mut after = BTreeMap::new();
    snapshot(&root, &mut after);
    assert_eq!(before, after, "no file was touched");
}
