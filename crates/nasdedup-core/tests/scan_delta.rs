//! Level 0-2 scans and delta scans against real temp trees. Each test names the
//! acceptance check from docs/BRIEF.md (via docs/PLAN.md milestone 1) it covers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use nasdedup_core::platform::{canonical, slashed, SyncRoot};
use nasdedup_core::query;
use nasdedup_core::scan::end_deleted_root;
use nasdedup_core::{
    run_scan, run_scan_monitored, Db, Rules, ScanMonitor, ScanOptions, ScanReport, Verify,
};
use rusqlite::params;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // As the controller does; the temp folder may be named by a link or in short form.
        let root = canonical(tmp.path()).unwrap().join("tree");
        fs::create_dir(&root).unwrap();
        Fixture {
            _tmp: tmp,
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

    fn scan(&mut self) -> ScanReport {
        self.scan_with(ScanOptions::new(&self.root, Rules::uniform(2)))
    }

    fn scan_with(&mut self, opts: ScanOptions) -> ScanReport {
        run_scan(&mut self.db, &opts).unwrap()
    }

    /// (hash hex, deleted_in_scan, end_reason) of every row ever stored for a path under the tree.
    fn rows(&self, rel: &str) -> Vec<(Option<String>, Option<i64>, Option<String>)> {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let suffix = if dir.is_empty() {
            "tree".to_string()
        } else {
            format!("tree/{dir}")
        };
        let mut stmt = self
            .db
            .conn
            .prepare(
                "SELECT hex(e.content_hash), e.deleted_in_scan, e.end_reason
                 FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
                 WHERE (d.path = ?1 OR d.path LIKE '%/' || ?1) AND e.name = ?2
                 ORDER BY e.entry_id",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![suffix, name], |r| {
                let hash: Option<String> = r.get(0)?;
                Ok((hash.filter(|h| !h.is_empty()), r.get(1)?, r.get(2)?))
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn live_hash(&self, rel: &str) -> Option<String> {
        let live: Vec<_> = self
            .rows(rel)
            .into_iter()
            .filter(|r| r.1.is_none())
            .collect();
        assert_eq!(live.len(), 1, "expected exactly one live row for {rel}");
        live[0].0.clone()
    }

    fn entry_count(&self) -> i64 {
        self.db
            .conn
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap()
    }
}

fn bump_mtime(path: &Path, secs: u64) {
    let f = fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(secs))
        .unwrap();
}

/// Every path under `root` with its length, mtime and bytes; the read-only proof compares two of these.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime, Vec<u8>)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            // Ask the path itself: NTFS updates the times in a directory listing lazily.
            let md = fs::symlink_metadata(e.path()).unwrap();
            if md.is_dir() {
                stack.push(e.path());
                out.insert(e.path(), (0, md.modified().unwrap(), Vec::new()));
            } else {
                out.insert(
                    e.path(),
                    (
                        md.len(),
                        md.modified().unwrap(),
                        fs::read(e.path()).unwrap(),
                    ),
                );
            }
        }
    }
    out
}

// Acceptance: a level 2 rescan after edits, renames and deletes hashes only the changed
// files, keeps hashes across renames, and marks deletions without deleting rows.
#[test]
fn a_rescan_hashes_only_what_changed() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"alpha");
    fx.write("b.txt", b"bravo");
    fx.write("c.txt", b"charlie");
    fx.write("sub/d.txt", b"delta");
    fx.write("sub/e.txt", b"echo");

    let first = fx.scan();
    assert!(first.completed);
    assert_eq!(first.counts.new, 5);
    assert_eq!(first.counts.hashed_files, 5);
    assert_eq!(first.counts.errors, 0);
    let b_hash = fx.live_hash("b.txt").expect("b.txt hashed");
    let e_hash = fx.live_hash("sub/e.txt").expect("e.txt hashed");
    let rows_before = fx.entry_count();

    fx.write("a.txt", b"alpha, edited");
    fs::rename(fx.root.join("b.txt"), fx.root.join("b2.txt")).unwrap();
    fs::remove_file(fx.root.join("c.txt")).unwrap();
    fx.write("sub/f.txt", b"foxtrot");
    fs::create_dir(fx.root.join("moved")).unwrap();
    fs::rename(fx.root.join("sub/e.txt"), fx.root.join("moved/e.txt")).unwrap();

    let second = fx.scan();
    assert_eq!(
        second.counts.hashed_files, 2,
        "only a.txt and f.txt are read"
    );
    assert_eq!(second.counts.changed, 1);
    assert_eq!(second.counts.new, 1);
    assert_eq!(second.counts.renamed, 2);
    assert_eq!(second.counts.deleted, 1);
    assert_eq!(second.counts.unchanged, 1);

    assert_eq!(fx.live_hash("b2.txt"), Some(b_hash));
    assert_eq!(fx.live_hash("moved/e.txt"), Some(e_hash));
    let c = fx.rows("c.txt");
    assert_eq!(c.len(), 1, "the deleted file's row is kept");
    assert_eq!(c[0].1, Some(second.scan_id));
    assert_eq!(c[0].2.as_deref(), Some("deleted"));
    assert_eq!(fx.rows("b.txt")[0].2.as_deref(), Some("moved"));
    assert_eq!(fx.rows("sub/e.txt")[0].2.as_deref(), Some("moved"));
    assert_eq!(
        fx.rows("a.txt").len(),
        2,
        "a changed file keeps its old version"
    );
    assert!(fx.entry_count() > rows_before, "rows are only ever added");

    let third = fx.scan();
    assert_eq!(third.counts.hashed_files, 0);
    assert_eq!(third.counts.unchanged, 5);
    assert_eq!(
        third.counts.deleted + third.counts.new + third.counts.changed,
        0
    );
}

