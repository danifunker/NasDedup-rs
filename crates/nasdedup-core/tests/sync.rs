//! One machine's index in another's (docs/PLAN.md milestone 5), without a network between them.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use nasdedup_core::compare::{compare, read_in_full, CompareOptions, Which};
use nasdedup_core::duplicates::{duplicates, DuplicateQuery};
use nasdedup_core::sync::{
    abandon, combine, purge, send, senders, take, want, wanted, welcome, Batch, Hello, Sent,
    Welcome, PROTOCOL,
};
use nasdedup_core::whereabouts::{self, Group};
use nasdedup_core::{db, run_scan, Db, Rules, ScanMonitor, ScanOptions};

struct Never;
impl ScanMonitor for Never {}

/// A computer with files and an index of them.
struct Machine {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
    volume: String,
}

impl Machine {
    fn new(name: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = nasdedup_core::platform::canonical(tmp.path())
            .unwrap()
            .join(name);
        fs::create_dir(&root).unwrap();
        Machine {
            _tmp: tmp,
            root,
            db: Db::open_in_memory().unwrap(),
            volume: format!("test:{name}"),
        }
    }

    fn write(&self, name: &str, data: &[u8]) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn scan(&mut self, level: u8) {
        let mut opts = ScanOptions::new(&self.root, Rules::uniform(level));
        opts.volume_id = Some(self.volume.clone());
        assert!(run_scan(&mut self.db, &opts).unwrap().completed);
    }

    fn compare(&mut self) -> u64 {
        let done = compare(&mut self.db, &CompareOptions::default(), &Never).unwrap();
        done.sampled + done.hashed
    }

    fn hello(&self) -> Hello {
        Hello {
            protocol: PROTOCOL,
            schema: db::SCHEMA_VERSION,
            machine_id: self.db.machine_id("test").unwrap(),
            hostname: self.volume.clone(),
            os: "test".into(),
            arch: "test".into(),
            version: "0".into(),
            watch: false,
        }
    }

    /// Sync into `hub`, and remember the batches in `carried`.
    fn sync(&mut self, hub: &mut Db, carried: &RefCell<Vec<Batch>>) -> Sent {
        let hello = self.hello();
        let Welcome::Ready { index, received } = welcome(hub, &hello).unwrap() else {
            panic!("refused");
        };
        let hub = RefCell::new(hub);
        let mut deliver = |batch: Batch| {
            let done = take(&mut hub.borrow_mut(), &hello.machine_id, &batch);
            carried.borrow_mut().push(batch);
            done
        };
        send(&mut self.db, &index, received, &mut deliver, &|| false).unwrap()
    }
}

/// Everything in a table, as text.
fn dump(db: &Db, sql: &str) -> Vec<String> {
    let mut stmt = db.conn.prepare(sql).unwrap();
    let columns = stmt.column_count();
    let rows = stmt.query_map([], |r| {
        let cell = |i| format!("{:?}", r.get_ref(i).unwrap());
        Ok((0..columns).map(cell).collect::<Vec<_>>().join("|"))
    });
    rows.unwrap().map(Result::unwrap).collect()
}

const LIVE: &str = "SELECT d.path, e.name, e.kind, e.size, e.content_hash, e.mtime_ns, e.incomplete
     FROM entries e JOIN dirs d ON d.dir_id = e.dir_id
     WHERE e.deleted_in_scan IS NULL AND e.volume_id LIKE 'test:pc' ORDER BY 1, 2";
const ALL: &str = "SELECT * FROM entries ORDER BY entry_id";

fn none() -> RefCell<Vec<Batch>> {
    RefCell::new(Vec::new())
}

// Acceptance: "Agent keeps scanning with the hub down, then syncs; a repeated sync batch changes
// nothing."
#[test]
fn what_changed_is_sent_and_sending_again_changes_nothing() {
    let (mut pc, mut hub) = (Machine::new("pc"), Db::open_in_memory().unwrap());
    pc.write("a.txt", b"alpha");
    pc.write("sub/b.txt", b"beta");
    pc.write("sub/deep/c.txt", b"gamma");
    pc.write("gone/d.txt", b"delta");
    pc.scan(2);
    let carried = none();
    let first = pc.sync(&mut hub, &carried);
    assert!(first.folders >= 4 && !first.anew, "{first:?}");
    assert_eq!(dump(&hub, LIVE), dump(&pc.db, LIVE));

    let before = dump(&hub, ALL);
    assert_eq!(pc.sync(&mut hub, &none()), Sent::default());
    // The last batch once more, as after an answer that got lost.
    let id = pc.hello().machine_id;
    let last = carried.borrow().last().unwrap().clone();
    take(&mut hub, &id, &last).unwrap();
    assert_eq!(dump(&hub, ALL), before);

    // Two scans while the hub was away, and one sync.
    pc.write("a.txt", b"alpha changed");
    pc.scan(2);
    fs::remove_dir_all(pc.root.join("gone")).unwrap();
    pc.write("sub/new.txt", b"new");
    pc.scan(2);
    let second = pc.sync(&mut hub, &none());
    assert!(second.folders < first.folders + 1, "{second:?}");
    assert_eq!(dump(&hub, LIVE), dump(&pc.db, LIVE));
    let ended = "SELECT name, end_reason FROM entries WHERE deleted_in_scan IS NOT NULL ORDER BY 1";
    let ended = dump(&hub, ended).join(" ");
    for what in ["a.txt", "changed", "d.txt", "deleted"] {
        let bytes = format!("{:?}", what.as_bytes());
        assert!(ended.contains(&bytes), "{what}: {ended}");
    }
}

