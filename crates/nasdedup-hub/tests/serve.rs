//! The hub program from outside: scanning its own machine is part of it, and optional.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn hub(tmp: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nasdedup-hub"));
    c.env("NASDEDUP_DB", tmp.join("data/nas-agent.db"));
    c.env("NASDEDUP_HUB_DB", tmp.join("data/hub.db"));
    c
}

fn text(out: &Output) -> String {
    let both = [&out.stdout[..], &out.stderr[..]].concat();
    String::from_utf8(both).unwrap()
}

// One program on the NAS: it scans every share it is given, and answers questions about them.
#[test]
fn the_hub_scans_the_shares_it_is_given() {
    let tmp = tempfile::tempdir().unwrap();
    let shares = tmp.path().join("shares");
    for share in ["Media", "ConsoleGames"] {
        fs::create_dir_all(shares.join(share)).unwrap();
        fs::write(shares.join(share).join("same.iso"), vec![7u8; 1 << 20]).unwrap();
        fs::write(shares.join(share).join("own.txt"), share).unwrap();
    }
    let report = tmp.path().join("data/report");
    let mut child = hub(tmp.path())
        .args(["serve", "--quick", "--compare", "--at", "02:00", "--shares"])
        .arg(&shares)
        .arg("--report")
        .arg(&report)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        said.push(line.unwrap());
        // It stays, and waits for the next night.
        if said.last().unwrap().contains("the next round starts") {
            break;
        }
    }
    assert!(child.try_wait().unwrap().is_none(), "{said:?}");
    child.kill().unwrap();
    child.wait().unwrap();
    for share in ["Media", "ConsoleGames"] {
        let scanned = |l: &String| l.contains("  scanned ") && l.contains(share);
        assert!(said.iter().any(scanned), "{share}: {said:?}");
    }
    assert!(report.join("report.html").exists());
    let out = hub(tmp.path())
        .args(["show", "duplicates"])
        .output()
        .unwrap();
    let out = text(&out);
    assert!(out.contains("Media/same.iso") && out.contains("ConsoleGames/same.iso"));
    // The central database is another one, and is not touched by it.
    assert!(!tmp.path().join("data/hub.db").exists());
}

#[test]
fn scanning_is_optional_and_a_hub_without_it_says_what_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let out = hub(tmp.path()).arg("serve").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("not built yet"));
    let empty = tmp.path().join("shares");
    fs::create_dir(&empty).unwrap();
    let out = hub(tmp.path())
        .args(["serve", "--shares"])
        .arg(&empty)
        .output();
    let out = out.unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("there is no folder in"));
    let missing = tmp.path().join("nowhere");
    let out = hub(tmp.path())
        .args(["serve", "--shares"])
        .arg(&missing)
        .output();
    assert_eq!(out.unwrap().status.code(), Some(3), "not found has its own");
    let version = |args: &[&str]| text(&hub(tmp.path()).args(args).output().unwrap());
    let short = version(&["--version"]);
    let number = short.trim().rsplit(' ').next().unwrap();
    assert!(version(&["show", "version"]).contains(number), "{number}");
    let out = version(&["migrate", "--format", "json"]);
    let out: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["status"]["code"], 0);
    let out = hub(tmp.path()).arg("migrate").output().unwrap();
    assert!(out.status.success() && tmp.path().join("data/hub.db").exists());
}

// The scanner reads archives in a confined copy of whatever program it runs in.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn the_hub_is_its_own_confined_helper() {
    let program = fs::canonicalize(env!("CARGO_BIN_EXE_nasdedup-hub")).unwrap();
    nasdedup_controller::helper::check(&program).unwrap();
}