#[test]
fn a_same_size_edit_is_caught_and_a_touch_does_not_make_a_new_version() {
    let mut fx = Fixture::new();
    let a = fx.write("a.bin", b"1111");
    let b = fx.write("b.bin", b"2222");
    fx.scan();

    fs::write(&a, b"9999").unwrap();
    bump_mtime(&a, 10);
    bump_mtime(&b, 10);
    let second = fx.scan();
    assert_eq!(second.counts.changed, 1);
    assert_eq!(second.counts.touched, 1);
    assert_eq!(second.counts.hashed_files, 2);
    assert_eq!(fx.rows("a.bin").len(), 2);
    assert_eq!(
        fx.rows("b.bin").len(),
        1,
        "same content: the row is updated in place"
    );
    assert_eq!(fx.scan().counts.hashed_files, 0);
}

// Acceptance: a scan with an unreadable folder marks it incomplete and reports no deletions under it.
#[test]
fn an_unreadable_folder_is_incomplete_and_nothing_under_it_is_deleted() {
    let mut fx = Fixture::new();
    fx.write("ok/a.txt", b"a");
    fx.write("locked/b.txt", b"b");
    fx.write("locked/deep/c.txt", b"c");
    fx.scan();

    // Even a file that really is gone must not be called deleted while its folder cannot be listed.
    fs::remove_file(fx.root.join("locked/b.txt")).unwrap();
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.fail_dirs = vec![fx.root.join("locked")];
    let report = fx.scan_with(opts);

    assert!(report.completed);
    assert_eq!(report.counts.incomplete_dirs, 1);
    assert_eq!(report.counts.deleted, 0);
    assert_eq!(report.counts.errors, 1);
    assert_eq!(report.errors[0].kind, "read-dir");
    assert!(report.errors[0].path.ends_with("/locked"));
    assert!(fx.live_hash("locked/b.txt").is_some());
    assert!(fx.live_hash("locked/deep/c.txt").is_some());
    let incomplete: i64 = fx
        .db
        .conn
        .query_row(
            "SELECT incomplete FROM entries WHERE name = 'locked' AND deleted_in_scan IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(incomplete, 1);

    // Readable again: the deletion is now seen and the folder is complete.
    let after = fx.scan();
    assert_eq!(after.counts.incomplete_dirs, 0);
    assert_eq!(after.counts.deleted, 1);
}

#[cfg(unix)]
#[test]
fn a_folder_without_permission_is_incomplete() {
    use std::os::unix::fs::PermissionsExt;
    let mut fx = Fixture::new();
    fx.write("locked/b.txt", b"b");
    fx.scan();
    let locked = fx.root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads through mode 000, so there is nothing to observe there.
    let denied = fs::read_dir(&locked).is_err();
    let report = fx.scan();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if denied {
        assert_eq!(report.counts.incomplete_dirs, 1);
        assert_eq!(report.counts.deleted, 0);
        assert!(fx.live_hash("locked/b.txt").is_some());
    }
}

#[test]
fn levels_zero_and_one_record_what_the_brief_says() {
    let mut fx = Fixture::new();
    fx.write("docs/a.txt", b"hashed");
    fx.write("proj/build/x.o", &[0u8; 100]);
    fx.write("proj/build/deep/y.o", &[0u8; 50]);
    fx.write("proj/meta/pic.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
    let rules = Rules::from_toml(
        "default_level = 2\n[[rule]]\nglob = \"**/build\"\nlevel = 0\n[[rule]]\nglob = \"**/meta\"\nlevel = 1\n",
    )
    .unwrap();
    let report = fx.scan_with(ScanOptions::new(&fx.root, rules.clone()));

    assert_eq!(report.counts.rollup_dirs, 1);
    assert_eq!(report.counts.rollup_files, 2);
    assert_eq!(report.counts.rollup_bytes, 150);
    assert_eq!(
        report.counts.hashed_files, 1,
        "only the level 2 file is hashed"
    );
    assert!(
        fx.rows("proj/build/x.o").is_empty(),
        "a rollup records no files"
    );
    let (bytes, files, level): (i64, i64, i64) = fx
        .db
        .conn
        .query_row(
            "SELECT rollup_bytes, rollup_files, scan_level FROM entries WHERE name = 'build'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((bytes, files, level), (150, 2, 0));

    assert_eq!(
        fx.live_hash("proj/meta/pic.png"),
        None,
        "level 1 does not hash"
    );
    let kind: Option<String> = fx
        .db
        .conn
        .query_row(
            "SELECT detected_type FROM entries WHERE name = 'pic.png'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kind.as_deref(), Some("image/png"));

    // Raising the folder to level 2 fills in the hash without calling the file new.
    let raised = fx.scan();
    assert_eq!(
        raised.counts.new, 2,
        "the two files that were hidden in the rollup"
    );
    assert!(fx.live_hash("proj/meta/pic.png").is_some());
    assert_eq!(fx.rows("proj/meta/pic.png").len(), 1);

    // Dropping back to a rollup ends the rows that were recorded inside it.
    fx.scan_with(ScanOptions::new(&fx.root, rules));
    let x = fx.rows("proj/build/x.o");
    assert_eq!(x[0].2.as_deref(), Some("rolled-up"));
}

// Acceptance: nothing on a scanned volume is modified, checked by comparing the tree before and after.
#[test]
fn scanning_and_verifying_leave_the_tree_untouched() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"alpha");
    fx.write("sub/b.bin", &[7u8; 4096]);
    fx.write("sub/deep/c.txt", b"");
    let before = snapshot(&fx.root);
    fx.scan();
    fx.scan();
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.verify = Verify::All;
    let verified = fx.scan_with(opts);
    assert_eq!(verified.counts.verified, 3);
    assert_eq!(verified.counts.verify_mismatches, 0);
    // `==` and not assert_eq!, which would print every file's bytes on failure.
    assert!(snapshot(&fx.root) == before, "the scanned tree changed");
}

#[test]
fn verify_catches_content_that_changed_behind_its_metadata() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"alpha");
    fx.write("b.txt", b"bravo");
    fx.scan();
    // Stand in for bit rot: the stored hash no longer matches what is on disk.
    fx.db
        .conn
        .execute(
            "UPDATE entries SET content_hash = zeroblob(32) WHERE name = 'a.txt'",
            [],
        )
        .unwrap();
    assert_eq!(
        fx.scan().counts.verify_mismatches,
        0,
        "a plain delta scan does not re-read"
    );

    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.verify = Verify::All;
    let report = fx.scan_with(opts);
    assert_eq!(report.counts.verified, 2);
    assert_eq!(report.counts.verify_mismatches, 1);
    assert_eq!(report.errors[0].kind, "silent-change");
    let a = fx.rows("a.txt");
    assert_eq!(a[0].2.as_deref(), Some("silent-change"));
    assert!(a[1].1.is_none());
}

