//! Drives the real `nasdedup` binary: the JSON envelope, the exit codes, and a
//! delta scan end to end through a database file on disk.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn nasdedup(db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nasdedup"))
        .arg("--db")
        .arg(db)
        .args(args)
        .env_remove("NASDEDUP_DB")
        .output()
        .expect("nasdedup runs")
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn scan_reports_a_delta_as_json_and_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), b"alpha").unwrap();
    fs::write(tree.join("sub/b.txt"), b"bravo").unwrap();
    let db = tmp.path().join("agent.db");
    let path = tree.to_str().unwrap();

    let first = nasdedup(
        &db,
        &["scan", "--path", path, "--level", "2", "--format", "json"],
    );
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let v = json(&first);
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["status"]["error"], false);
    assert_eq!(v["status"]["code"], 0);
    assert_eq!(v["result"]["completed"], true);
    assert_eq!(v["result"]["counts"]["new"], 2);
    assert_eq!(v["result"]["counts"]["hashed_files"], 2);

    fs::write(tree.join("a.txt"), b"alpha, edited").unwrap();
    fs::rename(tree.join("sub/b.txt"), tree.join("sub/b2.txt")).unwrap();
    let second = json(&nasdedup(
        &db,
        &["scan", "--path", path, "--level", "2", "--format", "json"],
    ));
    let counts = &second["result"]["counts"];
    assert_eq!(counts["hashed_files"], 1, "only the edited file is read");
    assert_eq!(counts["changed"], 1);
    assert_eq!(counts["renamed"], 1);

    let scans = json(&nasdedup(&db, &["show", "scans", "--format", "json"]));
    assert_eq!(scans["result"].as_array().unwrap().len(), 2);
    assert_eq!(scans["result"][0]["stats"]["renamed"], 1);
}

#[test]
fn a_database_inside_the_scanned_tree_is_not_indexed() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("a.txt"), b"alpha").unwrap();
    let db = tmp.path().join("agent.db");
    let path = tmp.path().to_str().unwrap();
    nasdedup(&db, &["scan", "--path", path, "--level", "2"]);
    let again = json(&nasdedup(
        &db,
        &["scan", "--path", path, "--level", "2", "--format", "json"],
    ));
    assert_eq!(again["result"]["counts"]["files"], 1);
    assert_eq!(again["result"]["counts"]["hashed_files"], 0);
}

#[test]
fn a_missing_root_is_not_found_in_both_formats() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let missing = tmp.path().join("nope");
    let out = nasdedup(
        &db,
        &[
            "scan",
            "--path",
            missing.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.status.code(), Some(3));
    let v = json(&out);
    assert_eq!(v["status"]["error"], true);
    assert_eq!(v["status"]["code"], 3);
    assert!(v["result"].is_null());
    assert!(!db.exists(), "a refused scan creates no database");

    let text = nasdedup(&db, &["scan", "--path", missing.to_str().unwrap()]);
    assert_eq!(text.status.code(), Some(3));
    assert!(text.stdout.is_empty());
    assert!(String::from_utf8_lossy(&text.stderr).starts_with("error: scan root"));
}

