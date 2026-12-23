//! Exact-duplicate reports over real scans (docs/PLAN.md milestone 6, docs/BRIEF.md
//! § Exact-duplicate reports). Each test names the rule it covers.

use std::fs;
use std::path::Path;

use nasdedup_core::duplicates::{
    duplicates, DuplicateItem, DuplicateQuery, DuplicateReport, ItemKind, Role,
};
use nasdedup_core::{run_scan, Db, Rules, ScanOptions};

struct Fixture {
    tmp: tempfile::TempDir,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open_in_memory().unwrap();
        Fixture { tmp, db }
    }

    /// The first part of the path is the volume.
    fn write(&self, path: &str, data: &[u8]) {
        let p = self.tmp.path().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn scan(&mut self, volume: &str) {
        self.scan_with(volume, Rules::uniform(2));
    }

    fn scan_with(&mut self, volume: &str, rules: Rules) {
        let mut opts = ScanOptions::new(self.tmp.path().join(volume), rules);
        opts.volume_id = Some(volume.to_string());
        assert!(run_scan(&mut self.db, &opts).unwrap().completed);
        // A plain disk, whatever the tests run on.
        let sql = "UPDATE volumes SET filesystem = 'NTFS'";
        self.db.conn.execute(sql, []).unwrap();
        // What a file takes on disk depends on the system: make it its size.
        let sql = "UPDATE entries SET allocated_size = size WHERE kind = 'file'";
        self.db.conn.execute(sql, []).unwrap();
    }

    fn limited(&self, limit: usize) -> DuplicateReport {
        let query = DuplicateQuery {
            limit,
            ..DuplicateQuery::default()
        };
        duplicates(&self.db, &query).unwrap()
    }

    fn report(&self) -> DuplicateReport {
        self.limited(100)
    }
}

/// The copies of an item as `role path`, without the folders above the volume's own.
fn copies(item: &DuplicateItem) -> Vec<String> {
    let short = |c: &nasdedup_core::duplicates::CopyRow| {
        let role = match c.role {
            Role::Kept => "kept",
            Role::Extra => "extra",
            Role::OtherVolume => "other",
        };
        let mark = format!("{}/", c.volume_id);
        let at = c.path.rfind(&mark).expect("inside its volume's folder");
        format!("{role} {}", &c.path[at..])
    };
    item.paths.iter().map(short).collect()
}

fn figures(r: &DuplicateReport) -> (u64, u64, u64) {
    (r.low, r.high, r.other_volumes)
}

#[test]
fn copies_of_a_file_are_found_and_one_is_kept() {
    let mut fx = Fixture::new();
    for name in ["v/a.bin", "v/deep/er/b.bin", "v/other/c.bin"] {
        fx.write(name, &[1; 1000]);
    }
    fx.write("v/unique.bin", &[2; 1000]);
    fx.write("v/empty1", b"");
    fx.write("v/empty2", b"");
    fx.scan("v");
    let r = fx.report();
    assert_eq!(figures(&r), (2000, 2000, 0));
    assert_eq!((r.file_groups, r.folder_groups), (1, 0));
    let want = [
        "kept v/a.bin",
        "extra v/other/c.bin",
        "extra v/deep/er/b.bin",
    ];
    assert_eq!(copies(&r.items[0]), want);
    // A copy that is gone is no copy.
    fs::remove_file(fx.tmp.path().join("v/a.bin")).unwrap();
    fx.scan("v");
    assert_eq!(figures(&fx.report()), (1000, 1000, 0));
}