#[test]
fn hard_links_are_read_once_and_counted_once() {
    let mut fx = Fixture::new();
    let a = fx.write("a.bin", &[1u8; 1000]);
    fs::hard_link(&a, fx.root.join("a-link.bin")).unwrap();
    fs::create_dir(fx.root.join("other")).unwrap();
    fs::hard_link(&a, fx.root.join("other/a-again.bin")).unwrap();

    let report = fx.scan();
    assert_eq!(report.counts.files, 3);
    assert_eq!(report.counts.hashed_files, 1);
    assert_eq!(report.counts.hardlinks, 2);
    assert_eq!(report.counts.bytes_logical, 3000);
    assert_eq!(report.counts.bytes_unique, 1000);
    assert_eq!(fx.live_hash("a.bin"), fx.live_hash("other/a-again.bin"));
    assert!(fx.live_hash("a-link.bin").is_some());
}

// What a folder says of its files may be old for one with several names (NTFS), so a rescan that goes
// by it must still see every change, also of a file that had one name when it was scanned.
#[test]
fn a_change_made_under_another_name_is_seen() {
    let mut fx = Fixture::new();
    let a = fx.write("in/a.bin", b"1111");
    let b = fx.write("in/b.bin", b"2222");
    let elsewhere = tempfile::tempdir_in(fx.root.parent().unwrap()).unwrap();
    let (a2, b2) = (elsewhere.path().join("a2"), elsewhere.path().join("b2"));
    fs::hard_link(&a, &a2).unwrap();
    fx.scan();
    fs::hard_link(&b, &b2).unwrap();
    for (name, data) in [(&a2, b"111122"), (&b2, b"222233")] {
        fs::write(name, data).unwrap();
        bump_mtime(name, 10);
    }
    let report = fx.scan();
    assert_eq!(report.counts.changed, 2, "{:?}", report.counts);
    assert_eq!(
        (fx.rows("in/a.bin").len(), fx.rows("in/b.bin").len()),
        (2, 2)
    );
    let report = fx.scan();
    assert_eq!((report.counts.unchanged, report.counts.changed), (2, 0));
}

// Folders are gone through several at a time: none is left out or taken twice, however they lie.
#[test]
fn every_folder_of_a_deep_and_wide_tree_is_scanned_once() {
    let mut fx = Fixture::new();
    for i in 0..60 {
        fx.write(&format!("wide {i}/x/y.txt"), format!("{i}").as_bytes());
    }
    let deep: String = (0..30).map(|i| format!("d{i}/")).collect();
    fx.write(&format!("{deep}z.txt"), b"z");
    let first = fx.scan();
    assert_eq!((first.counts.new, first.counts.dirs), (61, 151));
    let rows = fx.entry_count();
    fx.write("wide 7/x/new.txt", b"new");
    fs::remove_dir_all(fx.root.join("wide 8")).unwrap();
    let c = fx.scan().counts;
    assert_eq!((c.new, c.unchanged, c.dirs), (1, 60, 149));
    assert_eq!(c.hashed_files, 1);
    assert_eq!(fx.entry_count(), rows + 1);
}

