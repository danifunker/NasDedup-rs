//! Songs and documents that are the same work in other files (docs/PLAN.md milestone 7), and how
//! what is known of them comes to a hub.
#![cfg(all(feature = "music", feature = "documents", feature = "videos"))]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use nasdedup_core::songs::Relation;
use nasdedup_core::{
    alike, documents, junk, run_scan, songs, sync, videos, Db, Rules, ScanOptions,
};

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    db: Db,
}

fn data(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}.gz", env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    let packed = fs::File::open(path).unwrap();
    let mut packed = flate2::read::GzDecoder::new(packed);
    packed.read_to_end(&mut out).unwrap();
    out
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

    fn write(&self, name: &str, data: &[u8]) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn scan(&mut self) {
        let mut opts = ScanOptions::new(&self.root, Rules::builtin());
        opts.handlers = nasdedup_handlers::registry(&[]);
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        let report = run_scan(&mut self.db, &opts).unwrap();
        assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
        // They are no archives, in no figure about these.
        assert_eq!(report.counts.containers, 0);
        alike::refresh(&self.db, true, &|| false).unwrap();
    }
}

fn name(path: &str) -> String {
    path.rsplit('/').next().unwrap().to_string()
}

const SONGS: [&str; 6] = [
    "song.flac",
    "song.mp3",
    "song.m4a",
    "song.ogg",
    "song.opus",
    "retagged.mp3",
];

// M7: one song in five formats, one of them with other tags, is found as one; the best is the one
// without loss. A folder is compared with all that is outside it.
#[test]
fn a_song_is_known_in_every_format_and_with_other_tags() {
    let mut fx = Fixture::new();
    for song in SONGS {
        let folder = if song == "song.flac" { "music" } else { "misc" };
        fx.write(&format!("{folder}/{song}"), &data(song));
    }
    fx.write("misc/copy.ogg", &data("song.ogg"));
    fx.scan();
    let report = songs::songs(&fx.db).unwrap();
    assert_eq!((report.files, report.songs), (7, 1));
    let song = &report.rows[0];
    assert_eq!(
        (song.title.as_str(), song.artist.as_str()),
        ("Fixture", "Nobody")
    );
    let versions = song.versions.iter().map(|v| (name(&v.file.path), v));
    let versions: BTreeMap<_, _> = versions.collect();
    let relation = |name: &str| versions[name].relation;
    assert_eq!(relation("song.flac"), Relation::Best);
    assert_eq!(relation("song.m4a"), Relation::SameRecording);
    let mp3s = [relation("song.mp3"), relation("retagged.mp3")];
    assert!(mp3s.contains(&Relation::SameSound), "{mp3s:?}");
    // It cannot be decoded yet, so only its title speaks for it.
    assert_eq!(relation("song.opus"), Relation::SameTitle);
    let mp3 = &versions["song.mp3"].facts;
    assert_eq!(
        (mp3.codec.as_str(), mp3.kbps, mp3.track),
        ("MP3", 24, Some(3))
    );
    assert!((23_000..25_000).contains(&mp3.duration_ms));
    assert!(versions["song.flac"].facts.lossless);

    let misc = report.folders.iter().find(|f| f.path.ends_with("misc"));
    let misc = misc.unwrap();
    assert_eq!((misc.files, misc.songs, misc.covered), (6, 1, 1));
    let music = report.folders.iter().find(|f| f.path.ends_with("music"));
    assert_eq!(music.unwrap().worse, 1);
}

// M7: songs that were hashed before anything here listened to them are found by the next scan.
#[test]
fn songs_known_from_before_an_update_are_listened_to() {
    let mut fx = Fixture::new();
    fx.write("a.flac", &data("song.flac"));
    fx.write("b.mp3", &data("song.mp3"));
    let mut opts = ScanOptions::new(&fx.root, Rules::builtin());
    run_scan(&mut fx.db, &opts).unwrap();
    alike::refresh(&fx.db, true, &|| false).unwrap();
    assert_eq!(songs::songs(&fx.db).unwrap().files, 0);
    opts.handlers = nasdedup_handlers::registry(&[]);
    let again = run_scan(&mut fx.db, &opts).unwrap();
    assert_eq!((again.counts.unchanged, again.counts.hashed_files), (2, 0));
    // Nothing is new to the scan, and yet there is something to work out.
    alike::refresh(&fx.db, false, &|| false).unwrap();
    let report = songs::songs(&fx.db).unwrap();
    assert_eq!((report.files, report.songs), (2, 1));
}