// "Whole duplicated folder trees are reported as one item, not file by file."
#[test]
fn a_copied_folder_tree_is_one_item_and_nothing_counts_twice() {
    let mut fx = Fixture::new();
    for top in ["v/one", "v/two/copy"] {
        fx.write(&format!("{top}/a.bin"), &[1; 1000]);
        fx.write(&format!("{top}/sub/b.bin"), &[2; 500]);
        fx.write(&format!("{top}/sub/c.bin"), &[3; 200]);
        fs::create_dir_all(fx.tmp.path().join(top).join("empty")).unwrap();
    }
    fx.write("v/two/more.txt", b"so that `two` itself is no copy");
    // Elsewhere: a third copy of only the subfolder, and a third of one file.
    fx.write("v/three/sub/b.bin", &[2; 500]);
    fx.write("v/three/sub/c.bin", &[3; 200]);
    fx.write("v/three/x.txt", b"x");
    fx.write("v/loose/a.bin", &[1; 1000]);
    fx.scan("v");
    let r = fx.report();
    let shown: Vec<_> = r.items.iter().map(|i| (i.kind, i.files, i.high)).collect();
    let want = [
        (ItemKind::Folder, 3, 1700),
        (ItemKind::File, 1, 1000),
        (ItemKind::Folder, 2, 700),
    ];
    assert_eq!(shown, want);
    assert_eq!(copies(&r.items[0]), ["kept v/one", "extra v/two/copy"]);
    // What lies in the extra tree is not named again.
    assert_eq!(
        copies(&r.items[1]),
        ["kept v/one/a.bin", "extra v/loose/a.bin"]
    );
    assert_eq!(copies(&r.items[2]), ["kept v/one/sub", "extra v/three/sub"]);
    // The unique contents are 1700 bytes and the two texts; all else is extra.
    assert_eq!(r.high, 1700 + 1000 + 700);
}

#[test]
fn folders_that_differ_or_are_not_fully_known_are_never_called_copies() {
    let mut fx = Fixture::new();
    for top in ["name", "content", "extra", "level"] {
        for side in ["l", "r"] {
            fx.write(&format!("v/{top}/{side}/a.bin"), top.as_bytes());
            fx.write(&format!("v/{top}/{side}/b.bin"), &[top.len() as u8; 100]);
        }
    }
    let v = fx.tmp.path().join("v");
    fs::rename(v.join("name/r/a.bin"), v.join("name/r/A2.bin")).unwrap();
    fx.write("v/content/r/a.bin", b"CONTENT");
    fx.write("v/extra/r/c.bin", b"more");
    let rules = "default_level = 2\n[[rule]]\nglob = \"**/level/r\"\nlevel = 1\n";
    fx.scan_with("v", Rules::from_toml(rules).unwrap());
    let r = fx.report();
    assert_eq!(r.folder_groups, 0, "{:?}", r.items);
    assert_eq!(r.not_compared_files, 2, "level 1 reads no contents");
    // The same tree, but one side was only half seen.
    let mut fx = Fixture::new();
    for side in ["l", "r"] {
        fx.write(&format!("v/{side}/a.bin"), &[1; 100]);
    }
    fx.scan("v");
    assert_eq!(fx.report().folder_groups, 1);
    let half = "UPDATE entries SET incomplete = 1 WHERE name = 'r'";
    fx.db.conn.execute(half, []).unwrap();
    let r = fx.report();
    assert_eq!((r.folder_groups, r.file_groups), (0, 1));
}

// A copy on another volume may be the backup: it is never counted as extra.
#[test]
fn copies_on_other_volumes_are_a_figure_of_their_own() {
    let mut fx = Fixture::new();
    for top in ["pc/photos", "disk/backup", "disk/old/backup"] {
        fx.write(&format!("{top}/a.jpg"), &[1; 1000]);
        fx.write(&format!("{top}/b.jpg"), &[2; 500]);
    }
    fx.write("disk/old/note.txt", b"n");
    fx.write("disk/single.jpg", &[1; 1000]);
    fx.write("pc/only-here.txt", b"unique");
    fx.scan("disk");
    assert_eq!(figures(&fx.report()), (2500, 2500, 0), "one volume alone");
    fx.scan("pc");
    let mark = "UPDATE volumes SET permanent = 1 WHERE volume_id = 'pc'";
    fx.db.conn.execute(mark, []).unwrap();
    let r = fx.report();
    assert_eq!(figures(&r), (2500, 2500, 1500));
    let want = [
        "kept pc/photos",
        "other disk/backup",
        "extra disk/old/backup",
    ];
    assert_eq!(copies(&r.items[0]), want, "the permanent volume's stays");
    let single = &r.items[1];
    assert_eq!((single.high, single.other_volumes), (1000, 0));
}

