//! Finding copies without reading everything, and the "already in the reference set"
//! report (docs/PLAN.md milestone 6, D3). Each test names what it covers.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use nasdedup_core::compare::{compare, CompareOptions, CompareReport};
use nasdedup_core::duplicates::{duplicates, DuplicateQuery, DuplicateReport, ItemKind};
use nasdedup_core::reference::{reference, ReferenceQuery, ReferenceReport, Standing};
use nasdedup_core::volumes::{mark, mark_folder, Mark};
use nasdedup_core::{run_scan, Db, Rules, ScanMonitor, ScanOptions};

const MIB: usize = 1 << 20;

struct Quiet;
impl ScanMonitor for Quiet {}

struct Fixture {
    tmp: tempfile::TempDir,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        Fixture {
            tmp: tempfile::tempdir().unwrap(),
            db: Db::open_in_memory().unwrap(),
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    /// The first part of the path is the volume.
    fn write(&self, path: &str, data: &[u8]) {
        let p = self.at(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn scan(&mut self, volume: &str, level: u8) {
        let mut opts = ScanOptions::new(self.at(volume), Rules::uniform(level));
        opts.volume_id = Some(volume.to_string());
        assert!(run_scan(&mut self.db, &opts).unwrap().completed);
        let set = |sql: &str| self.db.conn.execute(sql, []).unwrap();
        set("UPDATE entries SET allocated_size = size WHERE kind = 'file'");
        set("UPDATE volumes SET filesystem = 'NTFS'");
    }

    fn compare(&mut self, confirm: bool) -> CompareReport {
        let opts = CompareOptions {
            confirm,
            ..CompareOptions::default()
        };
        compare(&mut self.db, &opts, &Quiet).unwrap()
    }

    fn copies(&self) -> DuplicateReport {
        let query = DuplicateQuery {
            limit: 100,
            reference_only: false,
        };
        duplicates(&self.db, &query).unwrap()
    }

    fn reference(&self, missing: bool) -> ReferenceReport {
        let query = ReferenceQuery {
            limit: 100,
            missing,
        };
        reference(&self.db, &query).unwrap()
    }

    /// `path standing` of every item, with the path from its volume's folder on.
    fn items(&self, missing: bool) -> Vec<String> {
        let show = |i: &nasdedup_core::reference::ReferenceItem| {
            let at = i.path.rfind(&format!("{}/", i.volume_id));
            let path = at.map_or(i.volume_id.as_str(), |at| &i.path[at..]);
            format!("{path} {:?}", i.standing)
        };
        let mut items: Vec<_> = self.reference(missing).items.iter().map(show).collect();
        items.sort();
        items
    }
}

/// A file whose bytes at `at` differ from those of the others.
fn big(at: Option<usize>) -> Vec<u8> {
    let mut data: Vec<u8> = (0..2 * MIB).map(|i| (i / 1000) as u8).collect();
    if let Some(at) = at {
        data[at] ^= 0xFF;
    }
    data
}

// A quick scan and three samples find likely copies; only reading them in full makes it certain.
#[test]
fn copies_are_likely_after_sampling_and_certain_after_reading() {
    let mut fx = Fixture::new();
    fx.write("nas/a/movie.mkv", &big(None));
    fx.write("nas/b/film.mkv", &big(None));
    fx.write("nas/start.mkv", &big(Some(10)));
    fx.write("nas/middle.mkv", &big(Some(MIB)));
    fx.write("nas/end.mkv", &big(Some(2 * MIB - 1)));
    // Differs only where no sample looks.
    fx.write("nas/between.mkv", &big(Some(MIB / 2)));
    fx.write("nas/other-size.mkv", &big(None)[1..]);
    fx.write("nas/small1.txt", b"small");
    fx.write("nas/small2.txt", b"small");
    fx.scan("nas", 1);
    let r = fx.copies();
    assert_eq!((r.high, r.likely), (0, 0));
    assert_eq!(
        r.not_compared_files, 8,
        "all but the one with a size of its own"
    );

    let c = fx.compare(false);
    assert!(c.completed);
    assert_eq!((c.candidates, c.sampled, c.hashed), (8, 6, 2));
    assert!(c.read_bytes < 2 * MIB as u64, "less than one of the files");
    assert_eq!((c.unconfirmed, c.unconfirmed_bytes), (3, 6 * MIB as u64));
    let r = fx.copies();
    assert_eq!((r.low, r.high), (5, 5), "the small ones were read whole");
    assert_eq!(r.likely, 4 * MIB as u64, "`between` is wrongly among them");
    let item = &r.items[0];
    assert!(!item.confirmed && item.low == 0 && item.copies == 3);
    assert_eq!(fx.compare(false).candidates, 0, "nothing is sampled twice");

    let c = fx.compare(true);
    assert_eq!((c.hashed, c.unconfirmed), (3, 0));
    let r = fx.copies();
    assert_eq!((r.likely, r.high), (0, 2 * MIB as u64 + 5));
    assert!(r.items[0].confirmed && r.items[0].copies == 2);
}

// A copied folder is one item before anything large in it was read.
#[test]
fn a_likely_copy_of_a_folder_is_one_item() {
    let mut fx = Fixture::new();
    for top in ["nas/one", "nas/two/copy"] {
        fx.write(&format!("{top}/a.iso"), &big(None));
        fx.write(&format!("{top}/sub/b.iso"), &big(Some(5))[7..]);
        fx.write(&format!("{top}/sub/readme.txt"), b"read me");
    }
    fx.write("nas/two/x", b"so that `two` is no copy");
    fx.scan("nas", 1);
    fx.compare(false);
    let r = fx.copies();
    assert_eq!(r.items.len(), 1, "{:?}", r.items);
    assert_eq!((r.items[0].kind, r.items[0].files), (ItemKind::Folder, 3));
    assert_eq!((r.high, r.likely), (0, r.items[0].bytes));
    fx.compare(true);
    let r = fx.copies();
    assert_eq!((r.items.len(), r.likely), (1, 0));
    assert_eq!(r.low, r.items[0].bytes);
}

struct StopAfter(AtomicU32);
impl ScanMonitor for StopAfter {
    fn cancelled(&self) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst) > 1
    }
}

#[test]
fn a_changed_file_is_not_trusted_and_a_stopped_run_carries_on() {
    let mut fx = Fixture::new();
    for name in ["a", "b", "c"] {
        fx.write(&format!("nas/{name}"), &big(None));
    }
    fx.scan("nas", 1);
    fx.write("nas/c", &big(Some(MIB / 2)));
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    let c = fs::File::options()
        .write(true)
        .open(fx.at("nas/c"))
        .unwrap();
    c.set_modified(later).unwrap();
    drop(c);
    let stop = StopAfter(AtomicU32::new(0));
    let opts = CompareOptions {
        threads: 1,
        ..CompareOptions::default()
    };
    assert!(!compare(&mut fx.db, &opts, &stop).unwrap().completed);
    let c = fx.compare(true);
    assert!(c.completed);
    assert_eq!((c.changed, c.errors), (1, 0));
    assert_eq!(fx.copies().items[0].copies, 2);
}

// "For any file on a computer: does a verified copy already exist on the NAS?"
#[test]
fn every_file_is_checked_against_the_reference_set() {
    let mut fx = Fixture::new();
    fx.write("nas/photos/a.jpg", b"photo a");
    fx.write("nas/photos/b.jpg", b"photo bb");
    fx.write("nas/movie.mkv", &big(None));
    fx.write("nas/other.mkv", &big(Some(3)));
    fx.write("pc/backup/2019/a.jpg", b"photo a");
    fx.write("pc/backup/2020/b.jpg", b"photo bb");
    fx.write("pc/mixed/a-again.jpg", b"photo a");
    fx.write("pc/mixed/mine.txt", b"only here, of a size of its own");
    fx.write("pc/mixed/same-size.txt", b"photo c");
    fx.write("pc/video/movie.mkv", &big(None));
    fx.write("pc/new/n1.txt", b"new, and there are two of it");
    fx.write("pc/new/sub/n2.txt", b"new, and there are two of it");
    fx.scan("nas", 1);
    fx.scan("pc", 2);
    let none = fx.reference(false);
    assert!(none.reference.is_empty() && none.volumes.is_empty());

    mark(&mut fx.db, "nas", Mark::Reference, "test").unwrap();
    // Nothing on it was read yet: sizes alone say what cannot be there.
    let r = fx.reference(false);
    assert_eq!(
        r.volumes.len(),
        1,
        "the reference volume itself is not checked"
    );
    let v = &r.volumes[0];
    assert_eq!((v.there.files, v.likely.files), (0, 0));
    assert_eq!((v.not_known.files, v.not_there.files), (5, 3));

    fx.compare(false);
    let want = [
        "pc/backup There",
        "pc/mixed/a-again.jpg There",
        "pc/video Likely",
    ];
    assert_eq!(fx.items(false), want);
    let v = &fx.reference(false).volumes[0];
    assert_eq!((v.there.files, v.likely.files), (3, 1));
    assert_eq!((v.not_known.files, v.not_there.files), (0, 4));
    assert_eq!(v.not_there_but_elsewhere.files, 2);
    assert_eq!((v.low, v.high), (22, 22), "only what is certain");
    let want = [
        "pc/mixed/mine.txt NotThere",
        "pc/mixed/same-size.txt NotThere",
        "pc/new NotThere",
    ];
    assert_eq!(fx.items(true), want);
    let r = fx.reference(false);
    let backup = r.items.iter().find(|i| i.path.ends_with("backup")).unwrap();
    assert_eq!((backup.kind, backup.files), (ItemKind::Folder, 2));
    let example = backup.example.as_ref().unwrap();
    assert!(example.path.ends_with("nas/photos/b.jpg"), "{example:?}");

    fx.compare(true);
    assert!(fx.items(false).contains(&"pc/video There".to_string()));
    let standing = |r: &ReferenceReport| r.items.iter().all(|i| i.standing == Standing::There);
    assert!(standing(&fx.reference(false)));
}

// The flag is on a volume or on a folder within one; a folder's own mark wins.
#[test]
fn a_folder_can_be_the_reference_or_be_taken_out_of_it() {
    let mut fx = Fixture::new();
    for top in ["v/keep", "v/keep/old", "v/work"] {
        fx.write(&format!("{top}/a.txt"), b"alpha");
    }
    fx.scan("v", 2);
    let keep = fx.at("v/keep");
    let status = mark_folder(&mut fx.db, &keep, true, "test").unwrap();
    assert!(!status.reference);
    assert_eq!(status.marked_folders.len(), 1);
    assert_eq!(fx.items(false), ["v/work There"]);
    let old = fx.at("v/keep/old");
    mark_folder(&mut fx.db, &old, false, "test").unwrap();
    assert_eq!(fx.items(false), ["v/keep/old There", "v/work There"]);
    // The copy in the reference set is the one that stays, and it alone can be asked about.
    let r = fx.copies();
    assert!(r.items[0].paths[0].reference);
    let query = DuplicateQuery {
        limit: 10,
        reference_only: true,
    };
    assert_eq!(duplicates(&fx.db, &query).unwrap().items.len(), 0);
    // Marking the folder back leaves no mark behind.
    mark_folder(&mut fx.db, &old, true, "test").unwrap();
    let status = mark_folder(&mut fx.db, &keep, false, "test").unwrap();
    assert!(status.marked_folders.is_empty(), "{status:?}");
    assert!(mark_folder(&mut fx.db, "v".as_ref(), true, "test").is_err());
}

struct EnoughAfter(AtomicU32);
impl ScanMonitor for EnoughAfter {
    fn enough(&self) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst) > 0
    }
}

// Confirming ends in the morning. What is being read then is finished: were it dropped, the
// largest file, which comes first, would be begun every night and never be done.
#[test]
fn a_comparison_that_ends_for_the_day_finishes_the_file_it_is_reading() {
    let mut fx = Fixture::new();
    fx.write("nas/a.iso", &big(None));
    fx.write("nas/b.iso", &big(None));
    fx.scan("nas", 1);
    fx.compare(false);
    let opts = CompareOptions {
        confirm: true,
        threads: 1,
        ..CompareOptions::default()
    };
    let c = compare(&mut fx.db, &opts, &EnoughAfter(AtomicU32::new(0))).unwrap();
    assert_eq!((c.completed, c.hashed, c.errors), (false, 1, 0));
    let c = fx.compare(true);
    assert_eq!((c.completed, c.hashed, c.unconfirmed), (true, 1, 0));
}
