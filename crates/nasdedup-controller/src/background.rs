//! Checking every day while no window is open: a program of ours that starts when this user signs in,
//! runs the [`crate::service`] on the folders chosen in the app, and sends the hub what changed.
//!
//! It belongs to the user and not to the system: it has the same database, the same hub and the
//! same rights as the app, and nobody has to be an administrator to turn it on.
//!
//! - **Windows** starts it from the user's `Run` key, as a program without a window.
//! - **macOS** has a launch agent, and **Linux** a unit of the user's own systemd.
//!
//! What it does is in `app.json`, beside the database, which the app writes as well. It looks at
//! that file now and then: other folders or times count from then on, and when it was turned
//! off there it ends by itself.

#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use nasdedup_core::db::WorkLock;
use nasdedup_core::platform;
use serde_json::{Map, Value};

use crate::access;
use crate::scan::{RulesChoice, ScanRequest};
use crate::service::{ServiceAction, ServiceController, ServiceEffect, ServiceRequest, TimeOfDay};
use crate::{CompareOptions, Controller, Failure, FailureKind, NoNotify, SyncMarks, Verify};

/// What it is told apart by in each system.
const NAME: &str = "NasDedup";
const LABEL: &str = "com.nasdedup.background";
const UNIT: &str = "nasdedup.service";

/// The app's argument that makes it run this instead of showing a window.
pub const ARGUMENT: &str = "--background";

/// How often the settings are looked at.
const LOOK: Duration = Duration::from_secs(5);

fn settings_file(db: &Path) -> PathBuf {
    db.with_file_name("app.json")
}

fn settings(db: &Path) -> Map<String, Value> {
    let text = std::fs::read(settings_file(db)).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

/// The folders the user chose, in the app or here.
pub fn folders(db: &Path) -> Vec<PathBuf> {
    paths_in(db, "folders")
}

fn paths_in(db: &Path, name: &str) -> Vec<PathBuf> {
    let all = settings(db);
    let all = all.get(name).and_then(Value::as_array).cloned();
    let all = all.unwrap_or_default().into_iter();
    all.filter_map(|f| f.as_str().map(PathBuf::from)).collect()
}

pub fn is_on(db: &Path) -> bool {
    settings(db).get("background").and_then(Value::as_bool) == Some(true)
}

fn at(all: &Map<String, Value>) -> TimeOfDay {
    let kept = all.get("background_at").and_then(Value::as_str);
    let usual = || "12:30".parse().expect("a time");
    kept.and_then(|t| t.parse().ok()).unwrap_or_else(usual)
}

fn store(db: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), Failure> {
    let mut all = settings(db);
    change(&mut all);
    let text = serde_json::to_vec_pretty(&all).map_err(anyhow::Error::from)?;
    let written = nasdedup_link::write_private(&settings_file(db), &text);
    written.map_err(|e| Failure::from_io(&e, "storing the choice"))
}

/// What has to be there for a system to start it, and what to run for that.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Way {
    /// A file for the system to read.
    file: Option<(PathBuf, String)>,
    on: Vec<Vec<String>>,
    off: Vec<Vec<String>>,
}

fn words(all: &[&str]) -> Vec<String> {
    all.iter().map(|w| w.to_string()).collect()
}

fn xml(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;")
}

