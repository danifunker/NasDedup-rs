//! A cleanup list as a script the user runs. The program itself removes nothing before phase 3;
//! this is a text that can be read first, and made again whenever the list changes.
//!
//! The script checks everything once more, since time has passed. A file only goes when it still
//! has the size and the SHA-256 it had, and the copy that stays is where it was, with the size and
//! date it had (and on this computer, with the same SHA-256). It goes to the Recycle Bin, never
//! from a network drive, which has none, and Windows asks before anything it cannot keep there.

use std::fmt::Write;

/// One file that goes, and the copy that stays, each by its whole path here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub stays: String,
    pub stays_mtime_ns: Option<i64>,
    /// The copy that stays is on this computer, so reading it again is quick.
    pub stays_here: bool,
}

/// A text as PowerShell takes it, whatever is in it. It ends a string at any of these marks.
fn quoted(text: &str) -> String {
    let mut out = String::from("'");
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A name that can be a file's.
pub fn file_name(list: &str) -> String {
    let odd = |c: char| c.is_control() || "<>:\"/\\|?*".contains(c);
    let name: String = list.chars().map(|c| if odd(c) { '-' } else { c }).collect();
    let name = name.trim_matches([' ', '.']);
    let name: String = name.chars().take(80).collect();
    match name.is_empty() {
        true => "Cleanup".into(),
        false => name,
    }
}

const BODY: &str = include_str!("cleanup.ps1");

/// The script. `made` is when, for its first lines.
pub fn powershell(list: &str, made: &str, steps: &[Step]) -> String {
    let mut files = String::new();
    for s in steps {
        let _ = writeln!(
            files,
            "  @{{ Path = {}; Size = {}; Sha256 = '{}'; Stays = {}; StaysTime = {}; StaysHere = ${} }}",
            quoted(&s.path),
            s.size,
            s.sha256,
            quoted(&s.stays),
            // Windows counts in steps of 100 ns from 1601.
            s.stays_mtime_ns
                .map_or("$null".to_string(), |t| (t / 100 + 116_444_736_000_000_000).to_string()),
            s.stays_here
        );
    }
    // Windows PowerShell reads a file without the mark in the old code page.
    format!(
        "\u{feff}# NasDedup cleanup: {}\r\n# Made {made}, {} files.\r\n{}",
        list.replace(|c: char| c.is_control(), " "),
        steps.len(),
        BODY.replace("\r\n", "\n")
            .replace("#FILES#\n", &files)
            .replace('\n', "\r\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_never_a_command() {
        assert_eq!(quoted("it's"), "'it''s'");
        assert_eq!(quoted("a\u{2019}; rm b"), "'a\u{2019}\u{2019}; rm b'");
        assert_eq!(quoted("$(calc) `n \"x\""), "'$(calc) `n \"x\"'");
        assert_eq!(file_name("a/b: c?"), "a-b- c-");
        assert_eq!(file_name(" .. "), "Cleanup");
    }

    // The real thing, on real files: only what is still as it was goes, and only to the bin.
    #[cfg(windows)]
    #[test]
    fn the_script_checks_each_file_again_before_it_goes() {
        use sha2::{Digest, Sha256};
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name).display().to_string();
        let write = |name: &str, text: &str| std::fs::write(tmp.path().join(name), text).unwrap();
        let sum = |text: &str| {
            let sum = Sha256::digest(text);
            sum.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        for name in [
            "gone.txt",
            "changed.txt",
            "alone.txt",
            "it\u{2019}s [1].txt",
            "stays.txt",
        ] {
            write(name, "the same");
        }
        let step = |name: &str, stays: &str| Step {
            path: at(name),
            size: 8,
            sha256: sum("the same"),
            stays: at(stays),
            stays_mtime_ns: None,
            stays_here: true,
        };
        let steps = [
            step("gone.txt", "stays.txt"),
            step("changed.txt", "stays.txt"),
            step("alone.txt", "missing.txt"),
            step("it\u{2019}s [1].txt", "stays.txt"),
        ];
        write("changed.txt", "not same");
        let script = tmp.path().join("run.ps1");
        // The bin of whoever runs this test is left alone.
        let text = powershell("Test", "now", &steps);
        let bin = "[NasDedupBin]::Take($path)";
        assert!(text.contains(bin));
        let text = text.replace(bin, "Remove-Item -LiteralPath $path; $true");
        std::fs::write(&script, text).unwrap();
        let run = |more: &[&str]| {
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .args(more)
                // As when it is started from another PowerShell, which hides some commands.
                .env("PSModulePath", "")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success(), "{text}{:?}", out.stderr);
            text
        };
        let there = |name: &str| tmp.path().join(name).exists();
        let said = run(&["-CheckOnly"]);
        assert!(said.contains("2 can go"), "{said}");
        assert!(there("gone.txt"), "it was only to look");
        let said = run(&["-Yes"]);
        assert!(said.contains("2 removed, 2 left"), "{said}");
        assert!(!there("gone.txt") && !there("it\u{2019}s [1].txt"));
        assert!(there("changed.txt") && there("alone.txt") && there("stays.txt"));
    }
}