// Copies on the PC and on the hub's own disk are found, with no more than names and sizes first.
#[test]
fn copies_on_two_machines_are_found() {
    let (mut pc, mut nas) = (Machine::new("pc"), Machine::new("nas"));
    let film: Vec<u8> = (0..900_000u32)
        .map(|n| (n.wrapping_mul(n) >> 7) as u8)
        .collect();
    let mut other = film.clone();
    other[450_000] ^= 1;
    pc.write("films/holiday.mkv", &film);
    pc.write("films/other.mkv", &other[..800_000]);
    nas.write("Media/Holiday 2019.mkv", &film);
    nas.write("Media/unlike.mkv", &vec![1; 800_000]);
    // The PC read everything, the NAS only names and sizes.
    pc.scan(2);
    nas.scan(1);
    let id = pc.hello().machine_id;
    pc.sync(&mut nas.db, &none());
    let sizes = wanted(&nas.db, &id).unwrap();
    assert_eq!(sizes, [900_000, 800_000]);
    want(&mut pc.db, &sizes).unwrap();
    assert_eq!(pc.compare(), 2);
    assert_eq!(pc.sync(&mut nas.db, &none()).folders, 1);
    assert!(wanted(&nas.db, &id).unwrap().is_empty());
    // The hub samples its own, and cannot reach the PC's.
    nas.compare();
    let query = DuplicateQuery {
        limit: 10,
        reference_only: false,
    };
    let found = duplicates(&nas.db, &query).unwrap();
    assert_eq!(found.items.len(), 1, "{found:?}");
    let places: Vec<&str> = found.items[0].paths.iter().map(|p| &*p.volume_id).collect();
    assert_eq!(places.len(), 2);
    assert!(places.contains(&"test:pc") && places.contains(&"test:nas"));
    assert!(!found.items[0].confirmed);
}

#[test]
fn a_new_hub_gets_everything_and_a_cut_off_sync_is_made_up_for() {
    let (mut pc, mut hub) = (Machine::new("pc"), Db::open_in_memory().unwrap());
    for n in 0..30 {
        pc.write(&format!("d{n}/a.txt"), format!("{n}").as_bytes());
    }
    pc.scan(2);
    let hello = pc.hello();
    let Welcome::Ready { index, received } = welcome(&hub, &hello).unwrap() else {
        panic!("refused");
    };
    // The volume is begun, and then the line is cut.
    let mut first = true;
    let mut deliver = |batch: Batch| {
        anyhow::ensure!(std::mem::take(&mut first), "cut off");
        take(&mut hub, &hello.machine_id, &batch)
    };
    assert!(send(&mut pc.db, &index, received, &mut deliver, &|| false).is_err());
    abandon(&hub, &hello.machine_id).unwrap();
    pc.sync(&mut hub, &none());
    assert_eq!(dump(&hub, LIVE), dump(&pc.db, LIVE));
    let open = "SELECT 1 FROM entries e JOIN scans s ON s.scan_id = e.last_scan
                WHERE e.deleted_in_scan IS NULL AND s.completed = 0";
    assert!(dump(&hub, open).is_empty());

    let mut other = Db::open_in_memory().unwrap();
    assert!(pc.sync(&mut other, &none()).anew);
    assert_eq!(dump(&other, LIVE), dump(&pc.db, LIVE));
}