/// How each system is told. `user` is the number of the user, which macOS asks for.
fn way(os: &str, program: &Path, args: &[String], home: &Path, user: &str) -> Option<Way> {
    let program = program.display().to_string();
    match os {
        "windows" => {
            const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
            let each = args.iter().map(|a| match a.contains(' ') {
                true => format!("\"{a}\""),
                false => a.clone(),
            });
            let line = format!("\"{program}\" {}", each.collect::<Vec<_>>().join(" "));
            let on = [
                "reg", "add", KEY, "/v", NAME, "/t", "REG_SZ", "/d", &line, "/f",
            ];
            Some(Way {
                file: None,
                on: vec![words(&on)],
                off: vec![words(&["reg", "delete", KEY, "/v", NAME, "/f"])],
            })
        }
        "macos" => {
            let file = home.join(format!("Library/LaunchAgents/{LABEL}.plist"));
            let each = std::iter::once(program.as_str()).chain(args.iter().map(String::as_str));
            let each: String = each
                .map(|a| format!("    <string>{}</string>\n", xml(a)))
                .collect();
            let text = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 \x20 <key>Label</key><string>{LABEL}</string>\n\
                 \x20 <key>ProgramArguments</key><array>\n{each}  </array>\n\
                 \x20 <key>RunAtLoad</key><true/>\n\
                 \x20 <key>ProcessType</key><string>Background</string>\n\
                 </dict></plist>\n"
            );
            let (domain, path) = (format!("gui/{user}"), file.display().to_string());
            Some(Way {
                on: vec![words(&["launchctl", "bootstrap", &domain, &path])],
                off: vec![words(&[
                    "launchctl",
                    "bootout",
                    &format!("{domain}/{LABEL}"),
                ])],
                file: Some((file, text)),
            })
        }
        "linux" => {
            let quoted = |a: &str| {
                let a = a.replace('\\', r"\\").replace('"', "\\\"");
                format!("\"{}\"", a.replace('%', "%%").replace('$', "$$"))
            };
            let each = std::iter::once(program.as_str()).chain(args.iter().map(String::as_str));
            let line = each.map(quoted).collect::<Vec<_>>().join(" ");
            let text = format!(
                "[Unit]\nDescription=NasDedup checks this computer every day\n\n\
                 [Service]\nExecStart={line}\nNice=10\nRestart=on-failure\nRestartSec=300\n\n\
                 [Install]\nWantedBy=default.target\n"
            );
            let user = |rest: &[&str]| words(&[&["systemctl", "--user"], rest].concat());
            Some(Way {
                file: Some((home.join(".config/systemd/user").join(UNIT), text)),
                on: vec![user(&["daemon-reload"]), user(&["enable", "--now", UNIT])],
                off: vec![user(&["disable", "--now", UNIT])],
            })
        }
        _ => None,
    }
}

fn run_all(commands: &[Vec<String>]) -> Result<(), Failure> {
    for c in commands {
        let mut command = Command::new(&c[0]);
        command.args(&c[1..]);
        no_window(&mut command);
        let done = command.output();
        let done = done.map_err(|e| Failure::from_io(&e, &c[0]))?;
        if !done.status.success() {
            let said = String::from_utf8_lossy(&done.stderr);
            let text = format!("{}: {}", c.join(" "), said.trim());
            return Err(Failure::new(FailureKind::Other, text));
        }
    }
    Ok(())
}