// Hard links are one copy: removing one frees nothing.
#[test]
fn hard_links_are_not_duplicates() {
    let mut fx = Fixture::new();
    fx.write("v/day1/a.bin", &[1; 1000]);
    fx.write("v/day1/b.bin", &[2; 1000]);
    fs::create_dir(fx.tmp.path().join("v/day2")).unwrap();
    let link = |from: &str, to: &str| {
        let at = |p: &str| fx.tmp.path().join(p);
        fs::hard_link(at(from), at(to)).unwrap();
    };
    link("v/day1/a.bin", "v/day2/a.bin");
    link("v/day1/b.bin", "v/day2/b.bin");
    fx.scan("v");
    let r = fx.report();
    assert_eq!(figures(&r), (0, 0, 0), "{:?}", r.items);
    // A real copy, and one with a link outside the index.
    fx.write("v/real.bin", &[1; 1000]);
    fx.write("v/linked.bin", &[1; 1000]);
    fs::hard_link(
        fx.tmp.path().join("v/linked.bin"),
        fx.tmp.path().join("outside.bin"),
    )
    .unwrap();
    fx.scan("v");
    let r = fx.report();
    assert_eq!(r.items[0].copies, 3, "the pair of links is one");
    assert_eq!(r.high, 2000);
    assert_eq!(
        r.low, 1000,
        "the one with a link elsewhere may free nothing"
    );
}

// "Tagged paths are listed separately and never counted as waste."
#[test]
fn copies_kept_on_purpose_are_listed_apart() {
    let mut fx = Fixture::new();
    for top in ["v/work", "v/masters"] {
        fx.write(&format!("{top}/a.bin"), &[1; 1000]);
    }
    fx.write("v/b1.bin", &[2; 300]);
    fx.write("v/b2.bin", &[2; 300]);
    let rules = "default_level = 2\n[[tag]]\nglob = \"**/masters/**\"\nreason = \"originals\"\n";
    fx.scan_with("v", Rules::from_toml(rules).unwrap());
    let r = fx.report();
    assert_eq!(figures(&r), (300, 300, 0));
    let i = &r.intentional[0];
    assert_eq!(
        (i.reason.as_str(), i.files, i.bytes),
        ("originals", 1, 1000)
    );
}

// "Every estimate carries a low and high figure and the method."
#[test]
fn blocks_that_may_be_shared_make_the_low_figure_zero() {
    let mut fx = Fixture::new();
    fx.write("v/a.bin", &[1; 1000]);
    fx.write("v/b.bin", &[1; 1000]);
    fx.scan("v");
    let set = "UPDATE volumes SET filesystem = 'btrfs'";
    fx.db.conn.execute(set, []).unwrap();
    let r = fx.report();
    assert_eq!(figures(&r), (0, 1000, 0));
    assert!(r.method.contains("low leaves out"));
}

#[test]
fn a_short_list_still_has_all_in_its_totals() {
    let mut fx = Fixture::new();
    for i in 1..=5u8 {
        for copy in 0..2 {
            fx.write(&format!("v/{i}-{copy}.bin"), &vec![i; i as usize * 100]);
        }
    }
    fx.scan("v");
    let r = fx.limited(2);
    let sizes: Vec<_> = r.items.iter().map(|i| i.high).collect();
    assert_eq!(sizes, [500, 400]);
    assert_eq!((r.file_groups, r.high), (5, 1500));
    assert!(Path::new(&r.items[0].paths[0].path).ends_with("5-0.bin"));
}

