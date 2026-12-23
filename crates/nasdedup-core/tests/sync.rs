//! One machine's index in another's (docs/PLAN.md milestone 5), without a network between them.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use nasdedup_core::compare::{compare, CompareOptions};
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
