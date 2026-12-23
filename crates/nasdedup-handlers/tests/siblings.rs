//! Siblings (docs/PLAN.md milestone 7): archives, discs and disks that hold mostly what another
//! or a folder does. The archives are made here; real ones are in `scripts/nas-test-set.py`.
#![cfg(all(feature = "zip", feature = "sevenz", feature = "rb-disk"))]

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use disk_core::filesystem::{CreateFileOptions, EditableFilesystem, Filesystem};
use fs_pc::fat::{create_blank_fat, FatFilesystem};
use nasdedup_core::siblings::{refresh, siblings, SiblingRow};
use nasdedup_core::{run_scan, Db, Rules, ScanOptions};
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
        let db = Db::open_in_memory().unwrap();
        Fixture { tmp, root, db }
    }

    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn found(&mut self) -> Vec<SiblingRow> {
        let mut opts = ScanOptions::new(&self.root, Rules::builtin());
        opts.handlers = nasdedup_handlers::registry(&[]);
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        let report = run_scan(&mut self.db, &opts).unwrap();
        assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
        refresh(&self.db, true, &|| false).unwrap();
        siblings(&self.db, 100).unwrap().rows
    }
}

/// Ten files, some in a folder, each with contents of its own.
fn files(top: &str) -> Vec<(String, Vec<u8>)> {
    let name = |n: usize| match n {
        0..=4 => format!("{top}FILE{n}.TXT"),
        _ => format!("{top}src/file{n}.c"),
    };
    let body = |n: usize| format!("the contents of number {n}").into_bytes();
    (0..10).map(|n| (name(n), body(n))).collect()
}

/// Dated 2020-01-02 03:04:06 by a clock that does not say where it is.
fn zip_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let date = zip::DateTime::from_date_and_time(2020, 1, 2, 3, 4, 6).unwrap();
    let options = SimpleFileOptions::default().last_modified_time(date);
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        z.start_file(name, options).unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

fn seven_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut w = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    for (name, data) in files {
        let entry = sevenz_rust2::ArchiveEntry::new_file(name);
        w.push_archive_entry(entry, Some(&data[..])).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn floppy_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut image = create_blank_fat(1_474_560, Some("DISK")).unwrap();
    let mut fs = FatFilesystem::open(Cursor::new(&mut image), 0).unwrap();
    let root = fs.root().unwrap();
    for (name, data) in files {
        let name = name.replace("src/", "").to_uppercase();
        let options = CreateFileOptions::default();
        fs.create_file(&root, &name, &mut &data[..], data.len() as u64, &options)
            .unwrap();
    }
    fs.sync_metadata().unwrap();
    drop(fs);
    image
}

// An unpacked source tree that was worked on and built is a sibling of its archive.
#[test]
fn an_archive_is_like_the_folder_it_was_unpacked_to_and_built_in() {
    let mut fx = Fixture::new();
    fx.write("app-1.0.zip", &zip_of(&files("app-1.0/")));
    // The top folder has another name, and the dates are five hours off.
    let date = UNIX_EPOCH + Duration::from_secs(1_577_934_246 + 5 * 3600);
    for (name, data) in files("work/app/") {
        let path = fx.write(&name, &data);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(date).unwrap();
    }
    fx.write("work/app/FILE0.TXT", b"changed since");
    fs::remove_file(fx.root.join("work/app/FILE1.TXT")).unwrap();
    for n in 0..200 {
        fx.write(
            &format!("work/app/out/{n}.o"),
            format!("object {n}").as_bytes(),
        );
    }
    let rows = fx.found();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert!(row.one.path.ends_with("app-1.0.zip") && !row.one.folder);
    assert!(row.other.path.ends_with("work/app") && row.other.folder);
    assert_eq!((row.same, row.percent), (8, 80));
    assert_eq!((row.changed, row.missing, row.added), (1, 1, 200));
    assert_eq!(row.changed_paths, ["FILE0.TXT"]);
    assert_eq!(row.missing_paths, ["FILE1.TXT"]);
    assert_eq!((row.dated, row.same_date, row.newer), (8, 8, 1));
}

