//! "Quick refresh files" (asked for on 2026-12-28): after deleting some of the files that are there
//! more than once, the lists are right again without a scan. Only what is gone for certain
//! goes off them.

use std::fs;
use std::path::PathBuf;

use nasdedup_core::db::Db;
use nasdedup_core::revisit::{look, settle, Seen};
use nasdedup_core::whereabouts::{self, FileRow, Group};
use nasdedup_core::{run_scan, Rules, ScanOptions};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = nasdedup_core::platform::canonical(tmp.path()).unwrap();
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let mut f = Fixture {
            _tmp: tmp,
            root,
            db: Db::open_in_memory().unwrap(),
        };
        f.scan();
        f
    }

    fn scan(&mut self) {
        let opts = ScanOptions::new(&self.root, Rules::uniform(2));
        assert!(run_scan(&mut self.db, &opts).unwrap().completed);
        whereabouts::refresh(&self.db, true, &|| false).unwrap();
    }

    fn twice(&self) -> Vec<FileRow> {
        let rows = whereabouts::files_of(&self.db, None, Group::Twice, 100).unwrap();
        rows.unwrap()
    }

    /// `extra > stays` for each file that is there again.
    fn pairs(&self) -> Vec<String> {
        let folder = |path: &str| path.rsplit('/').next().unwrap().to_string();
        let one = |r: &FileRow| {
            let stays = r
                .stays
                .as_ref()
                .map_or("-".into(), |s| folder(&s.folder.path));
            format!("{}/{} > {stays}", folder(&r.folder), r.name)
        };
        let mut out: Vec<String> = self.twice().iter().map(one).collect();
        out.sort();
        out
    }

    fn places(&self) -> Vec<(String, String)> {
        let mut stmt = self
            .db
            .conn
            .prepare(
                "SELECT e.volume_id, d.path || '/' || e.name FROM entries e
                 JOIN dirs d ON d.dir_id = e.dir_id
                 WHERE e.kind = 'file' AND e.deleted_in_scan IS NULL",
            )
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn refresh(&mut self) -> Seen {
        let found = look(&self.db, &self.places()).unwrap();
        settle(&mut self.db, &found, true).unwrap();
        found.seen
    }

    fn tally(&self) -> u64 {
        let known = whereabouts::overview(&self.db).unwrap();
        known.computers[0].part(Group::Twice).tally.files
    }

    fn live(&self) -> i64 {
        let sql = "SELECT COUNT(*) FROM entries WHERE kind = 'file' AND deleted_in_scan IS NULL";
        self.db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

#[test]
fn a_copy_that_was_deleted_leaves_the_list_and_nothing_else_does() {
    let mut f = Fixture::new(&[
        ("a/x", "one"),
        ("bb/x", "one"),
        ("a/y", "two!"),
        ("bb/y", "two!"),
    ]);
    assert_eq!(f.pairs(), ["bb/x > a", "bb/y > a"]);
    fs::remove_file(f.root.join("bb/x")).unwrap();
    let seen = f.refresh();
    assert_eq!((seen.gone, seen.same, seen.not_reached), (1, 3, 0));
    assert_eq!(f.pairs(), ["bb/y > a"]);
    assert_eq!((f.tally(), f.live()), (1, 3));
    // A scan says the same, and has nothing to end.
    f.scan();
    assert_eq!((f.pairs(), f.live()), (vec!["bb/y > a".to_string()], 3));
}

#[test]
fn when_the_copy_that_stays_was_deleted_another_one_stays() {
    let mut f = Fixture::new(&[("a/x", "one"), ("bb/x", "one"), ("ccc/x", "one")]);
    assert_eq!(f.pairs(), ["bb/x > a", "ccc/x > a"]);
    fs::remove_file(f.root.join("a/x")).unwrap();
    assert_eq!(f.refresh().gone, 1);
    assert_eq!((f.pairs(), f.tally()), (vec!["ccc/x > bb".to_string()], 1));
    fs::remove_file(f.root.join("bb/x")).unwrap();
    assert_eq!(f.refresh().gone, 1);
    // The last one is no extra copy of anything.
    assert_eq!((f.pairs(), f.tally(), f.live()), (Vec::new(), 0, 1));
}

#[test]
fn a_folder_that_is_gone_takes_all_that_was_known_in_it() {
    let mut f = Fixture::new(&[
        ("a/x", "one"),
        ("bb/in/x", "one"),
        ("bb/in/deep/own", "alone"),
        ("bb/y", "yes"),
    ]);
    let asked: Vec<_> = f
        .places()
        .into_iter()
        .filter(|p| p.1.ends_with("in/x"))
        .collect();
    assert_eq!(asked.len(), 1);
    fs::remove_dir_all(f.root.join("bb/in")).unwrap();
    let found = look(&f.db, &asked).unwrap();
    assert_eq!(found.seen.gone, 1);
    settle(&mut f.db, &found, true).unwrap();
    assert_eq!((f.pairs(), f.live()), (Vec::new(), 2));
}

#[test]
fn a_file_that_changed_is_no_copy_until_it_was_read_again() {
    let mut f = Fixture::new(&[("a/x", "one"), ("bb/x", "one")]);
    fs::write(f.root.join("bb/x"), "something else").unwrap();
    let found = look(&f.db, &f.places()).unwrap();
    assert_eq!((found.seen.changed, found.seen.same), (1, 1));
    // While a scan runs, that is left to it.
    settle(&mut f.db, &found, false).unwrap();
    assert_eq!(f.pairs().len(), 1);
    settle(&mut f.db, &found, true).unwrap();
    assert_eq!((f.pairs(), f.live()), (Vec::new(), 2));
    f.scan();
    assert_eq!((f.pairs(), f.live()), (Vec::new(), 2));
    let read =
        "SELECT COUNT(*) FROM entries WHERE deleted_in_scan IS NULL AND content_hash IS NOT NULL";
    let read: i64 = f.db.conn.query_row(read, [], |r| r.get(0)).unwrap();
    assert_eq!(read, 2, "the scan has filled in what it is now");
}

// A drive that is not there says nothing about its files, nor does a computer that is not this one.
#[test]
fn what_cannot_be_reached_stays_as_it_is() {
    let mut f = Fixture::new(&[("a/x", "one"), ("bb/x", "one")]);
    let before = f.places();
    for sql in [
        "UPDATE volumes SET volume_id = 'uuid:elsewhere', detected_id = 'uuid:elsewhere',
                            mount_point = '/no/such/mount'",
        "UPDATE entries SET volume_id = 'uuid:elsewhere'",
        "UPDATE dirs SET volume_id = 'uuid:elsewhere'",
    ] {
        f.db.conn.execute(sql, []).unwrap();
    }
    fs::remove_dir_all(f.root.join("a")).unwrap();
    assert_ne!(f.places(), before);
    let seen = f.refresh();
    assert_eq!((seen.not_reached, seen.gone), (2, 0));
    assert_eq!((f.live(), f.pairs().len()), (2, 1));
}