#[test]
fn bad_rules_and_bad_flags_are_usage_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let rules = tmp.path().join("rules.toml");
    fs::write(&rules, "default_level = 9\n").unwrap();
    let path = tmp.path().to_str().unwrap();
    let out = nasdedup(
        &db,
        &["scan", "--path", path, "--rules", rules.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        nasdedup(&db, &["scan"]).status.code(),
        Some(2),
        "--path is required"
    );
    assert_eq!(
        nasdedup(&db, &["scan", "--path", path, "--level", "4"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn the_text_report_is_plain_ascii() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.txt"), b"alpha").unwrap();
    let out = nasdedup(
        &tmp.path().join("agent.db"),
        &["scan", "--path", tree.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("Scan 1 of "));
    assert!(text.contains("hashed          1 files"));
    // Temp paths may hold any characters; the report's own wording must not.
    assert!(text.lines().skip(2).all(|l| l.is_ascii()), "{text}");
}

#[test]
fn show_rules_prints_rules_the_scanner_accepts() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let out = nasdedup(&db, &["show", "rules"]);
    assert_eq!(out.status.code(), Some(0));
    let rules = tmp.path().join("rules.toml");
    fs::write(&rules, &out.stdout).unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let scan = nasdedup(
        &db,
        &[
            "scan",
            "--path",
            tree.to_str().unwrap(),
            "--rules",
            rules.to_str().unwrap(),
        ],
    );
    assert_eq!(
        scan.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
}

#[test]
fn show_errors_refuses_an_unknown_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    assert_eq!(
        nasdedup(&db, &["show", "scans"]).status.code(),
        Some(3),
        "no database yet"
    );
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    nasdedup(&db, &["scan", "--path", tree.to_str().unwrap()]);
    assert_eq!(
        nasdedup(&db, &["show", "errors", "1"]).status.code(),
        Some(0)
    );
    assert_eq!(
        nasdedup(&db, &["show", "errors", "42"]).status.code(),
        Some(3)
    );
}

#[test]
fn a_volume_is_marked_and_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let scan = json(&nasdedup(
        &db,
        &["scan", "--path", tree.to_str().unwrap(), "--format", "json"],
    ));
    let id = scan["result"]["volume_id"].as_str().unwrap();
    let mark = nasdedup(&db, &["mark", "--volume", id, "--as", "permanent"]);
    assert_eq!(mark.status.code(), Some(0));
    let listed = json(&nasdedup(&db, &["show", "volumes", "--format", "json"]));
    assert_eq!(listed["result"][0]["volume_id"], id);
    assert_eq!(listed["result"][0]["permanent"], true);
    assert_eq!(listed["result"][0]["state"], "connected");
    let unknown = nasdedup(&db, &["mark", "--volume", "nope", "--as", "removable"]);
    assert_eq!(unknown.status.code(), Some(3));
}

// Milestone 2: two shares of one volume, each mounted on its own as in the NAS container,
// have one volume ID and must not end each other's entries. Needs user namespaces.
#[cfg(target_os = "linux")]
#[test]
fn two_mounted_parts_of_one_volume_do_not_end_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    for share in ["Media", "Software"] {
        fs::create_dir_all(tmp.path().join("volume1").join(share)).unwrap();
        fs::create_dir_all(tmp.path().join("shares").join(share)).unwrap();
        let file = tmp.path().join("volume1").join(share).join("same-name.bin");
        fs::write(file, share).unwrap();
    }
    let script = r#"
        set -e
        for s in Media Software; do mount --bind "$1/volume1/$s" "$1/shares/$s"; done
        for s in Media Software Media; do
            "$2" --db "$1/agent.db" scan --path "$1/shares/$s" --level 2 --volume-id one >&2
        done
        "$2" --db "$1/agent.db" show scans --format json
    "#;
    let out = Command::new("unshare")
        .args(["-rm", "sh", "-c", script, "sh"])
        .arg(tmp.path())
        .arg(fs::canonicalize(env!("CARGO_BIN_EXE_nasdedup")).unwrap())
        .output();
    let out = match out {
        Ok(out) if out.status.success() => out,
        other => {
            println!("skipped, no user namespaces here: {other:?}");
            return;
        }
    };
    let scans = json(&out);
    let rows = scans["result"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for scan in rows {
        assert_eq!(scan["stats"]["deleted"], 0, "{scan}");
        assert!(scan["root_path"].as_str().unwrap().contains("volume1/"));
    }
    assert_eq!(rows[0]["stats"]["unchanged"], 1, "Media is still indexed");
}

/// Press Ctrl-C on a child, or Ctrl-Break on Windows, where only that reaches one process group.
#[cfg(unix)]
fn interrupt(child: &std::process::Child) -> bool {
    // SAFETY: signals a child this test started and has not waited for yet.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) == 0 }
}

#[cfg(windows)]
fn interrupt(child: &std::process::Child) -> bool {
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    // SAFETY: names the process group the child was started as the leader of.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) != 0 }
}

// Milestone 2: Ctrl-C ends a scan cleanly as `interrupted` with exit code 130, even inside
// one large file, and the next scan finishes the job.
#[test]
fn ctrl_c_ends_a_scan_as_interrupted_and_the_next_one_resumes() {
    use std::io::{BufRead, BufReader, Read};
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let big = tree.join("big.bin");
    fs::File::create(&big).unwrap().set_len(256 << 20).unwrap();
    let path = tree.to_str().unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nasdedup"));
    cmd.arg("--db").arg(&db);
    cmd.args(["--log-level", "info", "--format", "json"]);
    cmd.args(["scan", "--path", path, "--level", "2"]);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x200); // CREATE_NEW_PROCESS_GROUP
    }
    let mut child = cmd.spawn().unwrap();
    let mut log = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("scanning ") {
        line.clear();
        assert!(
            log.read_line(&mut line).unwrap() > 0,
            "the scan never started"
        );
    }
    if !interrupt(&child) {
        println!("skipped, no console to press Ctrl-Break in");
        child.kill().unwrap();
        child.wait().unwrap();
        return;
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(130), "{stdout}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"]["code"], 130);
    assert_eq!(report["result"]["status"], "interrupted");
    assert_eq!(report["result"]["counts"]["errors"], 0);

    fs::File::options()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(1)
        .unwrap();
    let next = json(&nasdedup(
        &db,
        &["scan", "--path", path, "--level", "2", "--format", "json"],
    ));
    assert_eq!(next["result"]["completed"], true);
    assert_eq!(next["result"]["counts"]["hashed_files"], 1);
    let scans = json(&nasdedup(&db, &["show", "scans", "--format", "json"]));
    assert_eq!(scans["result"][1]["status"], "interrupted");
}