/// A console would flash up.
fn no_window(_command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// The program to start and its arguments: the app where there is one, which has no console.
fn program(db: &Path) -> Result<(PathBuf, Vec<String>), Failure> {
    let own = std::env::current_exe().map_err(|e| Failure::from_io(&e, "finding this program"))?;
    let usual = db == crate::default_db_path();
    let (program, app) = choose(std::env::consts::OS, &own, usual, &|p| p.exists());
    if app {
        return Ok((program, words(&[ARGUMENT])));
    }
    let mut args = words(&["background", "run"]);
    if !usual {
        args.splice(0..0, ["--db".to_string(), db.display().to_string()]);
    }
    Ok((program, args))
}

/// The app or the command, which lie beside each other, and whether it is the app. `own` is either.
///
/// Windows would show the command's console. A Mac asks for the right to read folders once for each
/// program, so both have to be the app. On Linux the command needs no desktop.
fn choose(os: &str, own: &Path, usual: bool, there: &dyn Fn(&Path) -> bool) -> (PathBuf, bool) {
    let name = own.file_stem().unwrap_or_default().to_string_lossy();
    let end = if os == "windows" { ".exe" } else { "" };
    // As they are called where they were built, too.
    let is_app = name.starts_with("nasdedup-app") || name == "nasdedup-gtk";
    let (app, command) = match is_app {
        true => (
            own.to_path_buf(),
            own.with_file_name(format!("nasdedup{end}")),
        ),
        false => (
            own.with_file_name(format!("nasdedup-app{end}")),
            own.to_path_buf(),
        ),
    };
    // The app knows no other database than the usual one.
    let app_first = usual && (os != "linux" || !there(&command)) && there(&app);
    match app_first {
        true => (app, true),
        false => (command, false),
    }
}

fn this_way(db: &Path) -> Result<Way, Failure> {
    let (program, args) = program(db)?;
    let home = dirs::home_dir().unwrap_or_default();
    let user = platform::user_id().map_or(String::new(), |id| id.to_string());
    way(std::env::consts::OS, &program, &args, &home, &user).ok_or_else(|| {
        let text = "this system is not known; run `nasdedup background run` when it starts";
        Failure::new(FailureKind::Other, text)
    })
}

/// Check these folders every day from now on, or those chosen before, and begin now.
pub fn turn_on(db: &Path, chosen: &[PathBuf], time: Option<TimeOfDay>) -> Result<(), Failure> {
    if chosen.is_empty() && folders(db).is_empty() {
        let text = "choose the folders to check first";
        return Err(Failure::new(FailureKind::BadRequest, text));
    }
    let whole = |p: &PathBuf| platform::canonical(p);
    let chosen: Result<Vec<PathBuf>, _> = chosen.iter().map(whole).collect();
    let chosen = chosen.map_err(|e| Failure::from_io(&e, "a folder"))?;
    let way = this_way(db)?;
    store(db, |all| {
        all.insert("background".into(), true.into());
        if let Some(time) = time {
            all.insert("background_at".into(), time.to_string().into());
        }
        if !chosen.is_empty() {
            let paths = chosen.iter().map(|p| Value::from(p.display().to_string()));
            all.insert("folders".into(), paths.collect());
            all.insert("done".into(), true.into());
        }
    })?;
    if let Some((file, text)) = &way.file {
        let folder = file.parent().expect("a file in a folder");
        let written = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(file, text));
        written.map_err(|e| Failure::from_io(&e, &file.display().to_string()))?;
        // One from before may still be known by its old text.
        let _ = run_all(&way.off);
    }
    let on = run_all(&way.on);
    if on.is_err() {
        let _ = store(db, |all| {
            drop(all.insert("background".into(), false.into()))
        });
    }
    on?;
    if cfg!(windows) {
        // The others began it already.
        let (program, args) = program(db)?;
        let mut command = Command::new(program);
        no_window(command.args(args));
        let begun = command.spawn();
        begun.map_err(|e| Failure::from_io(&e, "starting it"))?;
    }
    Ok(())
}

/// Do not start it any more, and have the one that runs end.
pub fn turn_off(db: &Path) -> Result<(), Failure> {
    let was = is_on(db);
    store(db, |all| {
        drop(all.insert("background".into(), false.into()))
    })?;
    let way = this_way(db)?;
    let off = run_all(&way.off);
    if let Some((file, _)) = &way.file {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Failure::from_io(&e, &file.display().to_string()))
            }
            _ => {}
        }
    }
    // What was not on cannot be turned off, which is no trouble.
    match was {
        true => off,
        false => Ok(()),
    }
}

/// The folders to scan for those the user chose. `/` stands for all of this computer.
pub(crate) fn to_scan(chosen: &[PathBuf], left_out: &[PathBuf]) -> Vec<PathBuf> {
    let each = chosen.iter().flat_map(|f| platform::own_disks(f).0);
    // A scan looks at the folder it is given, whatever is to be left out of it.
    each.filter(|f| !left_out.iter().any(|l| f.starts_with(l)))
        .collect()
}

