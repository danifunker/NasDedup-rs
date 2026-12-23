//! Which folders a cloud-sync program keeps in step, and whose they are.
//!
//! Only what a provider declares about itself is believed; a folder that merely
//! has a provider's name is not labelled.
//!
//! - **Windows**: the sync roots registered with Explorer
//!   (`HKLM\...\Explorer\SyncRootManager`), which every Cloud Files provider,
//!   OneDrive and iCloud among them, has to fill in, for every user.
//! - **macOS**: `Library/Mobile Documents` (iCloud Drive) and each folder in
//!   `Library/CloudStorage`, in every home folder that can be listed.
//! - **Everywhere**: Dropbox's documented `info.json`, for the current user.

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

    #[test]
    fn asking_this_machine_never_fails() {
        for root in sync_roots() {
            assert!(!root.path.is_empty() && !root.provider.is_empty());
        }
    }
}