// M7: the user's word counts more than what is heard, and goes with the index to the hub.
#[test]
fn what_the_user_says_about_two_songs_counts() {
    let mut fx = Fixture::new();
    fx.write("a.flac", &data("song.flac"));
    fx.write("b.mp3", &data("song.mp3"));
    fx.scan();
    let sql = "SELECT LOWER(HEX(content_hash)) FROM looks ORDER BY 1";
    let keys: Vec<String> = {
        let mut stmt = fx.db.conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let count = |db: &Db| {
        alike::refresh(db, false, &|| false).unwrap();
        songs::songs(db).unwrap().songs
    };
    assert_eq!(count(&fx.db), 1);
    songs::answer(&fx.db, &keys[1], &keys[0], Some(false)).unwrap();
    assert_eq!(count(&fx.db), 0);
    let mut other = Db::open_in_memory().unwrap();
    songs::copy_answers(&fx.db, &mut other).unwrap();
    let rows = "SELECT COUNT(*) FROM song_answers";
    let copied: i64 = other.conn.query_row(rows, [], |r| r.get(0)).unwrap();
    assert_eq!(copied, 1);
    songs::answer(&fx.db, &keys[0], &keys[1], None).unwrap();
    assert_eq!(count(&fx.db), 1);
    assert!(songs::answer(&fx.db, "xyz", &keys[0], Some(true)).is_err());
}

// M7: one film as Matroska and as MP4, of another size and codec, is one; the smaller one is no extra
// copy, since it has another language.
#[test]
fn a_film_is_known_in_another_size_codec_and_language() {
    let mut fx = Fixture::new();
    fx.write("films/a.mkv", &data("film.mkv"));
    fx.write("new/b.mp4", &data("film.mp4"));
    fx.write("new/again.mp4", &data("film.mp4"));
    fx.scan();
    let report = videos::videos(&fx.db).unwrap();
    assert_eq!((report.files, report.films), (3, 1));
    let versions = &report.rows[0].versions;
    let facts = &versions[0].facts;
    assert_eq!(
        (facts.width, facts.height, facts.codec.as_str()),
        (64, 48, "H.264")
    );
    assert_eq!(
        (facts.languages(), facts.sounds[0].codec.as_str()),
        (vec!["eng".into()], "AAC")
    );
    assert!((190_000..192_000).contains(&facts.duration_ms) && (11.0..13.0).contains(&facts.fps));
    let second = &versions[1].facts;
    assert_eq!(
        (second.codec.as_str(), second.languages()),
        ("HEVC", vec!["ita".into()])
    );
    let extra: Vec<bool> = versions.iter().map(|v| v.extra).collect();
    assert_eq!(extra, [false, false, true]);
    let folder = &report
        .folders
        .iter()
        .find(|f| f.path.ends_with("new"))
        .unwrap();
    assert_eq!(
        (folder.video, folder.files, folder.songs, folder.worse),
        (true, 2, 1, 1)
    );
}

// M7: the same text in eight formats is one family with the same words in nearly all, and another
// text is none of it.
#[test]
fn a_document_is_known_in_every_format() {
    let mut fx = Fixture::new();
    let texts = [
        "text.doc",
        "text.docx",
        "text.epub",
        "text.html",
        "text.odt",
        "text.pdf",
        "text.rtf",
        "text.txt",
    ];
    for file in texts.iter().chain(&["sheet.xls", "sheet.xlsx"]) {
        fx.write(file, &data(file));
    }
    fx.write(
        "other.md",
        "Quite another text about something else. "
            .repeat(20)
            .as_bytes(),
    );
    fx.scan();
    let report = documents::documents(&fx.db).unwrap();
    assert_eq!(
        (report.files, report.without_text, report.families),
        (11, 0, 2)
    );
    let family = &report.rows[0].drafts;
    let mut found: Vec<_> = family.iter().map(|d| name(&d.file.path)).collect();
    found.sort();
    assert_eq!(found, texts);
    let same = family.iter().filter(|d| d.same_text).count();
    // The e-book has a heading of its own.
    assert!(same == 7 || same == 1, "{family:?}");
    assert!(family.iter().all(|d| d.percent >= 90));
    assert!(family
        .iter()
        .any(|d| d.facts.title.as_deref() == Some("Alice")));
    assert_eq!(report.rows[1].drafts.len(), 2);
}

// M7: what is known of a file goes to the hub with the index, and is worked out there for all.
#[test]
fn songs_of_two_computers_are_compared_on_the_hub() {
    let (mut one, mut two) = (Fixture::new(), Fixture::new());
    one.write("a/song.flac", &data("song.flac"));
    two.write("b/song.mp3", &data("song.mp3"));
    one.scan();
    two.scan();
    let mut all = Db::open_in_memory().unwrap();
    for (n, fx) in [&mut one, &mut two].into_iter().enumerate() {
        // Both are on the disk of this computer, which would be taken for a drive that moved.
        for table in ["volumes", "entries", "dirs", "scans", "space"] {
            let sql = format!("UPDATE {table} SET volume_id = 'test:{n}'");
            fx.db.conn.execute(&sql, []).unwrap();
        }
        let machine: String = {
            let sql = "SELECT machine_id FROM machines";
            fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        sync::combine(&mut fx.db, &machine, false, &mut all, &|| false).unwrap();
    }
    alike::refresh(&all, false, &|| false).unwrap();
    let report = songs::songs(&all).unwrap();
    assert_eq!((report.files, report.songs), (2, 1));
    assert_eq!(report.rows[0].versions.len(), 2);
}

// M7: what may be tidied up is listed once, with what gives it away.
#[test]
fn build_output_and_old_logs_are_listed_for_cleaning_up() {
    let mut fx = Fixture::new();
    fx.write("app/Cargo.toml", b"[package]");
    fx.write("app/target/debug/app.pdb", &[1; 5000]);
    fx.write("app/target/debug/deep/x.o", &[1; 700]);
    fx.write("holiday/target/me.jpg", &[2; 900]);
    fx.write("run.log", &vec![b'x'; 11 << 20]);
    fx.write("short.log", b"x");
    fx.write("a/Thumbs.db", &[3; 100]);
    fx.write("b/Thumbs.db", &[4; 100]);
    fx.scan();
    let report = junk::junk(&fx.db).unwrap();
    let rows: Vec<_> = report
        .rows
        .iter()
        .map(|r| (r.kind, name(&r.path), r.files, r.bytes))
        .collect();
    use junk::JunkKind::*;
    let want = [
        (LargeText, "run.log".to_string(), 1, 11 << 20),
        (Build, "target".to_string(), 2, 5700),
        (Crumbs, String::new(), 2, 200),
    ];
    assert_eq!(rows, want);
    assert!(report.rows[1].why.contains("Cargo.toml"));
    assert_eq!(report.bytes(), (11 << 20) + 5900);
}
