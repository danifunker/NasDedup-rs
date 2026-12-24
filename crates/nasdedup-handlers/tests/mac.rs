//! Archives of the classic Mac (docs/PLAN.md milestone 4). Real ones, StuffIt 1.5 to 5 and
//! Compact Pro from the Info-Mac collection, were read by hand.
#![cfg(all(feature = "mac", feature = "tar"))]

use std::fs;

use arc_mac::stuffit::{build_archive, StuffItInput, WriteMethod};
use fs_mac::binhex::{build_binhex, BinHexFile};
use nasdedup_core::query::{contents, Contents};
use nasdedup_core::{run_scan, Db, Rules, ScanOptions};

fn scanned(files: &[(&str, Vec<u8>)]) -> Vec<Contents> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tree");
    fs::create_dir(&root).unwrap();
    fs::create_dir(tmp.path().join("scratch")).unwrap();
    for (name, data) in files {
        fs::write(root.join(name), data).unwrap();
    }
    let mut db = Db::open_in_memory().unwrap();
    let mut opts = ScanOptions::new(&root, Rules::builtin());
    opts.handlers = nasdedup_handlers::registry(&[]);
    opts.scratch_dir = Some(tmp.path().join("scratch"));
    let report = run_scan(&mut db, &opts).unwrap();
    assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
    let of = |name: &str| contents(&db, &root.join(name)).unwrap();
    files.iter().map(|(name, _)| of(name)).collect()
}

fn stuffit() -> Vec<u8> {
    let file = |name: &str, data: &[u8], rsrc: &[u8]| StuffItInput {
        name: name.into(),
        type_code: *b"TEXT",
        creator_code: *b"ttxt",
        finder_flags: 0,
        create_date: 0,
        mod_date: 2_082_844_800 + 86_400,
        data_fork: data.to_vec(),
        resource_fork: rsrc.to_vec(),
    };
    let files = [
        file("Read/Me", b"hello hello hello", b"icons"),
        file("Runs", &[0x90; 500], b""),
    ];
    build_archive(&files, WriteMethod::Rle).unwrap()
}

fn paths(c: &Contents) -> Vec<&str> {
    c.members.iter().map(|m| m.path.as_str()).collect()
}

// M4: both parts of a Mac file are members, and an archive inside BinHex is opened.
#[test]
fn stuffit_and_binhex_are_opened_with_both_forks() {
    let sit = stuffit();
    let hqx = |data: Vec<u8>, rsrc: Vec<u8>| {
        let file = BinHexFile {
            name: "Inside.sit".into(),
            type_code: *b"SIT!",
            creator_code: *b"SIT!",
            flags: 0,
            data_fork: data,
            resource_fork: rsrc,
        };
        build_binhex(&file).into_bytes()
    };
    let packed = hqx(sit.clone(), vec![0x90; 9]);
    let mut mail = b"From: somebody\n\nIt follows.\n".to_vec();
    mail.extend(&packed);
    let mut damaged = packed.clone();
    // A letter near the end, inside the data.
    let at = damaged.len() - 60;
    damaged[at] = if damaged[at] == b'!' { b'"' } else { b'!' };
    let found = scanned(&[
        ("a.sit", sit.clone()),
        ("a.sit.hqx", packed),
        ("mail.hqx", mail),
        ("damaged.hqx", damaged),
        ("cut.sit", sit[..sit.len() - 20].to_vec()),
    ]);
    let want = ["Read:Me", "Read:Me/..namedfork/rsrc", "Runs"];
    assert_eq!(paths(&found[0]), want);
    assert_eq!(found[0].members[0].size, 17);
    assert!(found[0].members.iter().all(|m| m.sha256.is_some()));
    for hqx in &found[1..3] {
        assert!(hqx.complete, "{:?}", hqx.note);
        let inner: Vec<_> = want.iter().map(|w| format!("Inside.sit/{w}")).collect();
        let all = paths(hqx);
        assert_eq!(all[0], "Inside.sit");
        assert!(inner.iter().all(|w| all.contains(&w.as_str())), "{all:?}");
        assert!(all.contains(&"Inside.sit/..namedfork/rsrc"));
        let sum = |c: &Contents, p: &str| {
            let mut all = c.members.iter();
            all.find(|m| m.path == p).unwrap().sha256.clone()
        };
        assert_eq!(sum(hqx, &inner[2]), sum(&found[0], "Runs"));
    }
    let noted = |c: &Contents| {
        let member = c.members.iter().any(|m| m.note.is_some());
        member || c.note.is_some()
    };
    assert!(noted(&found[3]) && noted(&found[4]));
}
