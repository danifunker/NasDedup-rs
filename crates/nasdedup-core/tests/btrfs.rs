//! Scans on a real Btrfs volume laid out as a Synology's: one volume mounted once, with every share
//! a subvolume. CI makes it (release.yml); `NASDEDUP_BTRFS` is where it is mounted, and it
//! holds the empty subvolumes `Media` and `Games`.
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use nasdedup_core::compare::{compare, CompareOptions};
use nasdedup_core::duplicates::{duplicates, DuplicateQuery};
use nasdedup_core::scan::known_folders_in;
use nasdedup_core::{platform, run_scan, Db, Rules, ScanMonitor, ScanOptions, ScanReport};

struct NoMonitor;

impl ScanMonitor for NoMonitor {}

fn write(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap();
    // Copies keep their date, and the first file of every subvolume has the same number.
    let date = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(date)
        .unwrap();
}

fn scan(db: &mut Db, root: &Path) -> ScanReport {
    let r = run_scan(db, &ScanOptions::new(root.to_path_buf(), Rules::uniform(2))).unwrap();
    assert!(r.completed && r.volume_identified, "{r:?}");
    r
}

#[test]
#[ignore = "needs a Btrfs volume in NASDEDUP_BTRFS"]
fn every_share_of_a_btrfs_volume_is_scanned_as_its_own() {
    let volume = PathBuf::from(std::env::var_os("NASDEDUP_BTRFS").expect("NASDEDUP_BTRFS"));
    let (media, games) = (volume.join("Media"), volume.join("Games"));
    write(&media.join("a.bin"), &[1; 300_000]);
    write(&games.join("a.bin"), &[2; 300_000]);
    write(&media.join("same.bin"), &[3; 400_000]);
    write(&games.join("same.bin"), &[3; 400_000]);
    let id = |p: PathBuf| platform::stat(&p).unwrap().file_id;
    assert_eq!(
        id(media.join("a.bin")),
        id(games.join("a.bin")),
        "or this proves nothing"
    );

    let mut db = Db::open_in_memory().unwrap();
    let first = scan(&mut db, &media);
    let second = scan(&mut db, &games);
    assert_eq!(first.volume_id, second.volume_id, "one volume");
    // Same ID, size and date, other content: it must be read, not taken for a renamed file.
    assert_eq!(
        (first.counts.hashed_files, second.counts.hashed_files),
        (2, 2)
    );
    let r = duplicates(
        &db,
        &DuplicateQuery {
            limit: 10,
            ..DuplicateQuery::default()
        },
    )
    .unwrap();
    assert_eq!(r.items.len(), 1, "{:?}", r.items);
    assert_eq!(r.items[0].copies, 2);
    assert!(r.high >= 400_000, "{}", r.high);

    let top = ScanOptions::new(volume.clone(), Rules::uniform(2));
    // Both are found again from the volume, to be read and to notice one that is gone.
    assert_eq!(known_folders_in(&db, &top).unwrap(), ["Games", "Media"]);
    db.conn
        .execute("UPDATE entries SET content_hash = NULL", [])
        .unwrap();
    let sampled = compare(&mut db, &CompareOptions::default(), &NoMonitor).unwrap();
    assert_eq!(
        (sampled.sampled, sampled.not_connected),
        (4, 0),
        "{sampled:?}"
    );

    // A rename inside a share is still known by its ID.
    let again = scan(&mut db, &media);
    assert_eq!(again.counts.new, 0, "nothing has changed");
    fs::rename(media.join("a.bin"), media.join("b.bin")).unwrap();
    assert_eq!(scan(&mut db, &media).counts.hashed_files, 0);

    // The volume itself holds no files of the shares: they are other devices.
    let whole = scan(&mut db, &volume);
    assert_eq!(whole.counts.files, 0);
}
