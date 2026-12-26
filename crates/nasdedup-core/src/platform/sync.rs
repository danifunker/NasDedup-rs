//! Which folders a cloud-sync program keeps in step, and whose they are.
//!
//! Only what a provider declares about itself, or leaves in the folder, is believed; a
//! folder that merely has a provider's name is not labelled.
//!
//! - **Windows**: the sync roots registered with Explorer
//!   (`HKLM\...\Explorer\SyncRootManager`), which every Cloud Files provider,
//!   OneDrive and iCloud among them, has to fill in, for every user. OneDrive's folder also
//!   where nobody is signed in to it, from the environment.
//! - **macOS**: `Library/Mobile Documents` (iCloud Drive) and each folder in
//!   `Library/CloudStorage`, in every home folder that can be listed.
//! - **Everywhere**, for the current user: Dropbox's documented `info.json`, the My Drive
//!   Google Drive keeps as an ordinary folder, and folders at the top of the home folder
//!   with a program's mark in them ([`marked`]). A scan finds marks anywhere.

use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncRoot {
    /// The synced folder, `/`-separated.
    pub path: String,
    pub provider: String,
}

/// Every sync root this machine declares. Reads settings only, never a synced file.
pub fn sync_roots() -> Vec<SyncRoot> {
    let mut found = os_roots();
    found.extend(dropbox_roots());
    found.extend(google_roots());
    found.extend(marked_at_home());
    let mut out: Vec<SyncRoot> = Vec::new();
    for (path, provider) in found {
        let path = super::slashed(&path).trim_end_matches('/').to_string();
        // An empty root would label the whole machine.
        if !path.is_empty() && !out.iter().any(|r| same_path(&r.path, &path)) {
            out.push(SyncRoot { path, provider });
        }
    }
    out
}

/// The program that syncs `folder`, by what it leaves at the top of what it syncs. `names` are
/// the names in it. Only names are looked at, and no file is opened.
pub fn marked<'a>(folder: &Path, names: impl IntoIterator<Item = &'a str>) -> Option<&'static str> {
    names.into_iter().find_map(|name| match name {
        ".SynologyWorkingDirectory" => Some("Synology Drive"),
        ".stfolder" => Some("Syncthing"),
        ".dropbox.cache" => Some("Dropbox"),
        ".tmp.drivedownload" | ".tmp.driveupload" => Some("Google Drive"),
        ".megaignore" => Some("MEGA"),
        ".nextcloudsync.log" => Some("Nextcloud"),
        ".owncloudsync.log" => Some("ownCloud"),
        // Other programs have a folder of this name, but not with this in it.
        ".sync" if folder.join(".sync/ID").exists() => Some("Resilio Sync"),
        _ if name.ends_with(".db")
            && (name.starts_with(".sync_") || name.starts_with("._sync_")) =>
        {
            Some("Nextcloud")
        }
        _ => None,
    })
}

/// The sync root `path` is in, if any, looking for marks in the folders above it as well.
pub fn synced_at(path: &Path) -> Option<SyncRoot> {
    let slashed = super::slashed(path);
    let known = sync_roots().into_iter();
    if let Some(root) = known.into_iter().find(|r| is_within(&r.path, &slashed)) {
        return Some(root);
    }
    let by_mark = path.ancestors().find_map(|folder| {
        let provider = marked_folder(folder)?;
        Some(SyncRoot {
            path: super::slashed(folder),
            provider: provider.to_string(),
        })
    });
    by_mark.or_else(|| {
        // Those that show the cloud as a drive of its own.
        let v = super::volume_info(path).ok()?;
        let label = v
            .label
            .filter(|l| ["Google Drive", "pCloud Drive"].contains(&l.as_str()))?;
        Some(SyncRoot {
            path: super::slashed(&v.mount_root),
            provider: label,
        })
    })
}

fn names_in(folder: &Path) -> Vec<String> {
    let listing = std::fs::read_dir(folder);
    let listing = listing.into_iter().flatten().flatten();
    listing
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn marked_folder(folder: &Path) -> Option<&'static str> {
    let names = names_in(folder);
    marked(folder, names.iter().map(String::as_str))
}

fn home() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home)).filter(|h| h.is_absolute())
}

