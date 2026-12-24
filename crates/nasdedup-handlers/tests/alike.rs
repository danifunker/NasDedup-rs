//! Songs and documents that are the same work in other files (docs/PLAN.md milestone 7), and how
//! what is known of them comes to a hub.
#![cfg(all(
    feature = "music",
    feature = "documents",
    feature = "videos",
    feature = "photos"
))]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use nasdedup_core::songs::Relation;
use nasdedup_core::sorting::Media;
use nasdedup_core::{
    alike, documents, junk, photos, run_scan, songs, sync, videos, Db, Rules, ScanOptions,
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
        // They are no archives, in no figure about these.
        assert_eq!(self.scan_with_discs(), 0);
    }

    /// Returns how many containers were opened.
    fn scan_with_discs(&mut self) -> u64 {
        let mut opts = ScanOptions::new(&self.root, Rules::builtin());
        opts.handlers = nasdedup_handlers::registry(&[]);
        opts.scratch_dir = Some(self.tmp.path().join("scratch"));
        let report = run_scan(&mut self.db, &opts).unwrap();
        assert_eq!(report.counts.errors, 0, "{:?}", report.errors);
        alike::refresh(&self.db, true, &|| false).unwrap();
        report.counts.containers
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
        (folder.media, folder.files, folder.songs, folder.worse),
        (Media::Videos, 2, 1, 1)
    );
}

/// First sector of the DVD's title set, its sectors, and those of the first title.
const DVD: (usize, usize, usize) = (24, 3351, 1676);

// M7: an extracted film is found on the DVD and the Blu-ray disc it may be from, by the disc's own
// tables, with the disc's languages; a disc is never an extra copy, and stays an archive with files.
#[test]
fn an_extracted_film_is_found_on_its_disc() {
    let mut fx = Fixture::new();
    fx.write("discs/Film DVD.iso", &data("film-dvd.iso"));
    fx.write("discs/Film BD.iso", &data("film-bd.iso"));
    fx.write("films/extracted.mkv", &data("film.mkv"));
    assert_eq!(fx.scan_with_discs(), 2);
    let report = videos::videos(&fx.db).unwrap();
    // Two titles and one, and the file.
    assert_eq!((report.files, report.films), (4, 1), "{report:?}");
    let versions = &report.rows[0].versions;
    let mut files: Vec<String> = versions.iter().map(|v| name(&v.file.shown())).collect();
    files.sort();
    let want = [
        "Film BD.iso (title 1)",
        "Film DVD.iso (title 1)",
        "extracted.mkv",
    ];
    assert_eq!(files, want);
    assert_eq!(report.rows[0].title, "extracted");
    let of = |end: &str| {
        versions
            .iter()
            .find(|v| v.file.path.ends_with(end))
            .unwrap()
    };
    let dvd = &of("DVD.iso").facts;
    assert_eq!(
        (dvd.container.as_str(), dvd.codec.as_str()),
        ("DVD", "MPEG-2")
    );
    // The first title has one of the set's two sound tracks.
    assert_eq!(
        (dvd.languages(), dvd.subtitles.len()),
        (vec!["eng".into()], 1)
    );
    assert!((190_000..192_000).contains(&dvd.duration_ms) && dvd.fps > 29.9);
    let bd = &of("BD.iso").facts;
    assert_eq!(
        (bd.container.as_str(), bd.codec.as_str()),
        ("Blu-ray", "H.264")
    );
    assert_eq!(
        (bd.width, bd.height, bd.languages()),
        (64, 48, vec!["eng".into()])
    );
    assert!((190_000..192_000).contains(&bd.duration_ms));
    assert!(versions.iter().all(|v| !v.extra || v.file.title == 0));
    // What it takes on the disc, not the disc.
    let dvd_bytes = of("DVD.iso").file.bytes;
    assert!((1 << 20..data("film-dvd.iso").len() as u64 / 2).contains(&dvd_bytes));

    // A second scan opens nothing, and the disc's own files are listed as before.
    assert_eq!(fx.scan_with_discs(), 0);
    let sql = "SELECT COUNT(*) FROM members WHERE path LIKE 'VIDEO_TS/%.VOB'";
    let vobs: i64 = fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert_eq!(vobs, 2);
}

