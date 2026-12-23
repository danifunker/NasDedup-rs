//! Removable and permanent volumes (docs/PLAN.md milestone 2, "External drives").

use std::fs;

use nasdedup_core::error::{CoreError, Fault};
use nasdedup_core::platform::{canonical, volume_info};
use nasdedup_core::volumes::{list, list_against, mark, Mark, VolumeState};
use nasdedup_core::{run_scan, Db, Rules, ScanOptions};

fn live(db: &Db) -> i64 {
    db.conn
        .query_row(
            "SELECT COUNT(*) FROM entries WHERE deleted_in_scan IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

// Removable is the default; absent, it is "not connected" and nothing on it is ended.
// Marked permanent, the same absence is "missing", and a later scan keeps the mark.
#[test]
fn an_absent_volume_is_not_connected_until_it_is_marked_permanent() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"alpha").unwrap();
    let mut db = Db::open_in_memory().unwrap();
    let opts = ScanOptions::new(tmp.path(), Rules::uniform(2));
    let id = run_scan(&mut db, &opts).unwrap().volume_id;

    let here = &list(&db).unwrap()[0];
    assert_eq!(here.volume_id, id);
    assert!(!here.permanent);
    assert_eq!(here.state, VolumeState::Connected);
    if volume_info(&canonical(tmp.path()).unwrap())
        .unwrap()
        .volume_id
        .is_none()
    {
        return; // Found by its folder instead, which cannot be made absent here.
    }

    let before = live(&db);
    assert_eq!(
        list_against(&db, &[]).unwrap()[0].state,
        VolumeState::NotConnected
    );
    assert_eq!(live(&db), before);

    let marked = mark(&mut db, &id, Mark::Permanent, "test").unwrap();
    assert!(marked.permanent);
    assert_eq!(
        list_against(&db, &[]).unwrap()[0].state,
        VolumeState::Missing
    );
    run_scan(&mut db, &opts).unwrap();
    assert!(list(&db).unwrap()[0].permanent, "a scan keeps the mark");
    assert!(
        !mark(&mut db, &id, Mark::Removable, "test")
            .unwrap()
            .permanent
    );
}

#[test]
fn a_volume_can_be_marked_by_folder_before_it_is_scanned() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Db::open_in_memory().unwrap();
    let detected = volume_info(&canonical(tmp.path()).unwrap())
        .unwrap()
        .volume_id;
    let marked = mark(
        &mut db,
        tmp.path().to_str().unwrap(),
        Mark::Permanent,
        "test",
    );
    match detected {
        Some(id) => {
            let marked = marked.unwrap();
            assert_eq!(marked.volume_id, id);
            assert!(marked.permanent);
            assert_eq!(marked.last_scan_id, None);
        }
        None => assert!(marked.is_err()),
    }
}

#[test]
fn marking_something_unknown_is_not_found() {
    let mut db = Db::open_in_memory().unwrap();
    let err = mark(&mut db, "no-such-volume", Mark::Permanent, "test").unwrap_err();
    assert_eq!(
        err.downcast_ref::<CoreError>().unwrap().fault,
        Fault::NotFound
    );
}
