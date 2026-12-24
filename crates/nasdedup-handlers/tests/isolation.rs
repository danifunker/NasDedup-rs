//! The confined helper, for real: this program starts itself again as one
//! (docs/security.md, "Read-only by construction", layer 3).
//!
//! It has its own `main`, since the test harness would not know the helper's
//! argument. `println!` lines read like the harness's.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use nasdedup_core::helper::{helper_main, probe, Escapes, Launch, Probe, HELPER_ARG};
use nasdedup_core::query::{contents, Contents};
use nasdedup_core::rules::Limits;
use nasdedup_core::{
    run_scan, run_scan_monitored, Db, Registry, Rules, ScanMonitor, ScanOptions, ScanReport,
};

/// Behaves as badly as the first letter of the file says.
struct Bad;

impl Handler for Bad {
    fn id(&self) -> &str {
        "bad"
    }
    fn version(&self) -> u32 {
        1
    }
    fn streams(&self) -> bool {
        true
    }
    fn sniff(&self, head: &[u8], _: &str) -> Confidence {
        if head.starts_with(b"bad:") {
            Confidence::Yes
        } else {
            Confidence::No
        }
    }
    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let mut head = Vec::new();
        (&mut *src).take(9).read_to_end(&mut head)?;
        match &head[..] {
            // Neither reads on, while the scanner still has megabytes to pass.
            b"bad:stall" => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            b"bad:leave" => return Ok(()),
            _ => src.rewind()?,
        }
        let mut text = String::new();
        src.read_to_string(&mut text)?;
        ctx.emit_entry(EntryMeta {
            path: "seen".into(),
            kind: "file",
            ..EntryMeta::default()
        })?;
        match text.trim_start_matches("bad:") {
            "crash" => std::process::abort(),
            "hang" => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            "eat" => {
                let mut eaten: Vec<Vec<u8>> = Vec::new();
                loop {
                    eaten.push(vec![1; 16 << 20]);
                }
            }
            "nonsense" => {
                ctx.emit_entry(EntryMeta {
                    path: "x".into(),
                    kind: "a kind nobody knows",
                    ..EntryMeta::default()
                })?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// What the helper knows: the built-in handlers first, so that they get their own files.
fn registry_of_both() -> Registry {
    nasdedup_handlers::registry(&[]).joined(registry())
}

fn registry() -> Registry {
    let mut all: Vec<Arc<dyn Handler>> = vec![Arc::new(Bad)];
    all.push(Arc::new(Tar));
    Registry::new(all)
}

/// The real tar handler is private to its crate; this one is enough to nest.
struct Tar;

impl Handler for Tar {
    fn id(&self) -> &str {
        "tar"
    }
    fn version(&self) -> u32 {
        1
    }
    fn streams(&self) -> bool {
        true
    }
    fn sniff(&self, head: &[u8], _: &str) -> Confidence {
        match head.get(257..262) {
            Some(b"ustar") => Confidence::Yes,
            _ => Confidence::No,
        }
    }
    fn index(&self, src: &mut dyn ReadSeek, _: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        for entry in tar::Archive::new(src).entries()? {
            let mut entry = entry?;
            let id = ctx.emit_entry(EntryMeta {
                path: String::from_utf8_lossy(&entry.path_bytes()).into_owned(),
                kind: "file",
                size: Some(entry.size()),
                ..EntryMeta::default()
            })?;
            ctx.emit_child_stream(id, &mut entry)?;
        }
        Ok(())
    }
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        b.append_data(&mut h, name, *data).unwrap();
    }
    b.into_inner().unwrap()
}

struct Fixture {
    tmp: tempfile::TempDir,
    db: Db,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["tree", "scratch"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        Fixture {
            tmp,
            db: Db::open_in_memory().unwrap(),
        }
    }

    fn write(&self, name: &str, data: &[u8]) {
        std::fs::write(self.tmp.path().join("tree").join(name), data).unwrap();
    }

    fn options(&self, limits: &str) -> ScanOptions {
        let rules = format!("default_level = 3\n[limits]\n{limits}");
        let tree = self.tmp.path().join("tree");
        let mut opts = ScanOptions::new(tree, Rules::from_toml(&rules).unwrap());
        opts.handlers = registry();
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        opts.helper = Some(launch());
        opts
    }

    fn scan(&mut self, limits: &str) -> ScanReport {
        let opts = self.options(limits);
        run_scan(&mut self.db, &opts).unwrap()
    }

    fn contents(&self, name: &str) -> Contents {
        contents(&self.db, &self.tmp.path().join("tree").join(name)).unwrap()
    }
}

/// The scan's notes on opening archives; it may have others, such as on the volume's ID.
fn about_archives(report: &ScanReport) -> Vec<&String> {
    let notes = report.notes.iter();
    notes.filter(|n| n.starts_with("archives")).collect()
}

fn launch() -> Launch {
    let mut launch = Launch::new(std::env::current_exe().unwrap());
    // Windows can take seconds to end a crashed process when it is busy.
    launch.patience = Duration::from_secs(12);
    launch
}

// A helper that is out to do harm can open, create, run and reach nothing.
fn a_confined_process_cannot_break_out() {
    let tmp = tempfile::tempdir().unwrap();
    let secret = tmp.path().join("secret.txt");
    std::fs::write(&secret, b"mine").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let text = |p: &Path| p.to_str().unwrap().to_string();
    let run = if cfg!(windows) {
        r"C:\Windows\System32\hostname.exe"
    } else if cfg!(target_os = "macos") {
        "/usr/bin/true"
    } else {
        "/bin/true"
    };
    let everyones = if cfg!(windows) {
        r"C:\Windows\win.ini"
    } else {
        "/etc/passwd"
    };
    let attempt = Probe {
        // One only this user may read, and one that every user may.
        read: vec![text(&secret), everyones.into()],
        write: text(&tmp.path().join("new.txt")),
        run: run.into(),
        connect: listener.local_addr().unwrap().to_string(),
    };
    // Each of these works from here, so a refusal below is the confinement's doing.
    assert!(attempt.read.iter().all(|f| std::fs::read(f).is_ok()));
    assert!(std::process::Command::new(&attempt.run)
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok());
    assert!(std::net::TcpStream::connect(&attempt.connect).is_ok());

    let limits = Limits {
        memory_bytes: 512 << 20,
        ..Limits::default()
    };
    let (escapes, missing) = probe(&launch(), &limits, attempt).unwrap();
    println!("    escapes {escapes:?}, missing layers {missing:?}");
    // scripts/without-seccomp.py sets this: a kernel like Synology's. The network is then kept
    // from it by the container, not by us (docs/security.md).
    let no_filter = std::env::var_os("NASDEDUP_NO_SECCOMP").is_some();
    assert_eq!(no_filter, missing.iter().any(|m| m.contains("seccomp")));
    let expected = Escapes {
        connect: no_filter,
        ..Escapes::default()
    };
    assert_eq!(escapes, expected);
    assert!(!tmp.path().join("new.txt").exists());
}

// It still does its work: the same listings as without it, nested archives included.
fn archives_are_listed_through_the_helper() {
    // Larger than what stays in memory, so that a temporary file is used at each depth.
    let filler = vec![b'x'; 3 << 20];
    let inner = tar_of(&[("deep.txt", b"deep"), ("fill", &filler)]);
    let middle = tar_of(&[("inner.tar", &inner), ("m.txt", b"m")]);
    let mut listings = Vec::new();
    for confined in [true, false] {
        let mut fx = Fixture::new();
        fx.write("a.tar", &tar_of(&[("mid.tar", &middle), ("top.txt", b"t")]));
        fx.write("copy.tar", &middle);
        fx.write("plain.dat", b"not an archive");
        let mut opts = fx.options("");
        if !confined {
            opts.helper = None;
        }
        let report = run_scan(&mut fx.db, &opts).unwrap();
        assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
        // Root without the right to change its account says so, and still reads them.
        let closed = |n: &&String| n.contains("not opened");
        assert!(
            !about_archives(&report).iter().any(closed),
            "{:?}",
            report.notes
        );
        let shown = |name| serde_json::to_string(&fx.contents(name)).unwrap();
        listings.push((shown("a.tar"), shown("copy.tar")));
        assert_eq!(fx.contents("a.tar").members.len(), 6);
        assert_eq!(fx.scan("").counts.containers, 0, "nothing is listed twice");
    }
    assert!(listings[0] == listings[1], "both ways list the same");
}

// Whatever a handler does, it costs that one file a note, and the scan goes on.
fn a_crash_a_hang_and_greed_cost_one_file_each() {
    let mut fx = Fixture::new();
    let good = tar_of(&[("a.txt", b"alpha")]);
    for name in ["0good", "5good", "9good"] {
        // Different content each time, so each is really opened.
        fx.write(name, &[&good[..], name.as_bytes()].concat());
    }
    for bad in ["crash", "hang", "eat", "nonsense"] {
        fx.write(bad, format!("bad:{bad}").as_bytes());
    }
    for bad in ["stall", "leave"] {
        let filler = vec![b'x'; 8 << 20];
        fx.write(bad, &[format!("bad:{bad}").as_bytes(), &filler].concat());
    }
    let started = Instant::now();
    let report = fx.scan("memory_bytes = 268435456\n");
    assert!(report.completed);
    assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
    assert_eq!(report.counts.containers_incomplete, 5);
    assert_eq!(
        report.counts.hashed_files, 9,
        "every file is hashed to its end"
    );
    assert!(started.elapsed() < Duration::from_secs(60));
    for name in ["0good", "5good", "9good"] {
        assert_eq!(fx.contents(name).members[0].path, "a.txt");
    }
    let note = |name| fx.contents(name).note.unwrap();
    assert!(note("crash").contains("crashed"), "{}", note("crash"));
    assert!(note("hang").contains("hung"), "{}", note("hang"));
    assert!(note("stall").contains("hung"), "{}", note("stall"));
    assert!(fx.contents("leave").complete);
    assert!(note("eat").contains("memory"), "{}", note("eat"));
    assert!(
        note("nonsense").contains("protocol"),
        "{}",
        note("nonsense")
    );
    // None is tried again until its handler changes.
    let again = Instant::now();
    assert_eq!(fx.scan("memory_bytes = 268435456\n").counts.containers, 0);
    assert!(again.elapsed() < Duration::from_secs(3));
}

// The limits hold across the process boundary.
fn limits_reach_into_the_helper() {
    let mut fx = Fixture::new();
    let inner = tar_of(&[("big.bin", &vec![b'x'; 3 << 20])]);
    fx.write("a.tar", &tar_of(&[("in.tar", &inner)]));
    fx.scan("scratch_bytes = 1000000\n");
    let note = fx.contents("a.tar").members[0].note.clone();
    assert!(note.unwrap().contains("scratch"));

    let mut fx = Fixture::new();
    fx.write("a.tar", &tar_of(&[("big.bin", &vec![b'x'; 3 << 20])]));
    fx.write("b.tar", &tar_of(&[("big.bin", &vec![b'y'; 3 << 20])]));
    let mut opts = fx.options("scan_bytes = 5000000\n");
    opts.threads = 1;
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!(
        report.counts.containers_incomplete, 1,
        "the scan's budget is shared"
    );
}

/// One small archive of each kind the built-in handlers read, that hold an archive where they can.
fn one_of_each() -> Vec<(&'static str, Vec<u8>)> {
    let tar = tar_of(&[("a.txt", b"alpha")]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bz.write_all(&tar).unwrap();
    let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 1);
    xz.write_all(&tar).unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflate = zip::write::SimpleFileOptions::default();
    zip.start_file("in.tar", deflate).unwrap();
    zip.write_all(&tar).unwrap();
    let mut seven = sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    let entry = sevenz_rust2::ArchiveEntry::new_file("in.tar");
    seven.push_archive_entry(entry, Some(&tar[..])).unwrap();
    let mut cab = cab::CabinetBuilder::new();
    cab.add_folder(cab::CompressionType::MsZip)
        .add_file("in.tar");
    let mut cab = cab.build(std::io::Cursor::new(Vec::new())).unwrap();
    let mut file = cab.next_file().unwrap().unwrap();
    file.write_all(&tar).unwrap();
    // A stored member of nine bytes, then the end mark.
    let mut lha = b"-lh0-\x09\0\0\0\x09\0\0\0\0\0\0\0\x20\0\x05a.txt\x3D\xBB".to_vec();
    let sum = lha.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    lha.splice(0..0, [lha.len() as u8, sum]);
    lha.extend(b"123456789\0");
    vec![
        ("x.tar.gz", gz.finish().unwrap()),
        ("x.tar.bz2", bz.finish().unwrap()),
        ("x.tar.xz", xz.finish().unwrap()),
        ("x.tar.zst", zstd::encode_all(&tar[..], 1).unwrap()),
        ("x.zip", zip.finish().unwrap().into_inner()),
        ("x.7z", seven.finish().unwrap().into_inner()),
        ("x.cab", cab.finish().unwrap().into_inner()),
        ("x.lha", lha),
        ("x.tar", tar),
    ]
}

// The libraries behind the real handlers must get by with what a confined process may do: one
// that opens a file, starts a thread or loads a library would fail here and nowhere else.
fn the_built_in_handlers_work_confined() {
    let mut fx = Fixture::new();
    let all = one_of_each();
    for (name, data) in &all {
        fx.write(name, data);
    }
    let mut opts = fx.options("");
    opts.handlers = nasdedup_handlers::registry(&[]);
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
    for (name, _) in &all {
        let c = fx.contents(name);
        let last = c.members.last().unwrap();
        assert!(c.complete, "{name}: {:?}", c.note);
        assert!(last.path.ends_with("a.txt"), "{name}: {:?}", c.members);
        assert!(last.sha256.is_some(), "{name}: {:?}", last.note);
    }
}

/// Made by other programs; see `tests/data/README.md`.
fn data(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}.gz", env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    let packed = std::fs::File::open(path).unwrap();
    let mut packed = flate2::read::GzDecoder::new(packed);
    packed.read_to_end(&mut out).unwrap();
    out
}

// The larger readers bring libraries of their own, which must do without files and threads too.
fn the_readers_of_disks_and_rar_work_confined() {
    let mut fx = Fixture::new();
    let all = [
        "solid4.rar",
        "solid5.rar",
        "disk.qcow2",
        "win250.iso",
        "hybrid.iso",
    ];
    for name in all {
        fx.write(name, &data(name));
    }
    for name in [
        "song.mp3",
        "song.flac",
        "song.m4a",
        "song.ogg",
        "text.pdf",
        "text.doc",
        "text.docx",
        "film.mkv",
        "film.mp4",
        "film-dvd.iso",
        "photo.jpg",
        "photo.heic",
        "photo.png",
        "photo.webp",
    ] {
        fx.write(name, &data(name));
    }
    let mut opts = fx.options("");
    opts.handlers = nasdedup_handlers::registry(&[]);
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
    let looks = "SELECT COUNT(*) FROM looks WHERE LENGTH(print) > 0";
    let looks: i64 = fx.db.conn.query_row(looks, [], |r| r.get(0)).unwrap();
    assert_eq!(
        looks, 14,
        "songs were not listened to, or documents not read"
    );
    for name in all {
        let c = fx.contents(name);
        assert!(c.complete, "{name}: {:?}", c.note);
        let numbers = c.members.iter().find(|m| m.path.ends_with("numbers.txt"));
        let numbers = numbers.unwrap_or_else(|| panic!("{name}: {:?}", c.members));
        assert!(numbers.sha256.is_some(), "{name}: {:?}", numbers.note);
    }
}

struct StopSoon(Instant);

impl ScanMonitor for StopSoon {
    fn cancelled(&self) -> bool {
        self.0.elapsed() > Duration::from_millis(1500)
    }
}

// A cancel does not wait for a handler, and leaves nothing half done.
fn a_cancel_ends_a_helper_at_once() {
    let mut fx = Fixture::new();
    fx.write("hang", b"bad:hang");
    let mut opts = fx.options("");
    opts.helper.as_mut().unwrap().patience = Duration::from_secs(60);
    let started = Instant::now();
    let report = run_scan_monitored(&mut fx.db, &opts, &StopSoon(started)).unwrap();
    assert_eq!(report.status, "interrupted");
    assert!(started.elapsed() < Duration::from_secs(10));
    let stored = "SELECT COUNT(*) FROM containers";
    let n: i64 = fx.db.conn.query_row(stored, [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

// Without a helper nothing is opened, the scan says so, and the next one with a helper does it.
fn without_a_helper_archives_stay_closed() {
    let mut fx = Fixture::new();
    fx.write("a.tar", &tar_of(&[("a.txt", b"alpha")]));
    let mut opts = fx.options("");
    opts.helper = Some(Launch::new(PathBuf::from("/no/such/program")));
    let report = run_scan(&mut fx.db, &opts).unwrap();
    assert!(report.completed);
    assert_eq!(
        (report.counts.containers, report.counts.hashed_files),
        (0, 1)
    );
    assert!(about_archives(&report)[0].contains("archives were not opened"));
    assert_eq!(fx.scan("").counts.containers, 1);
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some(HELPER_ARG) {
        // Both sets: the test picks which one the scan knows.
        helper_main(registry_of_both());
    }
    let tests: &[(&str, fn())] = &[
        (
            "a_confined_process_cannot_break_out",
            a_confined_process_cannot_break_out,
        ),
        (
            "archives_are_listed_through_the_helper",
            archives_are_listed_through_the_helper,
        ),
        (
            "a_crash_a_hang_and_greed_cost_one_file_each",
            a_crash_a_hang_and_greed_cost_one_file_each,
        ),
        (
            "the_built_in_handlers_work_confined",
            the_built_in_handlers_work_confined,
        ),
        (
            "the_readers_of_disks_and_rar_work_confined",
            the_readers_of_disks_and_rar_work_confined,
        ),
        ("limits_reach_into_the_helper", limits_reach_into_the_helper),
        (
            "a_cancel_ends_a_helper_at_once",
            a_cancel_ends_a_helper_at_once,
        ),
        (
            "without_a_helper_archives_stay_closed",
            without_a_helper_archives_stay_closed,
        ),
    ];
    println!("\nrunning {} tests", tests.len());
    let failed = AtomicBool::new(false);
    let passed = std::sync::atomic::AtomicU32::new(0);
    std::thread::scope(|s| {
        for (name, test) in tests {
            let (failed, passed) = (&failed, &passed);
            s.spawn(move || {
                let ok = std::panic::catch_unwind(test).is_ok();
                println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
                if ok {
                    passed.fetch_add(1, Ordering::SeqCst);
                } else {
                    failed.store(true, Ordering::SeqCst);
                }
            });
        }
    });
    let (failed, passed) = (failed.into_inner(), passed.into_inner());
    let result = if failed { "FAILED" } else { "ok" };
    let lost = tests.len() as u32 - passed;
    println!("\ntest result: {result}. {passed} passed; {lost} failed; 0 ignored\n");
    let _ = std::io::stdout().flush();
    std::process::exit(failed as i32);
}