#[test]
fn a_volume_belongs_to_one_machine_and_can_be_cleared_out() {
    let (mut pc, mut mac) = (Machine::new("pc"), Machine::new("mac"));
    let mut hub = Db::open_in_memory().unwrap();
    mac.volume = pc.volume.clone();
    pc.write("a.txt", b"alpha");
    mac.write("b.txt", b"beta");
    pc.scan(2);
    mac.scan(2);
    pc.sync(&mut hub, &none());
    let before = dump(&hub, LIVE);
    let sent = mac.sync(&mut hub, &none());
    assert_eq!(sent.refused.len(), 1);
    assert_eq!(dump(&hub, LIVE), before);
    // One that sends folders of a volume it did not begin is broken, or worse.
    let id = mac.hello().machine_id;
    let folder = nasdedup_core::sync::FolderState {
        volume_id: pc.volume.clone(),
        path: String::new(),
        sync_provider: None,
        entries: Vec::new(),
    };
    let number = senders(&hub)
        .unwrap()
        .iter()
        .filter(|s| s.machine_id == id)
        .count() as u64;
    for number in number..number + 3 {
        let parts = vec![nasdedup_core::sync::Part::Folder(folder.clone())];
        let _ = take(&mut hub, &id, &Batch { number, parts });
    }
    assert_eq!(dump(&hub, LIVE), before);

    let first = pc.hello().machine_id;
    purge(&mut hub, &first).unwrap();
    // Not only out of sight: nothing of it is left.
    for table in ["entries", "dirs", "volumes", "content", "scans"] {
        let sql = format!("SELECT * FROM {table}");
        assert!(dump(&hub, &sql).is_empty(), "{table}");
    }
    assert!(!dump(&hub, "SELECT * FROM machines")
        .join(" ")
        .contains(&first));
    assert_eq!(
        senders(&hub)
            .unwrap()
            .iter()
            .filter(|s| s.machine_id == first)
            .count(),
        0
    );
    pc.sync(&mut hub, &none());
    assert_eq!(dump(&hub, LIVE), before);
}

#[test]
fn another_version_and_the_hub_itself_are_refused_and_shares_stay_home() {
    let (mut pc, mut hub) = (Machine::new("pc"), Db::open_in_memory().unwrap());
    let mut hello = pc.hello();
    hello.schema += 1;
    assert!(matches!(
        welcome(&hub, &hello).unwrap(),
        Welcome::Refused(_)
    ));
    let own = pc.hello();
    assert!(matches!(
        welcome(&pc.db, &own).unwrap(),
        Welcome::Refused(_)
    ));
    pc.volume = "share:nas/media".into();
    pc.write("a.txt", b"alpha");
    pc.scan(2);
    pc.sync(&mut hub, &none());
    assert!(dump(&hub, ALL).is_empty());
}

// The hub need not have a copy itself: two computers that both send their index are compared.
#[test]
fn copies_on_two_computers_are_found_when_the_hub_has_none() {
    let (mut pc, mut mac) = (Machine::new("pc"), Machine::new("mac"));
    let mut hub = Db::open_in_memory().unwrap();
    let film: Vec<u8> = (0..700_000u32).map(|n| (n % 251) as u8).collect();
    let photo = vec![3; 300_000];
    pc.write("both read.jpg", &photo);
    mac.write("Pictures/read too.jpg", &photo);
    pc.scan(2);
    mac.scan(2);
    // And one of which either has only the name and size.
    pc.write("film.mkv", &film);
    mac.write("Movies/film.mkv", &film);
    pc.scan(1);
    mac.scan(1);
    // As a schedule on each would do it, whoever comes first.
    for _ in 0..2 {
        for m in [&mut pc, &mut mac] {
            m.sync(&mut hub, &none());
            let sizes = wanted(&hub, &m.hello().machine_id).unwrap();
            want(&mut m.db, &sizes).unwrap();
            m.compare();
            m.sync(&mut hub, &none());
        }
    }
    let query = DuplicateQuery {
        limit: 10,
        reference_only: false,
    };
    let found = duplicates(&hub, &query).unwrap();
    let mut seen: Vec<_> = found
        .items
        .iter()
        .map(|i| (i.paths[0].path.ends_with("mkv"), i.confirmed, i.paths.len()))
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, [(false, true, 2), (true, false, 2)], "{found:?}");
}

// The hub keeps each computer's index by itself; the combined one can be made from them again.
#[test]
fn the_combined_index_is_made_from_the_others_and_can_be_made_again() {
    let (mut pc, mut nas) = (Machine::new("pc"), Machine::new("nas"));
    pc.write("a.txt", b"the same");
    nas.write("Media/b.txt", b"the same");
    pc.scan(2);
    nas.scan(2);
    nasdedup_core::volumes::mark(
        &mut nas.db,
        "test:nas",
        nasdedup_core::volumes::Mark::Reference,
        "test",
    )
    .unwrap();
    let (pc_id, nas_id) = (pc.hello().machine_id, nas.hello().machine_id);
    let mut its_own = Db::open_in_memory().unwrap();
    pc.sync(&mut its_own, &none());
    let make = |its_own: &mut Db, nas: &mut Db| {
        let mut all = Db::open_in_memory().unwrap();
        combine(nas, &nas_id, true, &mut all, &|| false).unwrap();
        combine(its_own, &pc_id, false, &mut all, &|| false).unwrap();
        let state = "SELECT d.path, e.name, e.content_hash FROM entries e
                     JOIN dirs d ON d.dir_id = e.dir_id
                     WHERE e.deleted_in_scan IS NULL ORDER BY 1, 2";
        (dump(&all, state), all)
    };
    let (first, all) = make(&mut its_own, &mut nas.db);
    let query = DuplicateQuery {
        limit: 10,
        reference_only: false,
    };
    let found = duplicates(&all, &query).unwrap();
    assert_eq!((found.items.len(), found.items[0].confirmed), (1, true));
    let volumes = nasdedup_core::volumes::list_against(&all, &[]).unwrap();
    let of = |id: &str| volumes.iter().find(|v| v.volume_id == id).unwrap();
    // Only the other computer is named, and the hub's own mark came along.
    assert_eq!(of("test:pc").computer.as_deref(), Some("test:pc"));
    assert!(of("test:nas").computer.is_none() && of("test:nas").reference);
    let others = senders(&all).unwrap();
    assert_eq!((others.len(), others[0].machine_id == pc_id), (1, true));
    drop(all);
    assert_eq!(make(&mut its_own, &mut nas.db).0, first);
}