// A folder that holds nothing but another one: whichever is reported, once.
#[test]
fn a_folder_in_a_folder_of_its_own_is_not_counted_twice() {
    let mut fx = Fixture::new();
    for top in ["v/a/deep/x", "v/b/deep/x", "v/x"] {
        fx.write(&format!("{top}/f.bin"), &[1; 1000]);
    }
    fx.write("v/a/1.txt", b"a");
    fx.write("v/b/2.txt", b"b");
    fx.scan("v");
    assert_eq!(figures(&fx.report()), (2000, 2000, 0), "three copies");
}

// Duplicates on a NAS: its shares are folders of one disk, a drive plugged into it is not.
#[test]
fn shares_of_one_server_are_one_disk() {
    let mut fx = Fixture::new();
    let shares = ["share:nas/media", "share:nas/software", "share:nas/usb"];
    for (dir, id) in ["media", "software", "usb"].iter().zip(shares) {
        fx.write(&format!("{dir}/{dir}.bin"), &[1; 1000]);
        let mut opts = ScanOptions::new(fx.tmp.path().join(dir), Rules::uniform(2));
        opts.volume_id = Some(id.to_string());
        run_scan(&mut fx.db, &opts).unwrap();
    }
    let db = &fx.db.conn;
    let set = |sql: &str| db.execute(sql, []).unwrap();
    set("UPDATE entries SET allocated_size = size WHERE kind = 'file'");
    set("UPDATE volumes SET capacity = 5 WHERE volume_id = 'share:nas/usb'");
    let r = fx.report();
    // One of the two on the NAS's own disk is extra; what the share reports cannot be certain.
    assert_eq!(figures(&r), (0, 1000, 1000));
    assert_eq!(r.items[0].copies, 3);
}

// One file reached through two shares is one file: "the other copy" would be the only one.
#[test]
fn a_share_inside_another_share_makes_no_duplicates() {
    let mut fx = Fixture::new();
    fx.write("games/ps2/a.iso", &[1; 1000]);
    fx.write("games/ps2/b.iso", &[2; 1000]);
    fx.write("games/readme.txt", b"r");
    for (dir, id) in [("games", "share:nas/games"), ("games/ps2", "share:nas/ps2")] {
        let mut opts = ScanOptions::new(fx.tmp.path().join(dir), Rules::uniform(2));
        opts.volume_id = Some(id.to_string());
        run_scan(&mut fx.db, &opts).unwrap();
    }
    let r = fx.report();
    assert_eq!(figures(&r), (0, 0, 0), "{:?}", r.items);
    // A real copy beside it still is one, and only one.
    fx.write("games/copy.iso", &[1; 1000]);
    let mut opts = ScanOptions::new(fx.tmp.path().join("games"), Rules::uniform(2));
    opts.volume_id = Some("share:nas/games".into());
    run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!(fx.report().items[0].copies, 2);
}

// Shares of a Btrfs volume number their files each from the start: a tree copied from one to the
// other can have the very same IDs and dates, and still is a copy.
#[test]
fn files_of_two_shares_with_the_same_id_are_two_files() {
    let mut fx = Fixture::new();
    for share in ["vol/Media", "vol/Backup"] {
        fx.write(&format!("{share}/a.iso"), &[1; 1000]);
        fx.write(&format!("{share}/b.iso"), &[2; 1000]);
    }
    fx.write("vol/Games/a.iso", &[1; 1000]);
    fx.scan("vol");
    let sql = "UPDATE entries SET mtime_ns = 5, file_id = name WHERE kind = 'file'";
    fx.db.conn.execute(sql, []).unwrap();
    let r = fx.report();
    assert_eq!(r.items[0].copies, 2, "the folders: {:?}", r.items);
    assert_eq!(r.high, 3000, "and the file in the third share");
}