// `scan --path <dir>` rescans one subtree and must not judge anything outside it.
#[test]
fn a_subtree_scan_leaves_the_rest_of_the_volume_alone() {
    let mut fx = Fixture::new();
    fx.write("in/a.txt", b"a");
    fx.write("in/b.txt", b"b");
    fx.write("out/c.txt", b"c");
    fx.scan();
    fs::remove_file(fx.root.join("in/a.txt")).unwrap();
    fs::remove_file(fx.root.join("out/c.txt")).unwrap();

    let report = fx.scan_with(ScanOptions::new(fx.root.join("in"), Rules::uniform(2)));
    assert_eq!(report.counts.deleted, 1);
    assert_eq!(fx.rows("in/a.txt")[0].2.as_deref(), Some("deleted"));
    assert!(
        fx.live_hash("out/c.txt").is_some(),
        "outside the subtree: still live"
    );
}

#[test]
fn a_removed_folder_ends_everything_that_was_in_it() {
    let mut fx = Fixture::new();
    fx.write("keep/a.txt", b"a");
    fx.write("gone/b.txt", b"b");
    fx.write("gone/deep/c.txt", b"c");
    fx.scan();
    fs::remove_dir_all(fx.root.join("gone")).unwrap();
    let report = fx.scan();
    // gone, gone/b.txt, gone/deep, gone/deep/c.txt
    assert_eq!(report.counts.deleted, 4);
    assert_eq!(fx.rows("gone/deep/c.txt")[0].1, Some(report.scan_id));
    assert!(fx.live_hash("keep/a.txt").is_some());
}

#[test]
fn excluded_paths_are_never_recorded_and_symlinks_are_never_followed() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"a");
    fx.write("@eaDir/thumb.jpg", b"thumb");
    fx.write("real/b.txt", b"b");
    #[cfg(unix)]
    std::os::unix::fs::symlink(fx.root.join("real"), fx.root.join("link")).unwrap();

    let rules = Rules::from_toml("exclude = [\"**/@eaDir\"]\n").unwrap();
    let report = fx.scan_with(ScanOptions::new(&fx.root, rules));
    assert_eq!(report.counts.files, 2, "a.txt and real/b.txt, once each");
    assert!(fx.rows("@eaDir/thumb.jpg").is_empty());
    #[cfg(unix)]
    assert_eq!(report.counts.symlinks, 1);
}

#[test]
fn every_scan_records_the_rules_version_it_used() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"a");
    let report = fx.scan();
    let (version, status, completed): (String, String, i64) = fx
        .db
        .conn
        .query_row(
            "SELECT r.version, s.status, s.completed FROM scans s JOIN rules r ON r.rules_id = s.rules_id
             WHERE s.scan_id = ?1",
            params![report.scan_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(version, Rules::uniform(2).version());
    assert_eq!((status.as_str(), completed), ("completed", 1));
}

/// Asks the scan to stop once it has been asked `after` times whether it should.
struct StopAfter {
    after: u32,
    asked: AtomicU32,
}

impl ScanMonitor for StopAfter {
    fn cancelled(&self) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst) >= self.after
    }
}

// Milestone 2: a cancelled scan ends as `interrupted`, loses at most the folder in
// flight, calls nothing deleted, and the next scan finishes the job.
#[test]
fn a_cancelled_scan_is_interrupted_wherever_it_stops_and_the_next_one_resumes() {
    for after in 0..12 {
        let mut fx = Fixture::new();
        for dir in ["a", "b", "c"] {
            fx.write(&format!("{dir}/one.txt"), dir.as_bytes());
            fx.write(&format!("{dir}/two.txt"), &[dir.as_bytes(), b"2"].concat());
        }
        let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
        opts.threads = 1;
        let cut = run_scan_monitored(
            &mut fx.db,
            &opts,
            &StopAfter {
                after,
                asked: AtomicU32::new(0),
            },
        )
        .unwrap();
        assert_eq!(cut.status, "interrupted", "stopped after {after} checks");
        assert!(!cut.completed);
        assert_eq!(cut.counts.errors, 0, "a cancel is not a read error");
        let stored: i64 = fx
            .db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE content_hash IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let next = fx.scan();
        assert!(next.completed);
        assert_eq!(
            next.counts.hashed_files,
            6 - stored as u64,
            "only the rest is read"
        );
        assert_eq!(next.counts.deleted + next.counts.changed, 0);
    }
}

// Milestone 2: a drive pulled mid-scan leaves an empty folder behind. That is not a deletion.
#[test]
fn a_volume_that_goes_away_mid_scan_ends_nothing() {
    let mut fx = Fixture::new();
    fx.write("keep/a.txt", b"a");
    fx.write("keep/deep/b.txt", b"b");
    fx.scan();
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.vanished_dirs = vec![fx.root.join("keep")];
    let report = fx.scan_with(opts);
    assert_eq!(report.counts.deleted, 0);
    assert_eq!(report.counts.incomplete_dirs, 1);
    assert_eq!(report.errors[0].kind, "volume");
    assert!(fx.live_hash("keep/a.txt").is_some());
    assert!(fx.live_hash("keep/deep/b.txt").is_some());
}