fn marked_at_home() -> Vec<(PathBuf, String)> {
    // A Mac asks its user before a program may look into these, so a scan is the first to.
    let guarded = [
        "Desktop",
        "Documents",
        "Downloads",
        "Library",
        "Pictures",
        "Music",
        "Movies",
    ];
    let Some(home) = home() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in names_in(&home) {
        let folder = home.join(&name);
        let skip = name.starts_with('.') || cfg!(target_os = "macos") && guarded.contains(&&*name);
        // A link leads elsewhere, and a placeholder's folder may be asked for from the cloud.
        if skip || !super::stat(&folder).is_ok_and(|m| m.kind == super::Kind::Dir && !m.placeholder)
        {
            continue;
        }
        if let Some(provider) = marked_folder(&folder) {
            out.push((folder, provider.to_string()));
        }
    }
    out
}

/// Whether `path` is `root` or inside it; both `/`-separated.
pub fn is_within(root: &str, path: &str) -> bool {
    let (root, path) = (fold(root), fold(path));
    path.strip_prefix(&root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn same_path(a: &str, b: &str) -> bool {
    fold(a) == fold(b)
}

// Windows and default macOS volumes ignore case, and settings files do not always match it.
fn fold(path: &str) -> String {
    let path = path.trim_end_matches('/');
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// The provider's usual name, from the ID it registers under.
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
fn provider_name(id: &str) -> String {
    let compact: String = id
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    for (prefix, name) in [
        ("onedrive", "OneDrive"),
        ("icloud", "iCloud"),
        ("dropbox", "Dropbox"),
        ("googledrive", "Google Drive"),
    ] {
        if compact.starts_with(prefix) {
            return name.to_string();
        }
    }
    id.trim().to_string()
}

fn dropbox_roots() -> Vec<(PathBuf, String)> {
    let dirs: &[(&str, &str)] = if cfg!(windows) {
        &[("APPDATA", "Dropbox"), ("LOCALAPPDATA", "Dropbox")]
    } else {
        &[("HOME", ".dropbox")]
    };
    dirs.iter()
        .filter_map(|(var, dir)| Some(Path::new(&std::env::var_os(var)?).join(dir)))
        .filter_map(|dir| {
            // Dropbox's own settings file, not something a scan found.
            #[allow(clippy::disallowed_methods)]
            std::fs::read_to_string(dir.join("info.json")).ok()
        })
        .flat_map(|text| dropbox_paths(&text))
        .map(|path| (path, "Dropbox".to_string()))
        .collect()
}

fn google_roots() -> Vec<(PathBuf, String)> {
    let settings = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Google/DriveFS"))
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support/Google/DriveFS"))
    } else {
        None
    };
    let file = settings.map(|s| s.join("root_preference_sqlite.db"));
    let Some(file) = file.filter(|f| f.is_file()) else {
        return Vec::new();
    };
    let found = google_paths(&file).unwrap_or_default().into_iter();
    found.map(|p| (p, "Google Drive".to_string())).collect()
}

// My Drive as an ordinary folder. Opened as a file nobody writes, so nothing is made beside it.
fn google_paths(file: &Path) -> rusqlite::Result<Vec<PathBuf>> {
    let mut uri = String::from("file:");
    let path = super::slashed(file);
    if !path.starts_with('/') {
        uri.push('/');
    }
    for b in path.bytes() {
        match b {
            b'/' | b':' | b'.' | b'-' | b'_' => uri.push(b.into()),
            b if b.is_ascii_alphanumeric() => uri.push(b.into()),
            b => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri.push_str("?immutable=1");
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    // Google's settings, which are no database of ours.
    #[allow(clippy::disallowed_methods)]
    let db = rusqlite::Connection::open_with_flags(uri, flags)?;
    let mut stmt = db.prepare("SELECT last_seen_absolute_path FROM roots WHERE is_my_drive")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let paths = rows.flatten().map(PathBuf::from);
    Ok(paths.filter(|p| p.is_absolute()).collect())
}

// `{"personal": {"path": "...", ...}, "business": {...}}`
fn dropbox_paths(info: &str) -> Vec<PathBuf> {
    let Ok(serde_json::Value::Object(accounts)) = serde_json::from_str(info) else {
        return Vec::new();
    };
    accounts
        .values()
        .filter_map(|a| a.get("path")?.as_str())
        .map(PathBuf::from)
        .collect()
}

#[cfg(windows)]
fn os_roots() -> Vec<(PathBuf, String)> {
    super::imp::registered_sync_roots()
        .into_iter()
        // `OneDrive!S-1-5-21-...!Personal|...`: the provider's ID comes first.
        .map(|(id, path)| (path, provider_name(id.split('!').next().unwrap_or(&id))))
        // Signed out it is not registered, and what it left behind may still be only online.
        .chain(
            ["OneDrive", "OneDriveCommercial"]
                .iter()
                .filter_map(|name| Some((std::env::var_os(name)?.into(), "OneDrive".into())))
                .filter(|(path, _): &(PathBuf, String)| path.is_dir()),
        )
        .collect()
}

#[cfg(target_os = "macos")]
fn os_roots() -> Vec<(PathBuf, String)> {
    let list = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for home in list(Path::new("/Users")) {
        let library = home.join("Library");
        let icloud = library.join("Mobile Documents");
        if icloud.is_dir() {
            out.push((icloud, "iCloud".to_string()));
        }
        for path in list(&library.join("CloudStorage")) {
            // `OneDrive-Personal`, `GoogleDrive-name@example.com`: only the provider is kept.
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let id = name.split('-').next().unwrap_or(&name).to_string();
            out.push((path, provider_name(&id)));
        }
    }
    out
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_roots() -> Vec<(PathBuf, String)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_neighbour_with_the_same_prefix_is_not_inside() {
        assert!(is_within("/home/d/Dropbox", "/home/d/Dropbox"));
        assert!(is_within("/home/d/Dropbox/", "/home/d/Dropbox/a/b"));
        assert!(!is_within("/home/d/Dropbox", "/home/d/Dropbox-old/a"));
        assert!(!is_within("/home/d/Dropbox", "/home/d"));
        let folds = cfg!(any(windows, target_os = "macos"));
        assert_eq!(
            is_within("C:/Users/D/OneDrive", "C:/Users/d/onedrive/x"),
            folds
        );
    }

    #[test]
    fn providers_get_their_usual_names() {
        assert_eq!(provider_name("OneDrive"), "OneDrive");
        assert_eq!(provider_name("iCloudDrive"), "iCloud");
        assert_eq!(provider_name("GoogleDrive"), "Google Drive");
        assert_eq!(provider_name("Nextcloud"), "Nextcloud");
    }

    #[test]
    fn dropbox_info_names_each_account_folder() {
        let info = r#"{"personal": {"path": "/home/d/Dropbox", "host": 1},
                       "business": {"path": "/home/d/Dropbox (Work)"}}"#;
        assert_eq!(dropbox_paths(info).len(), 2);
        assert!(dropbox_paths("not json").is_empty());
    }

    // Synced folders are left out: each program is known by what it leaves in its folder.
    #[test]
    fn a_sync_program_is_known_by_its_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let by = |name: &str| marked(tmp.path(), ["a.txt", name]);
        assert_eq!(by(".SynologyWorkingDirectory"), Some("Synology Drive"));
        assert_eq!(by(".stfolder"), Some("Syncthing"));
        assert_eq!(by(".tmp.driveupload"), Some("Google Drive"));
        assert_eq!(by(".sync_a1b2.db"), Some("Nextcloud"));
        assert_eq!(by(".sync"), None, "any program's");
        std::fs::create_dir_all(tmp.path().join("in/deep")).unwrap();
        assert_eq!(synced_at(&tmp.path().join("in/deep")), None);
        std::fs::create_dir(tmp.path().join(".sync")).unwrap();
        std::fs::write(tmp.path().join(".sync/ID"), b"x").unwrap();
        assert_eq!(by(".sync"), Some("Resilio Sync"));
        let root = synced_at(&tmp.path().join("in/deep")).unwrap();
        assert_eq!(root.path, super::super::slashed(tmp.path()));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn google_drives_own_folder_is_read_from_its_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("root preference#1.db");
        let mine = tmp.path().join("My Drive");
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE roots (is_my_drive BOOL, last_seen_absolute_path TEXT)")
            .unwrap();
        let sql = "INSERT INTO roots VALUES (?1, ?2)";
        db.execute(sql, (true, mine.to_str().unwrap())).unwrap();
        db.execute(sql, (false, "/somewhere/else")).unwrap();
        drop(db);
        assert_eq!(google_paths(&file).unwrap(), [mine]);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn asking_this_machine_never_fails() {
        for root in sync_roots() {
            assert!(!root.path.is_empty() && !root.provider.is_empty());
        }
    }
}
