//! What a file is called where a script runs. The same film is `/volume1/Media/a.mkv` on the NAS,
//! `\\nas\Media\a.mkv` in PowerShell on a PC, `//nas/Media/a.mkv` in Git Bash there, and wherever
//! the user mounted the share in WSL.
//!
//! Files are sorted by [`Root`]: a drive, a share, or a disk of one computer. For each there is a
//! usual way to write it where the script runs, and the user can give another, such as a drive
//! letter for a share. What has neither cannot be reached from there and is left out.

use std::collections::BTreeMap;

use nasdedup_core::cleanup::{CleanupItem, Obstacle};
use nasdedup_core::hash::hex;

use super::{Stays, Step};
use crate::{paths, FileCopy, VolumeStatus};

/// Whose files they are.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Nas,
    /// By its name.
    Computer(String),
}

impl Owner {
    pub fn title(&self) -> &str {
        match self {
            Owner::Nas => "NAS",
            Owner::Computer(name) => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    PowerShell,
    /// Bash on Windows, with `/c/` for `C:\`.
    GitBash,
    /// Linux on Windows, with `/mnt/c/` for `C:\`.
    Wsl,
    /// A terminal on a Mac, on Linux or on the NAS.
    Bash,
}

/// Where a script runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    pub on: Owner,
    /// Its system, as Rust names it.
    pub os: String,
    pub shell: Shell,
}

impl Runner {
    /// Every way to run a script on a computer with this system, the usual one first.
    pub fn all_of(on: &Owner, os: &str) -> Vec<Runner> {
        let shells: &[Shell] = match os {
            "windows" => &[Shell::PowerShell, Shell::GitBash, Shell::Wsl],
            _ => &[Shell::Bash],
        };
        let one = |shell: &Shell| Runner {
            on: on.clone(),
            os: os.to_string(),
            shell: *shell,
        };
        shells.iter().map(one).collect()
    }

    /// A stable name, for a form or a setting.
    pub fn id(&self) -> String {
        let shell = match self.shell {
            Shell::PowerShell => "powershell",
            Shell::GitBash => "gitbash",
            Shell::Wsl => "wsl",
            Shell::Bash => "bash",
        };
        match &self.on {
            Owner::Nas => format!("nas/{shell}"),
            Owner::Computer(name) => format!("computer/{shell}/{name}"),
        }
    }

    pub fn title(&self) -> String {
        let on = self.on.title();
        match (&self.on, self.shell) {
            (Owner::Nas, _) => "On the NAS, over SSH".into(),
            (_, Shell::PowerShell) => format!("On {on}, in PowerShell"),
            (_, Shell::GitBash) => format!("On {on}, in Git Bash"),
            (_, Shell::Wsl) => format!("On {on}, in WSL"),
            (_, Shell::Bash) => format!("On {on}, in a terminal"),
        }
    }
}

/// A drive, a share or a disk that has files of a list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Root {
    pub owner: Owner,
    /// As its owner writes it, with slashes: `C:/`, `/volume1/Media/`, `//nas/Media/`.
    pub path: String,
}

impl Root {
    /// A stable name, for a form or a setting.
    pub fn id(&self) -> String {
        format!("{}|{}", self.owner.title(), self.path)
    }

