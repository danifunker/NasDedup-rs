//! Where space goes that a walk does not see, or that a report should name.
//! Each platform lists candidates; `crate::space` measures the ones on disk.
//!
//! Some of this needs an administrator, or a program that may not be there. An
//! answer that cannot be had is a candidate with no size and a reason, so a
//! report says "not known" instead of leaving the item out.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How a candidate's size is found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Measure {
    /// Add up what is under this path.
    Walk(PathBuf),
    /// The OS said so; the path, if any, is where it lies.
    Known(u64, Option<PathBuf>),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// `page-file`, `recycle-bin`, `snapshots`...
    pub kind: &'static str,
    /// Whose or which one.
    pub detail: String,
    pub measure: Measure,
    /// How the figure was made, or why there is none.
    pub method: String,
}

impl Candidate {
    fn walk(kind: &'static str, detail: impl Into<String>, path: PathBuf) -> Self {
        Candidate {
            kind,
            detail: detail.into(),
            measure: Measure::Walk(path),
            method: "sum of allocated sizes".into(),
        }
    }

    fn unknown(kind: &'static str, detail: impl Into<String>, why: impl Into<String>) -> Self {
        Candidate {
            kind,
            detail: detail.into(),
            measure: Measure::Unknown,
            method: why.into(),
        }
    }
}

/// How long one external program may take before it is given up on.
const PROGRAM_TIMEOUT: Duration = Duration::from_secs(20);

// Run a system program that only reports, and return its output if it succeeded in time.
fn output_of(program: &Path, args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let mut text = String::new();
    let mut keep = |line: &str| {
        text.push_str(line);
        text.push('\n');
        Ok(())
    };
    let at = std::env::temp_dir();
    match super::run_lines(program, &args, &at, PROGRAM_TIMEOUT, &|| false, &mut keep) {
        Ok(0) => Ok(text),
        Ok(_) => Err(format!("{} was refused", program.display())),
        Err(e) => Err(format!("{e:#}")),
    }
}

#[cfg(target_os = "linux")]
fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths.iter().map(PathBuf::from).find(|p| p.is_file())
}

fn children(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(super::names::to_text)
        .unwrap_or_default()
}

/// What to account for on the volume mounted at `mount_root`.
#[cfg(windows)]
pub fn candidates(mount_root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    // From the listing: Windows holds these open and lets nobody else open them.
    for entry in std::fs::read_dir(mount_root)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let kind = match name.as_str() {
            "pagefile.sys" | "swapfile.sys" => "page-file",
            "hiberfil.sys" => "hibernation-file",
            _ => continue,
        };
        if let Ok(md) = entry.metadata() {
            out.push(Candidate {
                kind,
                detail: name,
                measure: Measure::Known(md.len(), Some(entry.path())),
                method: "size in the folder listing".into(),
            });
        }
    }
    let old = mount_root.join("Windows.old");
    if old.is_dir() {
        out.push(Candidate::walk("windows-old", "Windows.old", old));
    }
    let bin = mount_root.join("$Recycle.Bin");
    let per_user: Vec<PathBuf> = children(&bin).into_iter().filter(|p| p.is_dir()).collect();
    if per_user.is_empty() && bin.is_dir() {
        // FAT has no owners, so there is one bin for everybody.
        out.push(Candidate::walk("recycle-bin", "everybody", bin));
    }
    for bin in per_user {
        let sid = name_of(&bin);
        let who = super::account_name(&sid).unwrap_or(sid);
        out.push(Candidate::walk("recycle-bin", who, bin));
    }
    let fs = super::imp::volume_info(mount_root)
        .ok()
        .and_then(|v| v.filesystem);
    if fs.is_some_and(|f| f == "NTFS" || f == "ReFS") {
        out.push(shadow_copies(mount_root));
    }
    out
}

// Asked through CIM, not vssadmin: vssadmin's text is translated on a non-English Windows.
#[cfg(windows)]
fn shadow_copies(mount_root: &Path) -> Candidate {
    const QUERY: &str = "$ErrorActionPreference='Stop'; \
        $v = Get-CimInstance Win32_Volume | Where-Object { $_.Name -eq $env:NASDEDUP_VOLUME }; \
        $s = Get-CimInstance Win32_ShadowStorage | \
            Where-Object { $_.DiffVolume.DeviceID -eq $v.DeviceID }; \
        [string][uint64](($s | Measure-Object UsedSpace -Sum).Sum)";
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let shell = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    // A quoted string, with any quote in it doubled, cannot end early.
    let volume = mount_root.to_string_lossy().replace('\'', "''");
    let script = QUERY.replace("$env:NASDEDUP_VOLUME", &format!("'{volume}'"));
    let answer = output_of(
        &shell,
        &["-NoProfile", "-NonInteractive", "-Command", &script],
    );
    match answer.map(|t| t.trim().parse::<u64>()) {
        Ok(Ok(bytes)) => Candidate {
            kind: "shadow-copies",
            detail: "shadow copy storage".into(),
            measure: Measure::Known(bytes, None),
            method: "Win32_ShadowStorage".into(),
        },
        _ => Candidate::unknown(
            "shadow-copies",
            "shadow copy storage",
            "only an administrator can ask for it",
        ),
    }
}