/// What to leave out of them: synced folders, some of whose files may only be online, what
/// the user left out, and the parts of the system where all of the computer was chosen.
pub(crate) fn to_leave_out(chosen: &[PathBuf], left_out: &[PathBuf]) -> Vec<String> {
    let mut out: Vec<String> = platform::sync_roots().into_iter().map(|r| r.path).collect();
    let system = chosen.iter().flat_map(|f| platform::own_disks(f).1);
    // As a scan finds it, which follows no link.
    let real = |p: &PathBuf| platform::canonical(p).unwrap_or_else(|_| p.clone());
    let closed = access::closed(chosen);
    let more = left_out.iter().chain(&closed).map(real).chain(system);
    out.extend(more.map(|p| platform::slashed(&p)));
    out.retain(|p| !p.trim_end_matches('/').is_empty());
    out
}

fn request(db: &Path, version: &str, all: &Map<String, Value>) -> ServiceRequest {
    let flag = |name: &str| all.get(name).and_then(Value::as_bool) == Some(true);
    let full_speed = flag("full_speed");
    let chosen = folders(db);
    let not = paths_in(db, "left_out");
    let left_out = to_leave_out(&chosen, &not);
    let scan = |path: PathBuf| ScanRequest {
        path,
        db: db.to_path_buf(),
        rules: RulesChoice::Builtin,
        exclude: left_out.clone(),
        own_folders: Vec::new(),
        marks: SyncMarks::LeaveOut,
        verify: Verify::None,
        threads: 0,
        full_speed,
        quick: !flag("thorough"),
        volume_id: None,
        agent_version: version.to_string(),
    };
    ServiceRequest {
        scans: to_scan(&chosen, &not).into_iter().map(scan).collect(),
        shares: Vec::new(),
        db: db.to_path_buf(),
        at: at(all),
        until: None,
        once: false,
        compare: Some(CompareOptions {
            low_priority: !full_speed,
            ..CompareOptions::default()
        }),
        // The NAS comes first; `nasdedup recheck` does it here on request.
        recheck: None,
        report: None,
        control: None,
        after_round: None,
    }
}