// Milestone 3: an archive is opened by the built-in rules and listed from the command line.
#[cfg(feature = "tar")]
#[test]
fn show_contents_lists_an_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    // A tar of one empty file: a header whose checksum is right, then two empty blocks.
    let mut tar = vec![0u8; 1536];
    tar[..5].copy_from_slice(b"a.txt");
    tar[124..136].copy_from_slice(b"00000000000 ");
    tar[148..156].copy_from_slice(b"        ");
    let sum: u32 = tar[..512].iter().map(|b| *b as u32).sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let file = tree.join("x.tar");
    fs::write(&file, &tar).unwrap();
    let scan = nasdedup(&db, &["scan", "--path", tree.to_str().unwrap()]);
    assert_eq!(scan.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&scan.stdout).contains("1 opened, 1 members"));
    let file = file.to_str().unwrap();
    let v = json(&nasdedup(
        &db,
        &["show", "contents", file, "--format", "json"],
    ));
    assert_eq!(v["result"]["handler"], "tar");
    assert_eq!(v["result"]["members"][0]["path"], "a.txt");
    let all = json(&nasdedup(&db, &["show", "contents", "--format", "json"]));
    assert_eq!(all["result"].as_array().unwrap().len(), 1);
    let not_there = nasdedup(&db, &["show", "contents", "nope.zip"]);
    assert_eq!(not_there.status.code(), Some(3));
}

