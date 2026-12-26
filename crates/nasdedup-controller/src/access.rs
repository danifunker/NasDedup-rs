//! What a Mac keeps programs from reading until the user allows it (Full Disk Access).
//!
//! Without that right a scan is refused some folders without a word, such as Mail and the Photos
//! library, and lists them as not read. For the data of other apps macOS asks the user again and
//! again, so those folders are left out until the right is there.

use std::path::{Path, PathBuf};

use nasdedup_core::platform;

/// Where apps keep their data, each in a folder of its own that is closed to all others.
const OF_OTHERS: [&str; 3] = [
    "Library/Containers",
    "Library/Group Containers",
    "Library/Daemon Containers",
];

/// Whether these folders have something in them that the right is needed for: a home folder's
/// Library, or its Pictures, where the Photos library is.
pub(crate) fn concerns(folders: &[PathBuf], home: &Path) -> bool {
    let guarded = [home.join("Library"), home.join("Pictures")];
    let meets = |f: &PathBuf| guarded.iter().any(|g| g.starts_with(f) || f.starts_with(g));
    folders.iter().any(meets)
}

/// Whether the right is missing for these folders.
pub(crate) fn is_missing(folders: &[PathBuf]) -> bool {
    let home = dirs::home_dir().filter(|h| concerns(folders, h));
    home.is_some() && platform::full_access() == Some(false)
}

/// The folders to leave out for want of it. One the user chose by itself is not.
pub(crate) fn closed(folders: &[PathBuf]) -> Vec<PathBuf> {
    let home = dirs::home_dir().filter(|_| is_missing(folders));
    home.map_or(Vec::new(), |home| others_data(folders, &home))
}

fn others_data(folders: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let all = OF_OTHERS.iter().map(|f| home.join(f));
    all.filter(|f| !folders.iter().any(|c| c.starts_with(f)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Milestone 8: a Mac asks for Full Disk Access only where a scan needs it.
    #[test]
    fn only_folders_with_guarded_files_need_the_right() {
        let home = Path::new("/Users/me");
        let needs = |f: &str| concerns(&[PathBuf::from(f)], home);
        for f in ["/", "/Users", "/Users/me", "/Users/me/Library/Mail"] {
            assert!(needs(f), "{f}");
        }
        assert!(needs("/Users/me/Pictures"));
        for f in ["/Users/me/Music", "/Volumes/Backup", "/Users/me/Libraryx"] {
            assert!(!needs(f), "{f}");
        }
    }

    #[test]
    fn the_data_of_other_apps_is_left_out_unless_it_was_chosen() {
        let home = Path::new("/Users/me");
        let out = |f: &str| others_data(&[PathBuf::from(f)], home).len();
        assert_eq!(out("/"), 3);
        assert_eq!(out("/Users/me/Library/Containers/some.app"), 2);
    }
}