// What is unpacked and as it was is on the report of unpacked archives, not here.
#[test]
fn an_archive_and_what_was_just_unpacked_are_no_siblings() {
    let mut fx = Fixture::new();
    fx.write("app.zip", &zip_of(&files("")));
    for (name, data) in files("app/") {
        fx.write(&name, &data);
    }
    // One that shares a file or two is nothing either.
    let mut other = files("");
    for (n, (_, data)) in other.iter_mut().enumerate().skip(4) {
        *data = format!("something else, {n}").into_bytes();
    }
    fx.write("other.zip", &zip_of(&other));
    let rows = fx.found();
    assert!(rows.is_empty(), "{rows:?}");
}

#[test]
fn archives_and_disks_with_few_differences_are_like_each_other_in_any_form() {
    let mut fx = Fixture::new();
    let old = files("");
    let mut new = files("");
    new[2].1 = b"changed".to_vec();
    new[3] = ("FILEX.TXT".into(), b"new".to_vec());
    fx.write("old.7z", &seven_of(&old));
    fx.write("new.zip", &zip_of(&new));
    let rows = fx.found();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!((row.same, row.percent), (8, 80));
    assert_eq!((row.changed, row.missing, row.added), (1, 1, 1));
    assert_eq!(row.changed_paths, ["FILE2.TXT"]);

    // Two disk images, one of them only inside an archive.
    let mut fx = Fixture::new();
    fx.write("disk.img", &floppy_of(&old));
    let packed = ("later.img".to_string(), floppy_of(&new));
    fx.write("later.zip", &zip_of(&[packed]));
    let rows = fx.found();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let sides = [&rows[0].one, &rows[0].other];
    let packed = sides.iter().find(|s| s.inside.is_some()).unwrap();
    assert!(packed.path.ends_with("later.zip"));
    assert_eq!(packed.inside.as_deref(), Some("later.img"));
    assert_eq!((rows[0].same, rows[0].changed), (8, 1));
}

// Two folders with few differences are one pair, and nothing inside them is another.
#[test]
fn two_folders_with_few_differences_are_like_each_other() {
    let mut fx = Fixture::new();
    for (name, data) in files("project/app/") {
        fx.write(&name, &data);
    }
    for (name, data) in files("backup/2024/old app/") {
        fx.write(&name, &data);
    }
    fx.write("backup/2024/old app/FILE0.TXT", b"changed");
    fs::remove_file(fx.root.join("backup/2024/old app/FILE1.TXT")).unwrap();
    let rows = fx.found();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert!(row.one.path.ends_with("backup/2024/old app") && row.one.folder);
    assert!(row.other.path.ends_with("project/app") && row.other.folder);
    assert_eq!(
        (row.same, row.changed, row.missing, row.added),
        (8, 1, 0, 1)
    );
    assert_eq!(row.percent, 88);
    assert_eq!(
        (&row.changed_paths[..], &row.added_paths[..]),
        (&["FILE0.TXT".into()][..], &["FILE1.TXT".into()][..])
    );
}

#[test]
fn folders_that_are_the_same_are_no_siblings_and_the_result_is_kept() {
    let mut fx = Fixture::new();
    for (name, data) in files("a/one/").iter().chain(&files("b/two/")) {
        fx.write(name, data);
    }
    assert!(fx.found().is_empty());
    // Shown as it was worked out, until a scan that found something says otherwise.
    fx.write("b/two/FILE0.TXT", b"changed");
    let before = siblings(&fx.db, 10).unwrap();
    refresh(&fx.db, false, &|| false).unwrap();
    assert_eq!(siblings(&fx.db, 10).unwrap().made_at, before.made_at);
    assert_eq!(fx.found().len(), 1);
    // One that is stopped leaves the last one.
    refresh(&fx.db, true, &|| true).unwrap();
    assert_eq!(siblings(&fx.db, 10).unwrap().rows.len(), 1);
}