// Milestone 6: the duplicate report from the command line, as text and as JSON.
#[test]
fn show_duplicates_names_the_copies_and_the_total() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let tree = tmp.path().join("tree");
    fs::create_dir(&tree).unwrap();
    for name in ["a.bin", "b.bin"] {
        fs::write(tree.join(name), vec![7u8; 1 << 20]).unwrap();
    }
    nasdedup(&db, &["scan", "--path", tree.to_str().unwrap()]);
    let out = nasdedup(&db, &["show", "duplicates"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.is_ascii());
    assert!(text.contains("1.0 MiB extra") || text.contains("0 B to 1.0 MiB extra"));
    assert!(text.contains("tree/a.bin") && text.contains("tree/b.bin"));
    assert!(text.contains("Total:"));
    let v = json(&nasdedup(
        &db,
        &["show", "duplicates", "--limit", "0", "--format", "json"],
    ));
    assert_eq!(v["result"]["file_groups"], 1);
    assert_eq!(v["result"]["items"].as_array().unwrap().len(), 0);
    let out = nasdedup(&db, &["show", "extracted"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("No archive has all"));
}

// Milestone 6 (D3): mark a reference, look quickly, compare, and ask what is there already.
#[test]
fn the_reference_report_from_a_quick_scan_to_certainty() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("agent.db");
    let folder = |name: &str| tmp.path().join("tree").join(name);
    for name in ["nas", "pc"] {
        fs::create_dir_all(folder(name)).unwrap();
        fs::write(folder(name).join("movie.bin"), vec![7u8; 1 << 20]).unwrap();
    }
    fs::write(folder("pc").join("mine.txt"), b"only here").unwrap();
    let run = |args: &[&str]| {
        let out = nasdedup(&db, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.is_ascii());
        text
    };
    let tree = tmp.path().join("tree");
    run(&["scan", "--quick", "--path", tree.to_str().unwrap()]);
    assert!(run(&["show", "reference"]).contains("Nothing is marked"));
    let nas = folder("nas");
    let marked = run(&[
        "mark",
        "--folder",
        nas.to_str().unwrap(),
        "--as",
        "reference",
    ]);
    assert!(marked.contains("tree/nas is in the reference set"));
    assert!(run(&["show", "volumes"]).contains("tree/nas is in the reference set"));
    assert!(run(&["show", "reference"]).contains("not known     1 files"));
    let compared = run(&["compare"]);
    assert!(compared.contains("2 files are likely copies"), "{compared}");
    assert!(run(&["show", "reference"]).contains("likely there  1 files"));
    run(&["compare", "--confirm"]);
    let report = run(&["show", "reference"]);
    assert!(
        report.contains("there         1 files, 1.0 MiB"),
        "{report}"
    );
    assert!(report.contains("tree/nas/movie.bin"));
    assert!(run(&["show", "reference", "--missing"]).contains("tree/pc/mine.txt"));
    let folder_only = [
        "mark",
        "--folder",
        nas.to_str().unwrap(),
        "--as",
        "permanent",
    ];
    assert_eq!(nasdedup(&db, &folder_only).status.code(), Some(2));
}

// Asked for on 2026-12-24: the first look is quick, and reading in full opens archives, in the
// confined helper. An archive read before anybody opened it follows.
#[test]
fn a_round_opens_archives_while_it_reads_in_full() {
    let tmp = tempfile::tempdir().unwrap();
    let share = tmp.path().join("Media");
    fs::create_dir_all(&share).unwrap();
    // A tar of one file: its header, its contents, and two empty blocks.
    let mut tar = vec![0u8; 512 * 4];
    tar[..9].copy_from_slice(b"inner.txt");
    tar[100..107].copy_from_slice(b"0000644");
    tar[124..135].copy_from_slice(b"00000000005");
    tar[136..147].copy_from_slice(b"00000000000");
    tar[156] = b'0';
    tar[257..265].copy_from_slice(b"ustar\x0000");
    tar[148..156].fill(b' ');
    let sum: u32 = tar[..512].iter().map(|b| u32::from(*b)).sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar[512..517].copy_from_slice(b"hello");
    // The first look hashes small files that share their size, so these two are read already.
    fs::write(share.join("small.tar"), &tar).unwrap();
    fs::write(share.join("other.bin"), vec![1u8; tar.len()]).unwrap();
    tar[512] = b'j';
    tar.resize(1 << 20, 0);
    fs::write(share.join("large.tar"), &tar).unwrap();
    let db = tmp.path().join("agent.db");
    let run = |args: &[&str]| {
        let out = nasdedup(&db, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let round = |more: &[&str]| {
        let always = ["service", "--once", "--quick", "--compare", "--path"];
        run(&[&always[..], &[share.to_str().unwrap()], more].concat())
    };
    let inside = |name: &str| {
        let file = share.join(name);
        let out = nasdedup(&db, &["show", "contents", file.to_str().unwrap()]);
        String::from_utf8_lossy(&out.stdout).contains("inner.txt")
    };
    round(&[]);
    assert!(!inside("small.tar") && !inside("large.tar"));
    let said = round(&["--confirm", "--everything"]);
    assert!(said.contains("2 archives, songs"), "{said}");
    assert!(inside("small.tar") && inside("large.tar"));
    let said = round(&["--confirm", "--everything"]);
    assert!(!said.contains("looked into"), "nothing is left: {said}");
}