// The home screen's question: is it on the hub, twice here, on another computer, or nowhere else?
#[test]
fn each_file_of_a_computer_is_in_one_group_by_where_its_copies_are() {
    let mut machines = ["nas", "pc", "mac"].map(Machine::new);
    let files: [(&str, &[(&str, usize)]); 3] = [
        (
            "nas",
            &[
                ("Photos/a.jpg", 1000),
                ("Photos/b.jpg", 1000),
                ("Old/a.jpg", 1000),
            ],
        ),
        (
            "pc",
            &[
                ("Pictures/a.jpg", 1000),
                ("Copy/a.jpg", 1000),
                ("x/two.bin", 2000),
                ("y/deep/two.bin", 2000),
                ("both.bin", 3000),
                ("alone.bin", 4000),
            ],
        ),
        ("mac", &[("both.bin", 3000)]),
    ];
    for (m, (_, files)) in machines.iter_mut().zip(files) {
        for (name, size) in files {
            let letter = if name.contains("b.jpg") { b'b' } else { b'a' };
            m.write(name, &vec![letter; *size]);
        }
        m.scan(2);
    }
    let ids: Vec<String> = machines.iter().map(|m| m.hello().machine_id).collect();
    let mut all = Db::open_in_memory().unwrap();
    for (i, m) in machines.iter_mut().enumerate() {
        combine(&mut m.db, &ids[i], i == 0, &mut all, &|| false).unwrap();
    }
    whereabouts::refresh(&all, true, &|| false).unwrap();
    let known = whereabouts::overview(&all).unwrap();
    assert_eq!(known.own, ids[0]);
    let files_in = |i: usize| {
        let of = known.of(&ids[i]).unwrap();
        Group::ALL.map(|g| of.part(g).tally.files)
    };
    // On the hub, twice, on two drives, on another computer, only here.
    assert_eq!(files_in(0), [0, 1, 0, 0, 1]);
    assert_eq!(files_in(1), [2, 1, 0, 1, 1]);
    assert_eq!(files_in(2), [0, 0, 0, 1, 0]);
    assert_eq!((known.between.files, known.between.alike_bytes), (1, 0));
    let pc = known.of(&ids[1]).unwrap();
    let twice = &pc.part(Group::Twice).found[0];
    let also = twice.also.as_ref().unwrap();
    assert!(twice.path.ends_with("y/deep/two.bin") && also.path.ends_with("x/two.bin"));
    assert!(also.computer.is_none());
    let there = pc.part(Group::OnHub).found[0].also.as_ref().unwrap();
    assert!(there.computer.is_some() && there.path.ends_with("a.jpg"));
    // Every file of a computer, with the copy that stays, for the hub's lists of files.
    let twice = whereabouts::files_of(&all, Some(&ids[1]), Group::Twice, 10).unwrap();
    let twice = twice.unwrap();
    assert_eq!(twice.len(), 1);
    let stays = twice[0].stays.as_ref().unwrap();
    assert!(!stays.kept);
    let folder = whereabouts::Kept::Folder {
        volume_id: stays.folder.volume_id.clone(),
        path: stays.folder.path.clone(),
    };
    whereabouts::set_kept(&all, &[folder], true).unwrap();
    let again = whereabouts::files_of(&all, Some(&ids[1]), Group::Twice, 10).unwrap();
    assert!(again.unwrap()[0].stays.as_ref().unwrap().kept);
    assert!(twice[0].path().ends_with("y/deep/two.bin") && stays.folder.path.ends_with("x"));
    let there = whereabouts::files_of(&all, Some(&ids[1]), Group::OnHub, 10).unwrap();
    let there = there.unwrap();
    assert!(there
        .iter()
        .all(|f| f.stays.as_ref().unwrap().entry_id.is_some()));
    assert_eq!(there.len(), 2);
    let both = whereabouts::files_of(&all, None, Group::Elsewhere, 10).unwrap();
    assert_eq!(both.unwrap().len(), 2);

    // By itself the computer knows of no hub, and says so of nothing.
    let alone = whereabouts::overview(&machines[1].db).unwrap();
    let own = alone.of(&ids[1]).unwrap();
    assert_eq!(Group::ALL.map(|g| own.part(g).tally.files), [0, 2, 0, 0, 2]);
}