// Milestone 2: an ID the user chose never moves to a different disk, which would end every
// row of the first one.
#[test]
fn a_chosen_volume_id_is_refused_on_another_disk() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"a");
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.volume_id = Some("backup-drive".into());
    let first = fx.scan_with(opts.clone());
    assert_eq!(first.volume_id, "backup-drive");
    fx.scan_with(opts.clone());
    // Stand in for another disk: the stored volume was detected as something else.
    let changed = fx
        .db
        .conn
        .execute(
            "UPDATE volumes SET detected_id = 'ntfs:0000000000000001' WHERE detected_id IS NOT NULL",
            [],
        )
        .unwrap();
    if changed == 0 {
        return; // This machine's temp folder has no volume ID to compare.
    }
    let err = run_scan(&mut fx.db, &opts).unwrap_err();
    assert!(err.to_string().contains("backup-drive"), "{err:#}");
    assert!(fx.live_hash("a.txt").is_some());
}

fn provider(fx: &Fixture, suffix: &str) -> Option<String> {
    fx.db
        .conn
        .query_row(
            "SELECT sync_provider FROM dirs WHERE path LIKE '%/' || ?1",
            params![suffix],
            |r| r.get(0),
        )
        .unwrap()
}

// Milestone 2: a folder inside a sync root is labelled with its provider, though its files
// are ordinary ones, and loses the label when the folder is no longer synced.
#[test]
fn folders_in_a_sync_root_carry_the_provider() {
    let mut fx = Fixture::new();
    fx.write("OneDrive/a.txt", b"a");
    fx.write("OneDrive/Work/b.txt", b"b");
    fx.write("OneDrive/build/x.o", b"x");
    fx.write("OneDrive-old/c.txt", b"c");
    let rules = Rules::from_toml("[[rule]]\nglob = \"**/build\"\nlevel = 0\n").unwrap();
    let root = SyncRoot {
        path: slashed(&canonical(&fx.root).unwrap().join("OneDrive")),
        provider: "OneDrive".into(),
    };
    let mut opts = ScanOptions::new(&fx.root, rules);
    opts.sync_roots = Some(vec![root.clone()]);
    let report = fx.scan_with(opts.clone());
    assert_eq!(report.sync_roots, vec![root]);
    assert_eq!(report.counts.hashed_files, 3, "synced files are still read");
    for dir in ["tree/OneDrive", "tree/OneDrive/Work", "tree/OneDrive/build"] {
        assert_eq!(provider(&fx, dir).as_deref(), Some("OneDrive"), "{dir}");
    }
    assert_eq!(provider(&fx, "tree/OneDrive-old"), None);

    // The scan root may itself be inside a synced folder.
    opts.root = fx.root.join("OneDrive/Work");
    assert_eq!(fx.scan_with(opts.clone()).sync_roots.len(), 1);

    opts.root = fx.root.clone();
    opts.sync_roots = Some(Vec::new());
    assert!(fx.scan_with(opts).sync_roots.is_empty());
    assert_eq!(provider(&fx, "tree/OneDrive/Work"), None);
}

// A folder with a sync program's mark is labelled, or left out with all that is recorded of it;
// on a hub, which has the originals, the mark means nothing.
#[test]
fn a_folder_marked_by_a_sync_program_is_labelled_or_left_out() {
    use nasdedup_core::scan::SyncMarks;
    let mut fx = Fixture::new();
    fx.write("a.txt", b"a");
    fx.write("work/shared/b.txt", b"b");
    fx.write("work/shared/deep/c.txt", b"c");
    fx.write("work/shared/.stfolder/x", b"");
    let mut opts = ScanOptions::new(&fx.root, Rules::builtin());
    opts.sync_roots = Some(Vec::new());
    assert!(fx.scan_with(opts.clone()).sync_roots.is_empty());
    assert_eq!(provider(&fx, "work/shared"), None);

    opts.sync_marks = SyncMarks::Label;
    let report = fx.scan_with(opts.clone());
    assert_eq!(report.sync_roots[0].provider, "Syncthing");
    for dir in ["work/shared", "work/shared/deep"] {
        assert_eq!(provider(&fx, dir).as_deref(), Some("Syncthing"), "{dir}");
    }
    assert_eq!(provider(&fx, "tree/work"), None);
    assert!(fx.live_hash("work/shared/deep/c.txt").is_some());

    opts.sync_marks = SyncMarks::LeaveOut;
    let report = fx.scan_with(opts);
    assert_eq!(report.sync_roots.len(), 1);
    let live = "SELECT COUNT(*) FROM entries WHERE name IN ('b.txt', 'c.txt', 'deep')
                AND deleted_in_scan IS NULL";
    let ended = "SELECT COUNT(*) FROM entries WHERE name IN ('b.txt', 'c.txt')
                 AND end_reason = 'excluded'";
    let count = |sql: &str| fx.db.conn.query_row(sql, [], |r| r.get::<_, i64>(0));
    assert_eq!((count(live).unwrap(), count(ended).unwrap()), (0, 2));
    assert!(fx.live_hash("a.txt").is_some());
    assert!(fx.root.join("work/shared/deep/c.txt").exists());
}