#[cfg(target_os = "macos")]
pub fn candidates(mount_root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    let data = Path::new("/System/Volumes/Data");
    if mount_root == Path::new("/") || mount_root == data || mount_root == Path::new("/Users") {
        for home in children(Path::new("/Users")) {
            let trash = home.join(".Trash");
            if trash.is_dir() {
                out.push(Candidate::walk("trash", name_of(&home), trash));
            }
        }
        out.push(Candidate::unknown(
            "purgeable",
            "APFS purgeable space",
            "not asked for yet",
        ));
    }
    for bin in children(&mount_root.join(".Trashes")) {
        let uid = name_of(&bin);
        let who = super::account_name(&uid).unwrap_or(uid);
        out.push(Candidate::walk("trash", who, bin));
    }
    let volume = mount_root.to_string_lossy();
    if let Ok(text) = output_of(
        Path::new("/usr/bin/tmutil"),
        &["listlocalsnapshots", &volume],
    ) {
        let n = text.lines().filter(|l| l.contains("com.apple.")).count();
        if n > 0 {
            out.push(Candidate::unknown(
                "snapshots",
                format!("{n} local Time Machine snapshots"),
                "tmutil gives no sizes",
            ));
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub fn candidates(mount_root: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    let on_this_mount = |p: &Path| {
        super::imp::volume_info(p).is_ok_and(|v| v.mount_root == mount_root) && p.is_dir()
    };
    let docker = PathBuf::from("/var/lib/docker");
    if on_this_mount(&docker) {
        out.push(Candidate::walk("docker", "Docker data", docker));
    }
    let homes = children(Path::new("/home"))
        .into_iter()
        .chain(["/root".into()]);
    for home in homes {
        let trash = home.join(".local/share/Trash");
        if on_this_mount(&trash) {
            out.push(Candidate::walk("trash", name_of(&home), trash));
        }
    }
    for dir in children(mount_root) {
        let name = name_of(&dir);
        if let Some(uid) = name.strip_prefix(".Trash-") {
            let who = super::account_name(uid).unwrap_or_else(|| uid.to_string());
            out.push(Candidate::walk("trash", who, dir));
        } else if name == "#recycle" {
            out.push(Candidate::walk("recycle-bin", "#recycle", dir));
        } else if dir.join("#recycle").is_dir() {
            // A whole Synology volume: each share has a bin of its own.
            out.push(Candidate::walk("recycle-bin", name, dir.join("#recycle")));
        }
    }
    let fstype = super::imp::volume_info(mount_root)
        .ok()
        .and_then(|v| v.filesystem);
    if fstype.as_deref() == Some("btrfs") {
        out.push(btrfs_snapshots(mount_root));
    }
    out
}

#[cfg(target_os = "linux")]
fn btrfs_snapshots(mount_root: &Path) -> Candidate {
    let answer = first_existing(&[
        "/usr/bin/btrfs",
        "/sbin/btrfs",
        "/usr/sbin/btrfs",
        "/bin/btrfs",
    ])
    .ok_or_else(|| "the btrfs program is not installed here".to_string())
    .and_then(|btrfs| {
        let root = mount_root.to_string_lossy();
        output_of(&btrfs, &["subvolume", "list", "-s", &root])
    });
    match answer {
        Ok(text) => Candidate::unknown(
            "snapshots",
            format!("{} Btrfs snapshots", text.lines().count()),
            "sizes need Btrfs quotas",
        ),
        Err(why) => Candidate::unknown("snapshots", "Btrfs snapshots", why),
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn candidates(_mount_root: &Path) -> Vec<Candidate> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_run_to_its_end_and_a_missing_one_is_a_reason() {
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            (r"C:\Windows\System32\cmd.exe", &["/c", "echo hello"])
        } else {
            ("/bin/echo", &["hello"])
        };
        assert_eq!(output_of(Path::new(program), args).unwrap().trim(), "hello");
        let why = output_of(Path::new("/no/such/program"), &[]).unwrap_err();
        assert!(why.contains("could not be run"));
    }
}