// A file that shares its size with an unread one is never said to be the only copy.
#[test]
fn what_was_not_compared_is_not_known() {
    let mut pc = Machine::new("pc");
    pc.write("one.bin", &[1; 5000]);
    pc.write("two.bin", &[2; 5000]);
    pc.write("other.bin", &[3; 6000]);
    pc.scan(1);
    let figures = |pc: &Machine| {
        let known = whereabouts::overview(&pc.db).unwrap();
        let own = known.of(&known.own).unwrap().clone();
        (own.part(Group::Only).tally.files, own.not_known.files)
    };
    assert_eq!(figures(&pc), (1, 2));
    pc.compare();
    assert_eq!(figures(&pc), (3, 0));
}

// What the hub tells a computer: every copy of its files elsewhere, and nothing else. With it the
// computer sorts its files the way the hub would.
#[test]
fn a_computer_learns_where_its_files_are_and_of_no_others() {
    use nasdedup_core::sync::{keep_others, others, others_known};
    let (mut nas, mut pc) = (Machine::new("nas"), Machine::new("pc"));
    nas.write("Photos/a.jpg", &[1; 5000]);
    nas.write("Private/secret.txt", &[2; 777]);
    nas.write("Big/film.mkv", &vec![3; 300_000]);
    pc.write("a.jpg", &[1; 5000]);
    pc.write("film.mkv", &vec![3; 300_000]);
    pc.write("own.txt", &[4; 60]);
    nas.scan(2);
    pc.scan(1);
    let ids = [&nas, &pc].map(|m| m.hello().machine_id);
    let mut hub = Db::open_in_memory().unwrap();
    combine(&mut nas.db, &ids[0], true, &mut hub, &|| false).unwrap();
    combine(&mut pc.db, &ids[1], false, &mut hub, &|| false).unwrap();
    // Both sides sample what the other has some of the same size of.
    want(&mut pc.db, &wanted(&hub, &ids[1]).unwrap()).unwrap();
    want(&mut nas.db, &wanted(&hub, &ids[0]).unwrap()).unwrap();
    pc.compare();
    nas.compare();
    combine(&mut nas.db, &ids[0], true, &mut hub, &|| false).unwrap();
    combine(&mut pc.db, &ids[1], false, &mut hub, &|| false).unwrap();
    let told = others(&hub, &ids[1]).unwrap();
    let paths: Vec<&str> = told.copies.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(told
        .copies
        .iter()
        .all(|c| c.on_hub && !c.path.contains("secret")));

    keep_others(&mut pc.db, &told).unwrap();
    assert_eq!(others_known(&pc.db).unwrap(), told.digest().unwrap());
    whereabouts::refresh(&pc.db, false, &|| false).unwrap();
    let there = whereabouts::files(&pc.db, Group::OnHub, 10).unwrap();
    let names: Vec<(&str, bool)> = there.iter().map(|f| (f.name.as_str(), f.alike)).collect();
    // The small one was read whole, the large one only sampled here.
    assert_eq!(names, [("film.mkv", true), ("a.jpg", false)]);
    let stays = there[1].stays.as_ref().unwrap();
    assert!(stays.entry_id.is_none() && stays.folder.computer.is_some());
    assert!(stays.folder.path.ends_with("Photos") && stays.name == "a.jpg");
    let copies = whereabouts::copies(&pc.db, there[0].entry_id).unwrap();
    assert_eq!(copies.len(), 2);
    assert!(copies[0].also.is_none() && copies[1].on_hub);
    let only = whereabouts::files(&pc.db, Group::Only, 10).unwrap();
    assert_eq!(only.len(), 1);

    // Read in full here too, it is certain.
    let which = Which::Entries(vec![there[0].entry_id]);
    let done = read_in_full(&mut pc.db, &which, &CompareOptions::default(), &Never).unwrap();
    assert_eq!(done.hashed, 1);
    let there = whereabouts::files(&pc.db, Group::OnHub, 10).unwrap();
    assert!(there.iter().all(|f| !f.alike));

    // What is wanted in both places is listed no more, until it is not wanted.
    let films = [whereabouts::Kept::Type("mkv".into())];
    whereabouts::set_kept(&pc.db, &films, true).unwrap();
    assert_eq!(
        whereabouts::files(&pc.db, Group::OnHub, 10).unwrap().len(),
        1
    );
    whereabouts::set_kept(&pc.db, &films, false).unwrap();
    assert_eq!(
        whereabouts::files(&pc.db, Group::OnHub, 10).unwrap().len(),
        2
    );
}