    /// The usual way to write it there, ending in a separator.
    fn usual(&self, runner: &Runner, server: &str) -> Option<String> {
        let here = self.owner == runner.on;
        // The share's own name, when it is one that others can reach.
        let share = match (&self.owner, self.path.strip_prefix("//")) {
            (_, Some(rest)) => Some(rest.to_string()),
            (Owner::Nas, None) => {
                let name = self.path.trim_end_matches('/').rsplit('/').next()?;
                (!server.is_empty() && !name.is_empty()).then(|| format!("{server}/{name}/"))
            }
            _ => None,
        };
        let drive = self.path.as_bytes().get(1) == Some(&b':');
        if drive {
            let letter = self.path.get(..1)?.to_lowercase();
            return here
                .then_some(match runner.shell {
                    Shell::PowerShell => Some(self.path.replace('/', r"\")),
                    Shell::GitBash => Some(format!("/{letter}/{}", &self.path[3..])),
                    Shell::Wsl => Some(format!("/mnt/{letter}/{}", &self.path[3..])),
                    Shell::Bash => None,
                })
                .flatten();
        }
        match runner.shell {
            Shell::PowerShell => share.map(|s| format!(r"\\{}", s.replace('/', r"\"))),
            Shell::GitBash => share.map(|s| format!("//{s}")),
            // A share is only there once it was mounted, where nobody can guess.
            Shell::Wsl => None,
            Shell::Bash if here && !self.path.starts_with("//") => Some(self.path.clone()),
            // Where the Finder puts a share. Linux has no usual place.
            Shell::Bash => None,
        }
    }
}

/// What a script is to be like.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The computer whose index this is.
    pub here: Owner,
    pub runner: Runner,
    /// What the NAS is called on the network.
    pub server: String,
    /// What the user wants roots to be written as, by [`Root::id`].
    pub prefixes: BTreeMap<String, String>,
}

/// Why a file is not in the script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LeftOut {
    /// The list says why.
    Obstacle,
    /// It is not reached from where the script runs.
    OutOfReach,
    /// What stays is not reached from there.
    OtherOutOfReach,
}

/// A path cut in two: the drive, share or disk, and the rest.
fn cut(whole: &str) -> Option<(String, String)> {
    let parts = |n: usize| {
        let mut at = whole.match_indices('/').map(|(i, _)| i + 1);
        let at = at.nth(n)?;
        Some((whole[..at].to_string(), whole[at..].to_string()))
    };
    if whole.as_bytes().get(1) == Some(&b':') {
        return parts(0);
    }
    match whole.starts_with("//") {
        true => parts(3),
        false => None,
    }
}

impl Plan {
    /// Which root a file is under, and the rest of its path.
    pub fn root_of(&self, c: &FileCopy, volumes: &[VolumeStatus]) -> Option<(Root, String)> {
        let owner = match &c.also {
            Some(_) if c.on_hub => Owner::Nas,
            Some(a) => Owner::Computer(a.computer.clone()?),
            None => self.here.clone(),
        };
        let volume = volumes.iter().find(|v| v.volume_id == c.volume_id);
        let also = c.also.as_ref().and_then(|a| a.mount_point.as_deref());
        let mount = also.or_else(|| volume.and_then(|v| v.mount_point.as_deref()));
        if let Some(in_share) = c.path.strip_prefix(paths::HIDDEN) {
            let top = mount.and_then(paths::nas_volume).unwrap_or_default();
            let whole = format!("{top}/{in_share}");
            // `/volume1/Media/`, or `/Media/` when the volume's own name is not known.
            let depth = if top.is_empty() { 2 } else { 3 };
            let mut at = whole.match_indices('/').map(|(i, _)| i + 1);
            let at = at.nth(depth - 1)?;
            let path = whole[..at].to_string();
            return Some((Root { owner, path }, whole[at..].to_string()));
        }
        let mount = mount?.trim_end_matches('/');
        let whole = format!("{mount}/{}", c.path);
        let (path, rest) = cut(&whole).unwrap_or((format!("{mount}/"), c.path.clone()));
        Some((Root { owner, path }, rest))
    }

    /// How a root is written where the script runs, as the user wants it or as is usual.
    pub fn prefix(&self, root: &Root) -> Option<String> {
        let own = self.prefixes.get(&root.id()).map(|p| p.trim());
        if let Some(own) = own.filter(|p| !p.is_empty()) {
            let end = match (own.ends_with(['/', '\\']), self.runner.shell) {
                (true, _) => "",
                (_, Shell::PowerShell) => r"\",
                _ => "/",
            };
            return Some(format!("{own}{end}"));
        }
        let usual = root.usual(&self.runner, &self.server);
        if usual.is_none() && self.runner.os == "macos" && self.runner.shell == Shell::Bash {
            let name = root.path.trim_end_matches('/').rsplit('/').next()?;
            let share = root.owner == Owner::Nas || root.path.starts_with("//");
            return (share && !name.is_empty()).then(|| format!("/Volumes/{name}/"));
        }
        usual
    }

    fn path(&self, c: &FileCopy, volumes: &[VolumeStatus]) -> Option<String> {
        let (root, rest) = self.root_of(c, volumes)?;
        let prefix = self.prefix(&root)?;
        Some(match self.runner.shell {
            Shell::PowerShell => (prefix + &rest).replace('/', r"\"),
            _ => prefix + &rest,
        })
    }

    /// Every root files of a list are under, or what stays for them, in order.
    pub fn roots(&self, items: &[CleanupItem], volumes: &[VolumeStatus]) -> Vec<Root> {
        let mut out: Vec<Root> = Vec::new();
        for (file, stays) in items
            .iter()
            .filter_map(|i| i.go.as_ref().ok())
            .map(|g| &**g)
        {
            for c in std::iter::once(file).chain(stays) {
                out.extend(self.root_of(c, volumes).map(|(root, _)| root));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// One step of the script, or why there is none.
    pub fn step(&self, i: &CleanupItem, volumes: &[VolumeStatus]) -> Result<Step, LeftOut> {
        let (goes, stay) = &**i.go.as_ref().map_err(|_: &Obstacle| LeftOut::Obstacle)?;
        let path = self.path(goes, volumes).ok_or(LeftOut::OutOfReach)?;
        let mut stays = None;
        if !stay.is_empty() {
            let of = |c: &FileCopy| {
                Some(Stays {
                    path: self.path(c, volumes)?,
                    size: c.size,
                    sha256: hex(c.hash.as_ref()?),
                    mtime_ns: c.mtime_ns,
                    here: self.root_of(c, volumes)?.0.owner == self.runner.on,
                })
            };
            let all: Vec<Stays> = stay.iter().filter_map(of).collect();
            // One that can be read again quickly is the better witness.
            let best = all.iter().find(|s| s.here).or(all.first()).cloned();
            stays = Some(best.ok_or(LeftOut::OtherOutOfReach)?);
        }
        Ok(Step {
            path,
            reason: i.reason,
            folder: i.folder,
            size: goes.size,
            sha256: goes.hash.as_deref().map(hex),
            mtime_ns: goes.mtime_ns,
            stays,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Also;

    #[test]
    fn a_file_has_its_name_in_every_shell() {
        let copy = |computer: Option<&str>, on_hub, mount: &str, path: &str| FileCopy {
            also: computer.map(|c| Also {
                computer: Some(c.into()),
                volume_id: "v".into(),
                mount_point: Some(mount.into()),
                filesystem: None,
                path: path.into(),
            }),
            on_hub,
            volume_id: "v".into(),
            path: path.into(),
            size: 1,
            mtime_ns: None,
            hash: None,
            sample: None,
            entry_id: None,
        };
        let pc = Owner::Computer("pc".into());
        let plan = |on: &Owner, shell, os: &str| Plan {
            here: Owner::Computer("other".into()),
            runner: Runner {
                on: on.clone(),
                os: os.into(),
                shell,
            },
            server: "nas".into(),
            prefixes: BTreeMap::new(),
        };
        let drive = copy(Some("pc"), false, "C:/", "a/b c.txt");
        let share = copy(Some("hub"), true, "/volume1", "@syno/Media/a/b.mkv");
        let expected = [
            (
                Shell::PowerShell,
                r"C:\a\b c.txt",
                Some(r"\\nas\Media\a\b.mkv"),
            ),
            (Shell::GitBash, "/c/a/b c.txt", Some("//nas/Media/a/b.mkv")),
            (Shell::Wsl, "/mnt/c/a/b c.txt", None),
        ];
        for (shell, on_drive, on_share) in expected {
            let plan = plan(&pc, shell, "windows");
            assert_eq!(plan.path(&drive, &[]).as_deref(), Some(on_drive));
            assert_eq!(plan.path(&share, &[]).as_deref(), on_share);
        }
        // Another computer's drive is out of reach, and a share is where the Finder puts it.
        let mac = Owner::Computer("mac".into());
        let on_mac = plan(&mac, Shell::Bash, "macos");
        assert_eq!(on_mac.path(&drive, &[]), None);
        let path = on_mac.path(&share, &[]);
        assert_eq!(path.as_deref(), Some("/Volumes/Media/a/b.mkv"));
        let linux = plan(&mac, Shell::Bash, "linux");
        assert_eq!(linux.path(&share, &[]), None);
        let on_nas = plan(&Owner::Nas, Shell::Bash, "linux");
        let path = on_nas.path(&share, &[]);
        assert_eq!(path.as_deref(), Some("/volume1/Media/a/b.mkv"));
    }

    #[test]
    fn a_drive_letter_of_the_users_stands_for_a_share() {
        let root = Root {
            owner: Owner::Nas,
            path: "/volume1/Media/".into(),
        };
        let mut plan = Plan {
            here: Owner::Nas,
            runner: Runner {
                on: Owner::Computer("pc".into()),
                os: "windows".into(),
                shell: Shell::PowerShell,
            },
            server: "nas".into(),
            prefixes: BTreeMap::from([(root.id(), " M: ".into())]),
        };
        assert_eq!(plan.prefix(&root).as_deref(), Some(r"M:\"));
        plan.runner.shell = Shell::Wsl;
        plan.prefixes.insert(root.id(), "/mnt/nas/media".into());
        assert_eq!(plan.prefix(&root).as_deref(), Some("/mnt/nas/media/"));
        plan.prefixes.clear();
        assert_eq!(plan.prefix(&root), None);
    }
}
