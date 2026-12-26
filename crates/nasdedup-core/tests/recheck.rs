//! Damaged files are found by reading again (asked for on 2026-12-24): reported with a good copy,
//! never taken for a copy themselves, and never mixed up with files somebody changed.

use std::fs::{self, File, FileTimes};
use std::path::PathBuf;

use nasdedup_core::db::Db;
use nasdedup_core::recheck::{damaged, recheck, standing, RecheckOptions};
use nasdedup_core::{run_scan, Rules, ScanMonitor, ScanOptions};

struct Never;
impl ScanMonitor for Never {}

/// Its time is up at once.
struct Up;
impl ScanMonitor for Up {
    fn enough(&self) -> bool {
        true
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = nasdedup_core::platform::canonical(tmp.path()).unwrap();
        Fixture {
            _tmp: tmp,
            root,
            db: Db::open_in_memory().unwrap(),
        }
    }

    fn scan(&mut self) {
        let opts = ScanOptions::new(&self.root, Rules::uniform(2));
        assert!(run_scan(&mut self.db, &opts).unwrap().completed);
    }

    /// Other contents under the old date, which is all a disk that forgets leaves behind. The time
    /// of the change cannot be set back by a program, so the index is told of the new one.
    fn damage(&mut self, name: &str, text: &str) {
        self.change_quietly(name, text);
        let ctime = nasdedup_core::platform::stat(&self.root.join(name)).unwrap();
        let sql = "UPDATE entries SET ctime_ns = ?1 WHERE name = ?2 AND deleted_in_scan IS NULL";
        self.db
            .conn
            .execute(sql, rusqlite::params![ctime.ctime_ns, name])
            .unwrap();
    }

    fn change_quietly(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        // In place, so that it stays the same file.
        let mut file = File::options().write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        file.set_times(FileTimes::new().set_modified(before))
            .unwrap();
    }

    fn check(&mut self, days: u32) -> nasdedup_core::recheck::RecheckReport {
        let opts = RecheckOptions {
            days,
            ..RecheckOptions::default()
        };
        recheck(&mut self.db, &opts, &Never).unwrap()
    }

    /// As if the scan and all checks were so many days ago.
    fn days_later(&self, days: i64) {
        let sql = format!(
            "UPDATE scans SET started_at = started_at - {0};
             UPDATE rechecks SET checked_at = checked_at - {0};",
            days * 86_400
        );
        self.db.conn.execute_batch(&sql).unwrap();
    }
}

#[test]
fn a_damaged_file_is_told_with_a_good_copy_and_is_no_copy_any_more() {
    let mut fx = Fixture::new();
    for name in ["photo.jpg", "backup.jpg", "edited.txt", "hidden.txt"] {
        fs::write(fx.root.join(name), "the good one").unwrap();
    }
    fs::write(fx.root.join("other.txt"), "something else").unwrap();
    fx.scan();
    assert_eq!(fx.check(0).damaged, []);

    fx.damage("photo.jpg", "the bad  one");
    // Somebody wrote to these, one of them with a program that sets the date back. Not within the
    // tick of the clock they were made in, or their dates would be the same.
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(fx.root.join("edited.txt"), "another text").unwrap();
    fx.change_quietly("hidden.txt", "the new text");
    let done = fx.check(0);
    assert!(done.completed && done.errors == 0, "{done:?}");
    assert_eq!(done.damaged.len(), 1, "{done:?}");
    assert!(done.damaged[0].1.ends_with("photo.jpg"));
    assert_eq!((done.files, done.passed_over), (3, 2));
    let told = damaged(&fx.db).unwrap();
    assert_eq!(told.len(), 1);
    assert!(told[0].readable && told[0].path.ends_with("photo.jpg"));
    let good: Vec<&str> = told[0].good.iter().map(|c| &c.path[..]).collect();
    assert!(good.iter().any(|p| p.ends_with("backup.jpg")), "{good:?}");
    assert!(!good.iter().any(|p| p.ends_with("photo.jpg")), "{good:?}");
    // It has other contents in the index now, so nothing takes it for the good one's copy.
    let sql = "SELECT COUNT(DISTINCT content_hash) FROM entries
               WHERE deleted_in_scan IS NULL AND name IN ('photo.jpg', 'backup.jpg')";
    let kinds: i64 = fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(kinds, 2);
    let sql = "SELECT end_reason FROM entries WHERE name = 'photo.jpg' AND deleted_in_scan > 0";
    let why: String = fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(why, "silent-change");

    // It is told once, and until the good one is put back.
    assert_eq!(fx.check(0).damaged, []);
    assert_eq!(damaged(&fx.db).unwrap().len(), 1);
    fs::copy(fx.root.join("backup.jpg"), fx.root.join("photo.jpg")).unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(999);
    let file = File::options()
        .write(true)
        .open(fx.root.join("photo.jpg"))
        .unwrap();
    file.set_times(FileTimes::new().set_modified(past)).unwrap();
    drop(file);
    fx.scan();
    assert_eq!(damaged(&fx.db).unwrap(), []);
}

#[test]
fn every_file_comes_by_once_in_the_days_and_the_oldest_first() {
    let mut fx = Fixture::new();
    for n in 0..30 {
        fs::write(fx.root.join(format!("{n:02}.bin")), vec![n; 1000]).unwrap();
    }
    fx.scan();
    // They were just read.
    assert_eq!(fx.check(10).files, 0);
    assert_eq!(standing(&fx.db, 10).unwrap().fresh_files, 30);
    fx.days_later(20);
    assert_eq!(standing(&fx.db, 10).unwrap().fresh_files, 0);
    let mut nights = Vec::new();
    while standing(&fx.db, 10).unwrap().fresh_files < 30 {
        nights.push(fx.check(10).files);
        fx.days_later(1);
        assert!(nights.len() <= 10, "{nights:?}");
    }
    // Spread over the nights, and none twice.
    assert!(
        nights.iter().all(|n| *n <= 4) && nights.len() >= 8,
        "{nights:?}"
    );
    // When its time is up it says that it is not done.
    fx.days_later(20);
    let opts = RecheckOptions {
        days: 10,
        ..RecheckOptions::default()
    };
    let cut = recheck(&mut fx.db, &opts, &Up).unwrap();
    assert!(!cut.completed && cut.files == 0);
}
