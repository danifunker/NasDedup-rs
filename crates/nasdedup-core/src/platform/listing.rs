//! What is in a folder. Some systems say with the names what a scan wants to know of each file, so
//! that it need not be asked for one by one, which takes most of the time of a scan that finds
//! nothing new.
//!
//! - **macOS** (`getattrlistbulk`) says all there is to know of an ordinary file.
//! - **Windows** says all but who owns it and how many names it has. What it says is a copy kept
//!   with the folder, which is only brought up to date under the name a file was opened by: of a
//!   file with several names it may be old, and of a compressed one it says another size on the
//!   disk. So it is good to see that nothing changed in a file
//!   that has one, and for no more.
//! - **Linux** has nothing of the kind. There the names come in the order of the file IDs, which
//!   is about the order in which a disk has what is asked for next.

use std::ffi::OsString;
use std::io;
use std::path::Path;

use super::{imp, FileMeta};

pub struct Listing {
    pub entries: Vec<Listed>,
    /// Where it broke off: more may be there.
    pub errors: Vec<io::Error>,
}

pub struct Listed {
    pub name: OsString,
    /// Only of files, and only where the system says it.
    pub meta: Option<FileMeta>,
    /// `meta` is all [`super::stat`] would say.
    pub whole: bool,
}

/// What is in a folder, without following a link in it.
pub fn list(dir: &Path) -> io::Result<Listing> {
    match imp::list_at_once(dir)? {
        Some(listing) => Ok(listing),
        None => one_by_one(dir),
    }
}

fn one_by_one(dir: &Path) -> io::Result<Listing> {
    let (mut found, mut errors) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(dir)? {
        match entry {
            Ok(e) => found.push(e),
            Err(e) => errors.push(e),
        }
    }
    #[cfg(unix)]
    found.sort_unstable_by_key(std::os::unix::fs::DirEntryExt::ino);
    let entries = found.into_iter().map(|e| Listed {
        name: e.file_name(),
        meta: None,
        whole: false,
    });
    Ok(Listing {
        entries: entries.collect(),
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::super::stat;
    #[cfg(unix)]
    use super::super::Kind;
    use super::*;

    /// Every file must be told as `stat` tells it. Returns how many were.
    fn agrees(dir: &Path) -> usize {
        let Ok(listing) = list(dir) else {
            return 0;
        };
        let mut told = 0;
        for one in listing.entries {
            let path = dir.join(&one.name);
            let (Some(mut meta), Ok(real)) = (one.meta, stat(&path)) else {
                continue;
            };
            if !one.whole {
                if real.nlink != Some(1) {
                    continue;
                }
                (meta.nlink, meta.owner) = (real.nlink, real.owner.clone());
            }
            meta.dev = real.dev;
            assert_eq!(meta, real, "{}", path.display());
            told += 1;
        }
        told
    }

    #[test]
    fn a_folder_names_everything_in_it() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(list(tmp.path()).unwrap().entries.is_empty());
        std::fs::create_dir(tmp.path().join("folder")).unwrap();
        // More than one answer of the system has room for.
        let many = 1500;
        for i in 0..many {
            let name = format!("a file with a rather long name, \u{e4}\u{1f600} {i}.txt");
            std::fs::write(tmp.path().join(name), vec![b'x'; i % 7]).unwrap();
        }
        let listing = list(tmp.path()).unwrap();
        assert!(listing.errors.is_empty());
        let mut names: Vec<_> = listing.entries.iter().map(|e| e.name.clone()).collect();
        names.sort();
        let there = std::fs::read_dir(tmp.path()).unwrap();
        let mut there: Vec<_> = there.map(|e| e.unwrap().file_name()).collect();
        there.sort();
        assert_eq!(names, there);
        let told = agrees(tmp.path());
        let all = cfg!(any(windows, target_os = "macos"));
        assert_eq!(told, if all { many } else { 0 });
        assert!(list(&tmp.path().join("gone")).is_err());
    }

    // Compressed files, links and whatever else a system has of its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_systems_own_files_are_told_as_one_by_one() {
        let mut folders = ["/usr/bin", "/bin", "/usr/lib", "/Applications", "/Library"]
            .map(std::path::PathBuf::from)
            .to_vec();
        let mut told = 0;
        for _ in 0..3000 {
            let Some(dir) = folders.pop() else { break };
            told += agrees(&dir);
            for one in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = one.path();
                // Logs and caches change between the two looks.
                let moves = ["Logs", "Caches", "Preferences"]
                    .iter()
                    .any(|n| path.ends_with(n));
                if !moves && stat(&path).is_ok_and(|m| m.kind == Kind::Dir && !m.placeholder) {
                    folders.push(path);
                }
            }
        }
        assert!(told > 1000, "{told}");
    }

    // A link is not a file, whatever it leads to.
    #[cfg(unix)]
    #[test]
    fn nothing_is_said_of_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), b"x").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("a"), tmp.path().join("b")).unwrap();
        std::fs::hard_link(tmp.path().join("a"), tmp.path().join("c")).unwrap();
        for one in list(tmp.path()).unwrap().entries {
            assert!(one.meta.is_none(), "{:?}", one.name);
            assert_ne!(stat(&tmp.path().join(one.name)).unwrap().kind, Kind::Dir);
        }
    }
}