// M7: a DVD that lies in a folder is one film, not the pieces it is cut into.
#[test]
fn a_dvds_files_in_a_folder_are_one_film() {
    let mut fx = Fixture::new();
    let disc = data("film-dvd.iso");
    let (start, _, first) = DVD;
    let film = &disc[start * 2048..(start + first) * 2048];
    let (one, two) = film.split_at(700 * 2048);
    fx.write("rip/VIDEO_TS/VTS_01_1.VOB", one);
    fx.write("rip/VIDEO_TS/VTS_01_2.VOB", two);
    fx.write("films/extracted.mkv", &data("film.mkv"));
    fx.scan();
    let report = videos::videos(&fx.db).unwrap();
    assert_eq!((report.files, report.films), (2, 1), "{report:?}");
    let rip = report.rows[0].versions.iter().find(|v| v.file.title > 0);
    let rip = rip.unwrap();
    assert_eq!((rip.file.bytes, rip.extra), (film.len() as u64, false));
    assert!((190_000..192_500).contains(&rip.facts.duration_ms));
}

// M7: a disc that is still encrypted is listed, and says why its films are not compared.
#[test]
fn an_encrypted_disc_says_so() {
    let mut fx = Fixture::new();
    let mut disc = data("film-dvd.iso");
    let (start, sectors, _) = DVD;
    for sector in disc[start * 2048..(start + sectors) * 2048].chunks_exact_mut(2048) {
        // Every packet of video has a mark behind its head.
        if sector[14..18] == [0, 0, 1, 0xE0] {
            sector[20] |= 0x10;
            sector[200..].fill(0xA5);
        }
    }
    fx.write("discs/locked.iso", &disc);
    assert_eq!(fx.scan_with_discs(), 1);
    assert_eq!(videos::videos(&fx.db).unwrap().files, 0);
    let sql = "SELECT note FROM containers";
    let note: Option<String> = fx.db.conn.query_row(sql, [], |r| r.get(0)).unwrap();
    assert!(note.unwrap().contains("encrypted"));
}

// M7: one picture as JPEG, HEIC, PNG and WebP, and sent small, is one, also when the JPEG lies on its
// side; the edited one and the next shot are other pictures.
#[test]
fn a_picture_is_known_in_every_format_and_the_next_shot_is_another() {
    let mut fx = Fixture::new();
    let all = [
        "photo.jpg",
        "photo.heic",
        "photo.png",
        "photo.webp",
        "photo-sent.jpg",
        "photo-edited.jpg",
        "photo-next.jpg",
    ];
    for file in all {
        fx.write(&format!("pictures/{file}"), &data(file));
    }
    fx.scan();
    let report = photos::photos(&fx.db).unwrap();
    assert_eq!((report.files, report.pictures), (7, 1), "{report:#?}");
    let versions = &report.rows[0].versions;
    let best = &versions[0];
    assert_eq!(name(&best.file.path), "photo.jpg");
    assert_eq!((best.facts.width, best.facts.height), (800, 600));
    assert_eq!(best.facts.camera.as_deref(), Some("Example One"));
    assert_eq!(best.facts.taken_at().unwrap(), "2022-02-15 14:07");
    assert!(best.facts.place && best.facts.edited_with.is_none());
    assert!((80..90).contains(&best.facts.quality.unwrap()));
    let mut names: Vec<String> = versions.iter().map(|v| name(&v.file.path)).collect();
    names.sort();
    let mut want = all[..5].to_vec();
    want.sort();
    assert_eq!(names, want);
    assert!(versions[1..].iter().all(|v| v.extra), "{versions:#?}");
    let kin: Vec<_> = report.related.iter().map(|r| r.kin).collect();
    assert!(kin.contains(&photos::Kin::Edited) && kin.contains(&photos::Kin::NextShot));
    assert!(!kin.contains(&photos::Kin::Unsure), "{:#?}", report.related);
    assert_eq!(report.folders[0].media, Media::Photos);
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
