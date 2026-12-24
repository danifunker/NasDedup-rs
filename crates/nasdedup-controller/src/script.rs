//! A cleanup list as a script the user runs. The program itself removes nothing before phase 3;
//! this is a text that can be read first, and made again whenever the list changes.
//!
//! The script checks everything once more, since time has passed. A file only goes when it still
//! has the size and the SHA-256 it had, and what stays is where it was, with the size and date it
//! had (and where that is quick, with the same SHA-256). Files go to the Recycle Bin or trash, and
//! on a NAS to the bin of the share. A failure is logged, and the rest goes on.
//!
//! Which files a script can reach, and what they are called there, is worked out by [`places`]:
//! it may run on another computer than the one that makes it, in PowerShell or in bash.

use std::fmt::Write;

pub mod places;

use nasdedup_core::cleanup::Reason;
pub use places::{Owner, Plan, Root, Runner, Shell};

/// One file or folder that goes, and what stays for it, each by its whole path where it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    pub path: String,
    pub reason: Reason,
    /// A whole folder of junk; its date is that of the newest file in it.
    pub folder: bool,
    pub size: u64,
    pub sha256: Option<String>,
    pub mtime_ns: Option<i64>,
    /// `None` for junk.
    pub stays: Option<Stays>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stays {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub mtime_ns: Option<i64>,
    /// It is on the computer the script runs on, so reading it again is quick.
    pub here: bool,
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

/// The same for bash, which knows only the plain mark.
fn quoted_sh(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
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

/// How it begins. `made` is when.
fn head(list: &str, made: &str, steps: &[Step]) -> String {
    let list = list.replace(|c: char| c.is_control(), " ");
    let n = steps.len();
    format!("# NasDedup cleanup: {list}\n# Made {made}, {n} files or folders.\n")
}

/// The script for a list, and the ending of its name.
pub fn write(
    shell: Shell,
    list: &str,
    made: &str,
    steps: &[Step],
    for_good: bool,
) -> (String, &'static str) {
    match shell {
        Shell::PowerShell => (powershell(list, made, steps, for_good), "ps1"),
        _ => (bash(list, made, steps, for_good), "sh"),
    }
}

const BIN: &str = include_str!("script/bin.ps1");

/// Files of this repository may be checked out with either kind of line ends.
fn plain(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn powershell(list: &str, made: &str, steps: &[Step], for_good: bool) -> String {
    // Windows counts in steps of 100 ns from 1601.
    let time = |ns: Option<i64>| {
        ns.map_or("$null".to_string(), |t| {
            (t.div_euclid(100) + 116_444_736_000_000_000).to_string()
        })
    };
    let mut files = String::new();
    for s in steps {
        let what = match (s.reason, s.folder) {
            (_, true) => "folder",
            (Reason::Same, _) => "same",
            (Reason::Alike, _) => "alike",
            (Reason::Junk, _) => "file",
        };
        let _ = write!(
            files,
            "  @{{ What = '{what}'; Path = {}; Size = {}; Sha256 = '{}'; Time = {}",
            quoted(&s.path),
            s.size,
            s.sha256.as_deref().unwrap_or_default(),
            time(s.mtime_ns)
        );
        if let Some(o) = &s.stays {
            let _ = write!(
                files,
                "; Stays = {}; StaysSize = {}; StaysSha256 = '{}'; StaysTime = {}; StaysHere = ${}",
                quoted(&o.path),
                o.size,
                o.sha256,
                time(o.mtime_ns),
                o.here
            );
        }
        files.push_str(" }\n");
    }
    let body = plain(include_str!("script/cleanup.ps1"))
        .replace("#FORGOOD#", if for_good { "yes" } else { "no" })
        .replace("#BIN#\n", &plain(BIN))
        .replace("#FILES#\n", &files);
    // Windows PowerShell reads a file without the mark in the old code page.
    let text = format!("\u{feff}{}{body}", head(list, made, steps));
    text.replace('\n', "\r\n")
}

/// Any bash from 3.2 on, which is what a Mac has.
fn bash(list: &str, made: &str, steps: &[Step], for_good: bool) -> String {
    let seconds = |ns: Option<i64>| {
        ns.map_or(String::from("''"), |t| {
            t.div_euclid(1_000_000_000).to_string()
        })
    };
    let mut files = String::new();
    for s in steps {
        let (path, size) = (quoted_sh(&s.path), s.size);
        let sum = s.sha256.as_deref().unwrap_or("''");
        let _ = match (&s.stays, s.folder) {
            (Some(o), _) => writeln!(
                files,
                "copy {path} {size} {sum} {} {} {} {} {}",
                quoted_sh(&o.path),
                o.size,
                o.sha256,
                seconds(o.mtime_ns),
                if o.here { "here" } else { "away" }
            ),
            (None, false) => writeln!(files, "file {path} {size} {sum} {}", seconds(s.mtime_ns)),
            (None, true) => {
                // As `touch` takes it, two seconds later, since some file systems keep no finer times.
                let limit = s.mtime_ns.map(|t| stamp(t.div_euclid(1_000_000_000) + 2));
                let limit = limit.unwrap_or("''".into());
                writeln!(files, "folder {path} {size} {limit}")
            }
        };
    }
    let bytes: u64 = steps.iter().map(|s| s.size).sum();
    let body = plain(include_str!("script/cleanup.sh"))
        .replace("#FORGOOD#", if for_good { "yes" } else { "no" })
        .replace("#COUNT#", &steps.len().to_string())
        .replace("#BYTES#", &bytes.to_string())
        .replace("#BIN#\n", &plain(BIN))
        .replace("#FILES#\n", &files);
    format!("#!/usr/bin/env bash\n{}{body}", head(list, made, steps))
}

/// `202612241530.09` in UTC.
fn stamp(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to a date, by Howard Hinnant's method: years begin in March.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, (mp + 2) % 12 + 1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}{month:02}{day:02}{h:02}{m:02}.{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_never_a_command() {
        assert_eq!(quoted("it's"), "'it''s'");
        assert_eq!(quoted("a\u{2019}; rm b"), "'a\u{2019}\u{2019}; rm b'");
        assert_eq!(quoted("$(calc) `n \"x\""), "'$(calc) `n \"x\"'");
        assert_eq!(quoted_sh("it's $(rm b) `c`"), r"'it'\''s $(rm b) `c`'");
        assert_eq!(file_name("a/b: c?"), "a-b- c-");
        assert_eq!(file_name(" .. "), "Cleanup");
        assert_eq!(stamp(1_709_210_096), "202402291234.56");
        assert_eq!(stamp(0), "197001010000.00");
    }

    fn sum(text: &str) -> String {
        use sha2::{Digest, Sha256};
        let sum = Sha256::digest(text);
        sum.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Files as a list may have them, what has happened to some since, and the steps for them.
    /// Four may go: two copies, a version and a folder.
    fn scene(folder: &std::path::Path, name: &dyn Fn(&str) -> String) -> Vec<Step> {
        let write = |name: &str, text: &str| {
            let at = folder.join(name);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        for name in [
            "gone.txt",
            "changed.txt",
            "alone.txt",
            "it\u{2019}s '1' [$x].txt",
            "stays.txt",
        ] {
            write(name, "the same");
        }
        write("small.jpg", "small");
        write("large.jpg", "larger");
        write("new.log", "log");
        write("target/a/b.o", "x");
        write("busy/a.o", "x");
        write("old.jpg", "small");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.unwrap().as_nanos() as i64;
        let day = 86_400_000_000_000;
        let step = |path: &str, stays: &str| Step {
            path: name(path),
            size: 8,
            sha256: Some(sum("the same")),
            stays: Some(Stays {
                path: name(stays),
                size: 8,
                sha256: sum("the same"),
                mtime_ns: Some(now),
                here: true,
            }),
            ..Step::default()
        };
        let version = |path: &str, stays: &str, text: &str| Step {
            path: name(path),
            reason: Reason::Alike,
            size: 5,
            sha256: Some(sum("small")),
            stays: Some(Stays {
                path: name(stays),
                size: 6,
                sha256: sum(text),
                mtime_ns: None,
                here: true,
            }),
            ..Step::default()
        };
        let junk = |path: &str, folder, size, at| Step {
            path: name(path),
            reason: Reason::Junk,
            folder,
            size,
            mtime_ns: Some(at),
            ..Step::default()
        };
        let steps = vec![
            step("gone.txt", "stays.txt"),
            step("changed.txt", "stays.txt"),
            step("alone.txt", "missing.txt"),
            step("it\u{2019}s '1' [$x].txt", "stays.txt"),
            step("stays.txt", "stays.txt"),
            version("small.jpg", "large.jpg", "larger"),
            version("old.jpg", "large.jpg", "other!"),
            junk("target", true, 1, now + day),
            junk("busy", true, 1, now - day),
            junk("new.log", false, 3, now - day),
        ];
        write("changed.txt", "not same");
        steps
    }

    /// What must be left whatever ran, and what the script said of it.
    fn check(folder: &std::path::Path, said: &str) {
        assert!(said.contains("4 removed, 6 left"), "{said}");
        for (name, there) in [
            ("gone.txt", false),
            ("it\u{2019}s '1' [$x].txt", false),
            ("small.jpg", false),
            ("target", false),
            ("changed.txt", true),
            ("alone.txt", true),
            ("stays.txt", true),
            ("large.jpg", true),
            ("old.jpg", true),
            ("busy/a.o", true),
            ("new.log", true),
        ] {
            assert_eq!(folder.join(name).exists(), there, "{name}: {said}");
        }
        let mut logs = std::fs::read_dir(folder).unwrap().filter_map(|f| {
            let at = f.unwrap().path();
            (at.extension()? == "log" && at.file_name()? != "new.log").then_some(at)
        });
        assert!(logs.any(|l| std::fs::read_to_string(l).unwrap().contains("6 left")));
    }

    // The real thing, on real files: only what is still as it was goes, and only to the bin.
    #[cfg(windows)]
    #[test]
    fn the_script_checks_each_file_again_before_it_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let steps = scene(tmp.path(), &|n| {
            tmp.path().join(n.replace('/', "\\")).display().to_string()
        });
        let script = tmp.path().join("run.ps1");
        let (text, _) = write(Shell::PowerShell, "Test", "now", &steps, false);
        // The bin of whoever runs this test is left alone.
        let bin = "[NasDedupBin]::Take($path)";
        assert!(text.contains(bin));
        let text = text.replace(bin, "Remove-Item -Recurse -LiteralPath $path; $true");
        std::fs::write(&script, text).unwrap();
        let run = |more: &str| {
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .arg(more)
                // As when it is started from another PowerShell, which hides some commands.
                .env("PSModulePath", "")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{text}{err}");
            text
        };
        let said = run("-CheckOnly");
        assert!(said.contains("4 can go, 6 would be left"), "{said}");
        assert!(tmp.path().join("gone.txt").exists(), "it was only to look");
        check(tmp.path(), &run("-Yes"));
    }

    // And from Git Bash, which has to ask Windows for its Recycle Bin. Only where it is installed.
    #[cfg(windows)]
    #[test]
    fn git_bash_hands_the_files_to_the_windows_recycle_bin() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        if !std::path::Path::new(bash).exists() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().display().to_string().replace('\\', "/");
        let root = format!("/{}{}", root[..1].to_lowercase(), &root[2..]);
        let steps = scene(tmp.path(), &|n| format!("{root}/{n}"));
        let script = tmp.path().join("run.sh");
        let (text, _) = write(Shell::GitBash, "Test", "now", &steps, false);
        let text = text.replace(
            "[NasDedupBin]::Take($path)",
            "Remove-Item -Recurse -LiteralPath $path; $true",
        );
        std::fs::write(&script, text).unwrap();
        let out = std::process::Command::new(bash)
            .arg(&script)
            .arg("--yes")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        check(tmp.path(), &said);
    }

    // The same in bash, on Linux and on a Mac, and with the recycle bin a share of a NAS has.
    #[cfg(unix)]
    #[test]
    fn the_bash_script_does_the_same_and_uses_the_bin_of_the_share() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("#recycle")).unwrap();
        let steps = scene(tmp.path(), &|n| tmp.path().join(n).display().to_string());
        let script = tmp.path().join("run.sh");
        std::fs::write(&script, write(Shell::Bash, "Test", "now", &steps, false).0).unwrap();
        let run = |more: &str| {
            let out = std::process::Command::new("bash")
                .arg(&script)
                .arg(more)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success(), "{text}{:?}", out.stderr);
            assert!(out.stderr.is_empty(), "{:?}", String::from_utf8(out.stderr));
            text
        };
        let said = run("--check-only");
        assert!(said.contains("4 can go, 6 would be left"), "{said}");
        assert!(tmp.path().join("gone.txt").exists(), "it was only to look");
        check(tmp.path(), &run("--yes"));
        assert!(tmp.path().join("#recycle/target/a/b.o").exists());
        assert!(tmp.path().join("#recycle/gone.txt").exists());

        // Without that bin, files go for good when it was asked for.
        let tmp = tempfile::tempdir().unwrap();
        let steps = scene(tmp.path(), &|n| tmp.path().join(n).display().to_string());
        let script = tmp.path().join("run.sh");
        std::fs::write(&script, write(Shell::Bash, "Test", "now", &steps, true).0).unwrap();
        let mut run = std::process::Command::new("bash");
        // A trash of its own, wherever this runs.
        run.arg(&script).arg("--yes").env("HOME", tmp.path());
        run.env("XDG_DATA_HOME", tmp.path().join("data"));
        check(
            tmp.path(),
            &String::from_utf8(run.output().unwrap().stdout).unwrap(),
        );
    }
}