// Milestone 2, low CPU and I/O priority: only when asked for, read back from the scan's thread.
#[cfg(target_os = "linux")]
#[test]
fn a_scan_lowers_its_thread_only_when_asked() {
    struct Nice(std::sync::atomic::AtomicI32);
    impl ScanMonitor for Nice {
        fn progress(&self, _: &str, _: &nasdedup_core::scan::Counts) {
            let stat = fs::read_to_string("/proc/thread-self/stat").unwrap();
            // Field 19, counted from after the parenthesised name, which is field 2.
            let nice = stat
                .rsplit_once(") ")
                .unwrap()
                .1
                .split(' ')
                .nth(16)
                .unwrap();
            self.0.store(nice.parse().unwrap(), Ordering::SeqCst);
        }
    }
    let nice_of = |low: bool| {
        std::thread::spawn(move || {
            let mut fx = Fixture::new();
            let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
            opts.low_priority = low;
            let nice = Nice(i32::MIN.into());
            run_scan_monitored(&mut fx.db, &opts, &nice).unwrap();
            nice.0.into_inner()
        })
        .join()
        .unwrap()
    };
    let normal = nice_of(false);
    assert!(normal < 10);
    assert_eq!(nice_of(true), 10);
}

// Milestone 2: tagged paths are marked on their entries, and follow the rules when they change.
#[test]
fn entries_carry_the_tags_of_the_rules_in_force() {
    let mut fx = Fixture::new();
    fx.write("Masters/a.wav", b"a");
    fx.write("Masters/deep/b.wav", b"b");
    fx.write("other.wav", b"c");
    let tagged = |fx: &Fixture| -> Vec<(String, String)> {
        let mut stmt = fx
            .db
            .conn
            .prepare(
                "SELECT e.name, t.reason FROM entry_tags x JOIN entries e USING (entry_id)
                 JOIN tags t USING (tag_id) WHERE e.deleted_in_scan IS NULL ORDER BY e.name",
            )
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    let rules =
        Rules::from_toml("[[tag]]\nglob = \"**/Masters/**\"\nreason = \"kept on purpose\"\n")
            .unwrap();
    fx.scan_with(ScanOptions::new(&fx.root, rules.clone()));
    let why = "kept on purpose".to_string();
    let want: Vec<_> = ["a.wav", "b.wav", "deep"]
        .map(|n| (n.to_string(), why.clone()))
        .into();
    assert_eq!(tagged(&fx), want);

    // An edited file is a new entry and is tagged again; an unchanged one keeps its tag.
    fx.write("Masters/a.wav", b"a, edited");
    fx.scan_with(ScanOptions::new(&fx.root, rules));
    assert_eq!(tagged(&fx), want);

    fx.scan();
    assert!(tagged(&fx).is_empty(), "the rule is gone, so the tags are");
}

// Milestone 2: `scan --path` on a deleted folder ends its rows, and only when the folder
// above it can show that it is gone.
#[test]
fn rescanning_a_deleted_folder_ends_what_was_in_it() {
    let mut fx = Fixture::new();
    fx.write("gone/a.txt", b"a");
    fx.write("gone/deep/b.txt", b"b");
    fx.write("keep.txt", b"k");
    fx.scan();
    let end = |fx: &mut Fixture, rel: &str| {
        let opts = ScanOptions::new(fx.root.join(rel), Rules::uniform(2));
        end_deleted_root(&mut fx.db, &opts).unwrap()
    };
    assert!(end(&mut fx, "gone").is_none(), "it is still there");
    assert!(end(&mut fx, "never/was").is_none());

    fs::remove_dir_all(fx.root.join("gone")).unwrap();
    let inner = end(&mut fx, "gone/deep").expect("found through the folder above");
    assert_eq!(inner.counts.deleted, 2);
    let outer = end(&mut fx, "gone").unwrap();
    assert_eq!(outer.counts.deleted, 2, "gone itself and a.txt");
    assert_eq!(fx.rows("gone/a.txt")[0].2.as_deref(), Some("deleted"));
    assert!(fx.live_hash("keep.txt").is_some());
    assert!(end(&mut fx, "gone").is_none(), "already ended");
}

// Milestone 2: two names that are not Unicode and differ only there are two files.
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_unicode_stay_apart() {
    use std::os::unix::ffi::OsStrExt;
    let mut fx = Fixture::new();
    for bad in [b"x\xfe.txt", b"x\xfd.txt"] {
        let name = std::ffi::OsStr::from_bytes(bad);
        fs::write(fx.root.join(name), bad).unwrap();
    }
    assert_eq!(fx.scan().counts.hashed_files, 2);
    let again = fx.scan();
    assert_eq!((again.counts.unchanged, again.counts.new), (2, 0));
    let old = fx.root.join(std::ffi::OsStr::from_bytes(b"x\xfe.txt"));
    fs::rename(old, fx.root.join("plain.txt")).unwrap();
    assert_eq!(
        fx.scan().counts.renamed,
        1,
        "the odd name leads back to the disk"
    );
}

// Acceptance: totals match `du`, with hard links once, a sparse file, and a rolled-up folder.
#[cfg(target_os = "linux")]
#[test]
fn the_total_on_disk_is_what_du_says() {
    let mut fx = Fixture::new();
    let a = fx.write("a.bin", &[1u8; 70_000]);
    fs::hard_link(&a, fx.root.join("a2.bin")).unwrap();
    fx.write("deep/er/b.bin", &[2u8; 5_000]);
    fx.write("deep/build/c.o", &[3u8; 9_000]);
    fs::hard_link(&a, fx.root.join("deep/build/a3.bin")).unwrap();
    let sparse = fs::File::create(fx.root.join("sparse.img")).unwrap();
    sparse.set_len(50 << 20).unwrap();
    std::os::unix::fs::symlink("a.bin", fx.root.join("link")).unwrap();
    let rules = Rules::from_toml("[[rule]]\nglob = \"**/build\"\nlevel = 0\n").unwrap();
    let report = fx.scan_with(ScanOptions::new(&fx.root, rules));
    let du = std::process::Command::new("du")
        .args(["-s", "-B1"])
        .arg(&fx.root)
        .output()
        .unwrap();
    let du: u64 = String::from_utf8_lossy(&du.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(report.counts.bytes_allocated, du);
}

// Milestone 2: usage per account and per home folder, with hard links counted once.
#[test]
fn usage_is_rolled_up_per_owner_and_per_home_folder() {
    let mut fx = Fixture::new();
    let a = fx.write("a.bin", &[1u8; 1000]);
    fs::hard_link(&a, fx.root.join("b.bin")).unwrap();
    fx.write("cache/x.bin", &[2u8; 500]);
    let rules = Rules::from_toml("[[rule]]\nglob = \"**/cache\"\nlevel = 0\n").unwrap();
    let mut opts = ScanOptions::new(&fx.root, rules);
    opts.volume_id = Some("v".into());
    fx.scan_with(opts);
    let owners: Vec<_> = query::usage(&fx.db).unwrap();
    let sum = |by: &str| -> (u64, u64) {
        let rows = owners.iter().filter(|u| u.by == by);
        rows.fold((0, 0), |s, u| (s.0 + u.files, s.1 + u.bytes))
    };
    assert_eq!(sum("owner"), (2, 1500));

    // Stand in for a home folder: the temp tree is not one on every machine.
    fx.db
        .conn
        .execute_batch("UPDATE dirs SET path = 'Users/dani/' || dir_id")
        .unwrap();
    let rows = query::usage(&fx.db).unwrap();
    let home: Vec<_> = rows.iter().filter(|u| u.by == "profile").collect();
    assert_eq!(home.len(), 1);
    assert_eq!((home[0].name.as_str(), home[0].bytes), ("dani", 1500));
}

// Milestone 2: a rolled-up folder that grew is flagged against the last completed scan.
#[test]
fn a_rolled_up_folder_that_grew_is_flagged() {
    let mut fx = Fixture::new();
    fx.write("cache/x.bin", b"small");
    let rules = Rules::from_toml(
        "[expansion]\nvolume_percent = 100\nlargest = 0\ngrowth_bytes = 1000\n\
         [[rule]]\nglob = \"**/cache\"\nlevel = 0\n",
    )
    .unwrap();
    fx.scan_with(ScanOptions::new(&fx.root, rules.clone()));
    assert!(query::flags(&fx.db).unwrap().is_empty());
    fx.write("cache/y.bin", &[0u8; 2000]);
    fx.scan_with(ScanOptions::new(&fx.root, rules.clone()));
    let flags = query::flags(&fx.db).unwrap();
    assert_eq!(flags.len(), 1);
    assert!(flags[0].path.ends_with("tree/cache"));
    assert_eq!(flags[0].reasons, ["2000 bytes more than at the last scan"]);
    fx.scan_with(ScanOptions::new(&fx.root, rules));
    assert!(
        query::flags(&fx.db).unwrap().is_empty(),
        "it stopped growing"
    );
}

// Space accounting is stored for every scan, and explained only for a whole volume.
#[test]
fn a_folder_scan_records_its_space_without_explaining_a_gap() {
    let mut fx = Fixture::new();
    fx.write("a.bin", &[1u8; 1000]);
    let id = fx.scan().scan_id;
    let space = query::space(&fx.db, Some(id)).unwrap();
    assert_eq!(space[0].scanned_bytes, 1000);
    assert!(!space[0].whole_volume && space[0].items.is_empty());
    assert_eq!(space[0].unexplained, None);
    assert!(query::space(&fx.db, None).unwrap().is_empty());
    assert!(query::space(&fx.db, Some(99)).is_err());
}

// A quick scan opens no file, keeps what is known, and leaves the rest for a later scan.
#[test]
fn a_quick_scan_reads_no_contents_and_forgets_none() {
    let mut fx = Fixture::new();
    fx.write("kept.txt", b"kept");
    fx.write("changed.txt", b"before");
    fx.scan();
    fx.write("changed.txt", b"after, longer");
    fx.write("new.txt", b"new");
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.quick = true;
    let r = fx.scan_with(opts);
    assert_eq!((r.counts.new, r.counts.changed), (1, 1));
    assert_eq!(r.counts.hashed_files, 0);
    let hashed = |fx: &Fixture, rel: &str| fx.rows(rel).last().unwrap().0.is_some();
    assert!(hashed(&fx, "kept.txt"));
    assert!(!hashed(&fx, "changed.txt") && !hashed(&fx, "new.txt"));
    let sniffed = "SELECT COUNT(detected_type) FROM entries WHERE name = 'new.txt'";
    let n: i64 = fx.db.conn.query_row(sniffed, [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "not even its first bytes");
    assert_eq!(fx.scan().counts.hashed_files, 2);
    assert!(hashed(&fx, "changed.txt") && hashed(&fx, "new.txt"));
}

// Rows are ended when what they describe is gone: also when a file now has the folder's name.
#[test]
fn a_folder_replaced_by_a_file_ends_what_was_in_it() {
    let mut fx = Fixture::new();
    fx.write("x/a.txt", b"a");
    fx.write("x/deep/b.txt", b"b");
    fx.scan();
    fs::remove_dir_all(fx.root.join("x")).unwrap();
    fx.write("x", b"now a file");
    let report = fx.scan();
    for rel in ["x/a.txt", "x/deep", "x/deep/b.txt"] {
        assert_eq!(fx.rows(rel)[0].1, Some(report.scan_id), "{rel} is ended");
    }
    assert!(fx.live_hash("x").is_some());
}

// A rollup replaces what was recorded in a folder, but only a rollup that saw the folder.
#[test]
fn a_rollup_of_a_folder_that_cannot_be_seen_ends_nothing() {
    let mut fx = Fixture::new();
    fx.write("build/x.o", &[1; 100]);
    fx.scan();
    let rules =
        Rules::from_toml("default_level = 2\n[[rule]]\nglob = \"**/build\"\nlevel = 0\n").unwrap();
    let build = fx.root.join("build");
    let good = ScanOptions::new(&fx.root, rules);
    let mut unreadable = good.clone();
    unreadable.fail_dirs = vec![build.clone()];
    let mut pulled = good.clone();
    pulled.vanished_dirs = vec![build];
    let rollup = |fx: &Fixture| -> (Option<i64>, bool) {
        let sql = "SELECT rollup_bytes, incomplete FROM entries WHERE name = 'build'";
        let row = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
        fx.db.conn.query_row(sql, [], row).unwrap()
    };
    for opts in [&unreadable, &pulled] {
        let report = fx.scan_with(opts.clone());
        assert_eq!(report.counts.incomplete_dirs, 1);
        assert_eq!(report.errors.len(), 1);
        assert!(fx.live_hash("build/x.o").is_some());
        assert_eq!(rollup(&fx), (None, true));
    }
    fx.scan_with(good);
    assert_eq!(rollup(&fx), (Some(100), false));
    // The last figure stays when the folder is out of reach again.
    for opts in [unreadable, pulled] {
        fx.scan_with(opts);
        assert_eq!(rollup(&fx), (Some(100), true));
    }
}

// FAT keeps no file IDs: systems make them up from a file's place or at each mount. With equal
// sizes and dates, as in a ROM set, another file's hash would be taken for this one's.
#[test]
fn file_ids_of_a_fat_volume_are_not_believed() {
    let mut fx = Fixture::new();
    fx.write("a.rom", b"aaaa");
    let mut opts = ScanOptions::new(&fx.root, Rules::uniform(2));
    opts.filesystem = Some("exFAT".into());
    fx.scan_with(opts.clone());
    let ids = "SELECT COUNT(file_id) FROM entries WHERE kind = 'file'";
    let n: i64 = fx.db.conn.query_row(ids, [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    fs::rename(fx.root.join("a.rom"), fx.root.join("b.rom")).unwrap();
    let report = fx.scan_with(opts.clone());
    assert_eq!((report.counts.hashed_files, report.counts.renamed), (1, 0));
    // And a file that is still there is not read again for want of an ID.
    assert_eq!(fx.scan_with(opts).counts.hashed_files, 0);
}

// Windows and macOS keep the old spelling working, so the old name seems to be there still.
#[test]
fn a_change_of_case_alone_is_a_rename() {
    let mut fx = Fixture::new();
    fx.write("Name.txt", b"text");
    fx.scan();
    fs::rename(fx.root.join("Name.txt"), fx.root.join("name.TXT")).unwrap();
    let c = fx.scan().counts;
    assert_eq!((c.renamed, c.hardlinks, c.deleted), (1, 0, 0));
    assert_eq!(fx.rows("Name.txt")[0].2.as_deref(), Some("moved"));
    assert!(fx.live_hash("name.TXT").is_some());
}

// A folder's row follows the folder: its time and owner are not those of the first scan forever.
#[test]
fn a_folders_own_metadata_is_kept_up_to_date() {
    let mut fx = Fixture::new();
    fx.write("d/a.txt", b"a");
    fx.scan();
    fx.db
        .conn
        .execute(
            "UPDATE entries SET owner = 'old', mtime_ns = 1 WHERE name = 'd'",
            [],
        )
        .unwrap();
    fx.scan();
    let sql = "SELECT COUNT(*) FROM entries WHERE name = 'd' AND (owner = 'old' OR mtime_ns = 1)";
    let stale: i64 = fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(stale, 0);
}

// An index from before created dates were kept gets them without reading a file again.
#[test]
fn a_file_that_did_not_change_gets_the_created_date_it_lacks() {
    let mut fx = Fixture::new();
    fx.write("a.txt", b"alpha");
    fx.scan();
    let date = "SELECT created_ns FROM entries WHERE name = 'a.txt'";
    let first: Option<i64> = fx.db.conn.query_row(date, [], |r| r.get(0)).unwrap();
    let forget = "UPDATE entries SET created_ns = NULL";
    fx.db.conn.execute(forget, []).unwrap();
    let again = fx.scan();
    assert_eq!((again.counts.new, again.counts.unchanged), (0, 1));
    let second: Option<i64> = fx.db.conn.query_row(date, [], |r| r.get(0)).unwrap();
    assert_eq!(first, second);
    // Every file system the tests run on has it on Windows and macOS; on Linux not all do.
    assert!(first.is_some() || cfg!(target_os = "linux"));
}