// A cleanup never takes the last copy, and nothing that is not certain.
#[test]
fn a_cleanup_list_names_a_copy_that_stays_for_every_file_that_goes() {
    use nasdedup_core::cleanup::{self, Obstacle};
    let mut pc = Machine::new("pc");
    for name in ["one/x.bin", "two/x.bin", "three/x.bin"] {
        pc.write(name, &[7; 4000]);
    }
    for name in ["one/big.bin", "two/big.bin"] {
        pc.write(name, &vec![8; 400_000]);
    }
    pc.scan(1);
    pc.compare();
    whereabouts::refresh(&pc.db, true, &|| false).unwrap();
    let files = whereabouts::files(&pc.db, Group::Twice, 10).unwrap();
    assert_eq!(files.len(), 3);
    let place = |f: &whereabouts::FileRow| (f.volume_id.to_string(), f.path());
    let all: Vec<_> = files.iter().map(place).collect();
    let list = cleanup::create(&pc.db, "December").unwrap();
    cleanup::pick(&mut pc.db, list, &all, true).unwrap();
    let items = cleanup::items(&pc.db, list).unwrap();
    assert_eq!(items[0].go.as_ref().unwrap_err(), &Obstacle::NotCertain);
    let kept: Vec<&str> = items[1..]
        .iter()
        .map(|i| i.go.as_ref().unwrap().1[0].path.as_str())
        .collect();
    assert_eq!(kept[0], kept[1]);
    // The one that was to stay is picked as well: now none may go.
    let last = (all[0].0.clone(), kept[0].to_string());
    cleanup::pick(&mut pc.db, list, &[last], true).unwrap();
    let items = cleanup::items(&pc.db, list).unwrap();
    let small = items.iter().filter(|i| i.path.ends_with("x.bin"));
    assert!(small.clone().count() == 3);
    for i in small {
        assert_eq!(i.go.as_ref().unwrap_err(), &Obstacle::LastCopy);
    }
    let known = cleanup::lists(&pc.db).unwrap();
    assert_eq!((known[0].name.as_str(), known[0].files), ("December", 4));
    assert!(known[0].bytes > 400_000);
    cleanup::remove(&mut pc.db, list).unwrap();
    assert!(cleanup::lists(&pc.db).unwrap().is_empty());
}

// A page is looked at while a scan adds files, whose sizes were not there a moment before.
#[test]
fn where_the_files_are_can_be_asked_during_a_scan() {
    let mut pc = Machine::new("pc");
    pc.write("a.bin", &[1; 5000]);
    let file = pc._tmp.path().join("pc.db");
    pc.db = Db::open(&file).unwrap();
    pc.scan(2);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let db = Db::open(&file).unwrap();
            let add = "INSERT INTO entries (volume_id, dir_id, name, kind, size, scan_level,
                           first_scan, last_scan)
                       SELECT volume_id, dir_id, 'new ' || ?1, kind, ?1, scan_level, first_scan,
                           last_scan FROM entries WHERE name = 'a.bin'";
            for size in 10_000..200_000 {
                if done.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                db.conn.execute(add, [size]).unwrap();
            }
        });
        let asked = (0..60).map(|_| whereabouts::overview(&pc.db).map(|_| ()));
        let all: Result<Vec<()>, _> = asked.collect();
        // One who only looks on writes nothing, so that the scan never waits for it.
        let looks = Db::open(&file).unwrap().only_what_is_kept();
        assert_eq!(whereabouts::overview(&looks).unwrap(), Default::default());
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        all.unwrap();
    });
}