/// Be that program: check every day until it is turned off or `stopped`. What it has to say
/// goes to `log`. False when another one runs already.
pub fn run(
    db: &Path,
    version: &str,
    stopped: &dyn Fn() -> bool,
    log: &mut dyn FnMut(String),
) -> Result<bool, Failure> {
    let Some(_only) = WorkLock::take(&db.with_file_name("background"))? else {
        return Ok(false);
    };
    while is_on(db) && !stopped() {
        let now = settings(db);
        // The time of the last check in the app is not for us to begin anew for.
        let same = |a: &Map<String, Value>| {
            [
                "folders",
                "left_out",
                "thorough",
                "full_speed",
                "background",
                "background_at",
            ]
            .iter()
            .all(|k| a.get(*k) == now.get(*k))
        };
        let mut service = ServiceController::new(Arc::new(NoNotify));
        service.apply(ServiceAction::Start(Box::new(request(db, version, &now))));
        let mut looked = std::time::Instant::now();
        let mut ending = false;
        'runs: loop {
            for effect in service.tick() {
                match effect {
                    ServiceEffect::Said(line) => log(format!("{}  {}", line.at, line.text)),
                    ServiceEffect::Ended { .. } => break 'runs,
                    ServiceEffect::Failed(f) => {
                        log(f.message.clone());
                        return Err(f);
                    }
                }
            }
            if !ending && (stopped() || looked.elapsed() > LOOK && !same(&settings(db))) {
                service.apply(ServiceAction::Cancel);
                ending = true;
            }
            if looked.elapsed() > LOOK {
                looked = std::time::Instant::now();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_is_left_out_is_not_scanned_by_itself_either() {
        let all = ["one", "two/deep", "three"].map(PathBuf::from);
        let not = ["two", "th"].map(PathBuf::from);
        let want = ["one", "three"].map(PathBuf::from);
        assert_eq!(to_scan(&all, &not), want);
    }

    // Milestone 8: each system starts the program that suits it, whichever of the two turned it on.
    #[test]
    fn the_app_or_the_command_checks_in_the_background() {
        let of = |os, own: &str, usual, there: &[&str]| {
            let there = |p: &Path| there.contains(&p.file_name().unwrap().to_str().unwrap());
            let (program, app) = choose(os, &Path::new("bin").join(own), usual, &there);
            let name = program.file_name().unwrap().to_str().unwrap().to_string();
            (name, app)
        };
        let both = ["nasdedup", "nasdedup-app"];
        let yes = |name: &str| (name.to_string(), true);
        let no = |name: &str| (name.to_string(), false);
        assert_eq!(of("macos", "nasdedup", true, &both), yes("nasdedup-app"));
        assert_eq!(of("macos", "nasdedup-app", false, &both), no("nasdedup"));
        assert_eq!(of("macos", "nasdedup", true, &both[..1]), no("nasdedup"));
        assert_eq!(of("linux", "nasdedup-app", true, &both), no("nasdedup"));
        let built = ["nasdedup-gtk"];
        assert_eq!(
            of("linux", "nasdedup-gtk", true, &built),
            yes("nasdedup-gtk")
        );
        let exe = ["nasdedup.exe", "nasdedup-app.exe"];
        assert_eq!(of("windows", exe[0], true, &exe), yes(exe[1]));
        assert_eq!(of("windows", exe[1], false, &exe), no(exe[0]));
    }

    #[test]
    fn every_system_is_told_in_its_own_way() {
        let home = Path::new("/home/me");
        let of = |os: &str, program: &str| {
            way(
                os,
                Path::new(program),
                &words(&["background", "run"]),
                home,
                "501",
            )
            .unwrap()
        };
        let w = of("windows", r"C:\Users\me\a b\nasdedup.exe");
        assert!(w.on[0].contains(&"\"C:\\Users\\me\\a b\\nasdedup.exe\" background run".into()));
        let m = of("macos", "/Applications/a&b/nasdedup");
        let (file, text) = m.file.unwrap();
        assert!(file.ends_with("Library/LaunchAgents/com.nasdedup.background.plist"));
        assert!(
            text.contains("<string>/Applications/a&amp;b/nasdedup</string>"),
            "{text}"
        );
        assert_eq!(m.off[0][2], "gui/501/com.nasdedup.background");
        let l = of("linux", "/opt/50% off/nasdedup");
        let (_, text) = l.file.unwrap();
        let line = "ExecStart=\"/opt/50%% off/nasdedup\" \"background\" \"run\"";
        assert!(text.contains(line), "{text}");
        assert!(way("plan9", Path::new("x"), &[], home, "").is_none());
    }

    // It checks the folders chosen in the app, and ends when it is turned off there.
    #[test]
    fn it_checks_until_it_is_turned_off() {
        let tmp = tempfile::tempdir().unwrap();
        let (files, db) = (tmp.path().join("files"), tmp.path().join("own/agent.db"));
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        store(&db, |all| {
            all.insert("background".into(), true.into());
            all.insert("folders".into(), vec![files.display().to_string()].into());
            all.insert("on_open".into(), false.into());
        })
        .unwrap();
        assert!(is_on(&db));
        let mut said = Vec::new();
        let ran = run(&db, "test", &|| false, &mut |line| {
            if line.contains("the next round starts") {
                store(&db, |all| {
                    drop(all.insert("background".into(), false.into()))
                })
                .unwrap();
            }
            said.push(line);
        });
        assert!(ran.unwrap());
        assert!(said.iter().any(|l| l.contains("1 files")), "{said:?}");
        // What else the app keeps there is still there.
        assert_eq!(settings(&db).get("on_open"), Some(&false.into()));
        let one = WorkLock::take(&db.with_file_name("background"))
            .unwrap()
            .unwrap();
        assert!(
            !run(&db, "test", &|| false, &mut |_| {}).unwrap(),
            "only one"
        );
        drop(one);
    }
}