// Removing a synced file removes it on the hub as well, so none may go, whatever copy stays.
#[test]
fn nothing_in_a_synced_folder_can_be_cleaned_up() {
    use nasdedup_core::cleanup::{self, Obstacle, Pick, Reason};
    let mut pc = Machine::new("pc");
    pc.write("Drive/deep/a.bin", &[1; 5000]);
    pc.write("other/a.bin", &[1; 5000]);
    pc.scan(2);
    let (volume, at): (String, String) = pc
        .db
        .conn
        .query_row(
            "SELECT volume_id, path FROM dirs WHERE path LIKE '%Drive/deep'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let place = (volume.clone(), format!("{at}/a.bin"));
    let above = at.strip_suffix("/deep").unwrap().to_string();
    let list = cleanup::create(&pc.db, "All").unwrap();
    let folder = Pick {
        place: (volume, above.clone()),
        reason: Reason::Junk,
        folder: true,
        ..Pick::default()
    };
    cleanup::pick(&mut pc.db, list, &[place], true).unwrap();
    cleanup::add(&mut pc.db, list, &[folder]).unwrap();
    let items = cleanup::items(&pc.db, list).unwrap();
    assert!(items.iter().all(|i| i.go.is_ok()), "{items:?}");
    let label = "UPDATE dirs SET sync_provider = 'Synology Drive' WHERE path = ?1";
    pc.db.conn.execute(label, [&at]).unwrap();
    for i in cleanup::items(&pc.db, list).unwrap() {
        assert_eq!(i.go.as_ref().unwrap_err(), &Obstacle::Synced, "{i:?}");
        assert!(i.bytes >= 5000);
    }
}

// Another version may stay instead of a copy, junk needs nothing to stay, and what is only small
// files in a folder never becomes the folder.
#[test]
fn a_cleanup_list_takes_versions_and_junk_and_never_more_than_was_meant() {
    use nasdedup_core::cleanup::{self, Obstacle, Pick, Reason};
    use nasdedup_core::junk;
    let mut pc = Machine::new("pc");
    pc.write("music/song.mp3", &[1; 3000]);
    pc.write("music/song.flac", &[2; 9000]);
    pc.write("work/Cargo.toml", b"x");
    pc.write("work/target/debug/a.bin", &[3; 5000]);
    pc.write("work/target/b.txt", &[3; 10]);
    pc.write("work/targets/keep.txt", &[4; 10]);
    pc.write("c/main.c", b"int main;");
    pc.write("c/main.o", &[5; 700]);
    pc.write("c/util.o", &[6; 700]);
    pc.scan(2);
    let list = cleanup::create(&pc.db, "All").unwrap();
    let volume = {
        let mut stmt = pc.db.conn.prepare("SELECT volume_id FROM volumes").unwrap();
        stmt.query_row([], |r| r.get::<_, String>(0)).unwrap()
    };
    let at = |end: &str| {
        let all = cleanup::files_in(&pc.db, &volume, "").unwrap();
        all.into_iter().find(|p| p.1.ends_with(end)).unwrap()
    };
    let (mp3, flac) = (at("song.mp3"), at("song.flac"));
    let report = junk::junk(&pc.db).unwrap();
    let target = report.rows.iter().find(|r| r.path.ends_with("work/target"));
    let target = target.unwrap();
    assert!(target.folder && !target.scattered);
    let objects = report.rows.iter().find(|r| r.path.ends_with("/c")).unwrap();
    assert!(objects.scattered && objects.files == 2);
    let gathered = junk::gathered(&pc.db, objects).unwrap();
    let mut names: Vec<&str> = gathered.iter().map(|p| &p.1[p.1.len() - 6..]).collect();
    names.sort_unstable();
    assert_eq!(names, ["main.o", "util.o"]);
    let folder = Pick {
        place: (volume.clone(), target.path.clone()),
        reason: Reason::Junk,
        folder: true,
        ..Pick::default()
    };
    let song = Pick {
        place: mp3.clone(),
        reason: Reason::Alike,
        stays: Some(flac.clone()),
        folder: false,
    };
    cleanup::add(&mut pc.db, list, &[folder.clone(), song.clone()]).unwrap();
    let items = cleanup::items(&pc.db, list).unwrap();
    let of = |end: &str| items.iter().find(|i| i.path.ends_with(end)).unwrap();
    // The folder is all that is in it, and not the one whose name only begins the same.
    let whole = of("target").go.as_ref().unwrap();
    assert!(of("target").folder && whole.0.size == 5010 && whole.0.mtime_ns.is_some());
    let kept = of("song.mp3").go.as_ref().unwrap();
    assert!(kept.1[0].path.ends_with("song.flac") && kept.1[0].hash != kept.0.hash);

    // Not when the one that stays goes as well, nor when it is gone.
    let back = Pick {
        place: flac.clone(),
        stays: Some(mp3.clone()),
        ..song.clone()
    };
    cleanup::add(&mut pc.db, list, &[back]).unwrap();
    let items = cleanup::items(&pc.db, list).unwrap();
    let songs = items.iter().filter(|i| i.path.contains("song."));
    assert!(songs.clone().count() == 2);
    for i in songs {
        assert_eq!(i.go.as_ref().unwrap_err(), &Obstacle::LastCopy);
    }
    cleanup::pick(&mut pc.db, list, &[flac], false).unwrap();
    let song_file = pc.root.join("music/song.flac");
    std::fs::remove_file(song_file).unwrap();
    pc.scan(2);
    let items = cleanup::items(&pc.db, list).unwrap();
    let left = items.iter().find(|i| i.path.ends_with("song.mp3")).unwrap();
    assert_eq!(left.go.as_ref().unwrap_err(), &Obstacle::NoOther);

    // Only junk goes as a whole folder, and never a whole volume.
    for bad in [
        Pick {
            reason: Reason::Same,
            ..folder.clone()
        },
        Pick {
            place: (volume, String::new()),
            ..folder
        },
    ] {
        assert!(cleanup::add(&mut pc.db, list, &[bad]).is_err());
    }
}

// M7: every copy of something is found by any of its names, on every computer, and in archives.
#[test]
fn a_search_finds_every_copy_and_the_report_names_what_is_on_one_disk_only() {
    use nasdedup_core::{only, search::search};
    let mut pc = Machine::new("pc");
    pc.write("docs/Letter to \u{c9}mile.txt", b"dear friend");
    pc.write("docs/other name.txt", b"dear friend");
    pc.write("mine/only here.bin", &[9; 900]);
    pc.write("mine/100%_sure.txt", b"percent");
    pc.write("app/node_modules/x/only.js", &[1; 77]);
    pc.scan(2);
    let mut nas = Machine::new("nas");
    nas.write("backup/friend.txt", b"dear friend");
    nas.write("same size.bin", &[8; 900]);
    nas.scan(2);
    let mut hub = Db::open_in_memory().unwrap();
    let carried = RefCell::new(Vec::new());
    pc.sync(&mut hub, &carried);
    nas.sync(&mut hub, &carried);

    let found = search(&hub, "letter \u{e9}mile", false, 50).unwrap();
    assert_eq!(found.hits.len(), 1, "{found:?}");
    let mut places: Vec<&str> = found.hits[0]
        .copies
        .iter()
        .map(|c| c.volume_id.as_str())
        .collect();
    places.dedup();
    assert_eq!((found.hits[0].count, places.len()), (3, 2));
    // By its contents, and by its folder; and a sign that means anything means itself.
    let by_hash = search(&hub, found.hits[0].sha256.as_ref().unwrap(), false, 50).unwrap();
    assert_eq!(by_hash.hits[0].copies, found.hits[0].copies);
    assert_eq!(search(&hub, "mine bin", false, 50).unwrap().hits.len(), 1);
    assert_eq!(search(&hub, "100%_", false, 50).unwrap().hits.len(), 1);
    assert_eq!(search(&hub, "1_0%", false, 50).unwrap().hits.len(), 0);
    assert!(search(&hub, "txt", false, 1).unwrap().more);
    assert!(search(&hub, "  ", false, 50).unwrap().hits.is_empty());

    let mut alone = Vec::new();
    only::files(&hub, &mut |f| {
        assert!(f.certain);
        alone.push(f.path.rsplit('/').next().unwrap().to_string());
        Ok(true)
    })
    .unwrap();
    alone.sort_unstable();
    // Nobody backs up what a package manager brings.
    assert_eq!(alone, ["100%_sure.txt", "only here.bin", "same size.bin"]);
    let report = only::only(&hub).unwrap();
    assert_eq!((report.certain.files, report.maybe.files), (3, 0));
}

// Brief, phase 3: on the NAS a file only goes when a copy stays on the NAS; one on a computer is no
// backup of it. The other way round it may.
#[test]
fn a_file_of_the_hub_goes_only_when_a_copy_stays_there() {
    use nasdedup_core::cleanup::{self, Obstacle, Pick, Reason};
    let mut pc = Machine::new("pc");
    pc.write("a.bin", &[1; 500]);
    pc.scan(2);
    let mut nas = Machine::new("nas");
    nas.write("a.bin", &[1; 500]);
    nas.write("worse.bin", &[2; 100]);
    nas.scan(2);
    let mut all = Db::open_in_memory().unwrap();
    let (me, hub) = (
        pc.db.machine_id("test").unwrap(),
        nas.db.machine_id("test").unwrap(),
    );
    nasdedup_core::sync::combine(&mut nas.db, &hub, true, &mut all, &|| false).unwrap();
    nasdedup_core::sync::combine(&mut pc.db, &me, false, &mut all, &|| false).unwrap();
    all.set_meta("viewer_machine", &me).unwrap();
    let list = cleanup::create(&pc.db, "All").unwrap();
    let place = |volume: &str, end: &str| {
        let files = cleanup::files_in(&all, volume, "").unwrap();
        files.into_iter().find(|p| p.1.ends_with(end)).unwrap()
    };
    let (there, here) = (place("test:nas", "a.bin"), place("test:pc", "a.bin"));
    let worse = Pick {
        place: place("test:nas", "worse.bin"),
        reason: Reason::Alike,
        stays: Some(here.clone()),
        folder: false,
    };
    cleanup::pick(&mut pc.db, list, std::slice::from_ref(&there), true).unwrap();
    cleanup::add(&mut pc.db, list, &[worse]).unwrap();
    let go = |pc: &Machine| cleanup::items_among(&pc.db, &[&pc.db, &all], list).unwrap();
    for i in go(&pc) {
        assert_eq!(i.go.as_ref().unwrap_err(), &Obstacle::NotOnHub, "{i:?}");
    }
    cleanup::remove(&mut pc.db, list).unwrap();
    let list = cleanup::create(&pc.db, "All").unwrap();
    cleanup::pick(&mut pc.db, list, &[here], true).unwrap();
    let items = cleanup::items_among(&pc.db, &[&all], list).unwrap();
    let (goes, stay) = &**items[0].go.as_ref().unwrap();
    assert!(goes.also.is_none() && !goes.on_hub && stay[0].on_hub);
}
