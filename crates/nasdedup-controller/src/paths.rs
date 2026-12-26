//! Paths as people know them. The index names a file by its place inside the volume, and on a
//! Synology each share lies in a hidden folder there: `@syno/Media/film.mkv` is what File
//! Station and everybody else calls `/volume1/Media/film.mkv`.
//!
//! From another computer the same file has a name in that system's own way: [`PathStyle`].

use crate::VolumeStatus;

/// How to write the path of a file on a share.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PathStyle {
    /// On the NAS itself: `/volume1/Media/film.mkv`.
    #[default]
    Nas,
    /// `\\nas\Media\film.mkv`
    Windows,
    /// Where the Finder mounts a share: `/Volumes/Media/film.mkv`.
    Mac,
    /// `smb://nas/Media/film.mkv`, for the Finder's Connect to Server and Linux desktops.
    Smb,
    /// As `mount -t cifs` and `smbclient` want it: `//nas/Media/film.mkv`.
    Cifs,
    /// `nas:/volume1/Media/film.mkv`
    Nfs,
}

impl PathStyle {
    /// In the order a shell lists them.
    pub const ALL: [PathStyle; 6] = [
        PathStyle::Nas,
        PathStyle::Windows,
        PathStyle::Mac,
        PathStyle::Smb,
        PathStyle::Cifs,
        PathStyle::Nfs,
    ];

    /// A stable name, for a setting.
    pub fn id(self) -> &'static str {
        match self {
            PathStyle::Nas => "nas",
            PathStyle::Windows => "windows",
            PathStyle::Mac => "mac",
            PathStyle::Smb => "smb",
            PathStyle::Cifs => "cifs",
            PathStyle::Nfs => "nfs",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PathStyle::Nas => "On the NAS",
            PathStyle::Windows => "Windows",
            PathStyle::Mac => "Mac",
            PathStyle::Smb => "SMB address",
            PathStyle::Cifs => "Linux, SMB/CIFS",
            PathStyle::Nfs => "Linux, NFS",
        }
    }
}

/// Which way to write paths, and what the NAS is called on the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathNaming {
    pub style: PathStyle,
    pub server: String,
}

pub(crate) const HIDDEN: &str = "@syno/";

/// Where macOS has the user's part of its own disk. Its folders are shown under `/`, and nobody
/// knows them by this name.
const MAC_DATA: &str = "/System/Volumes/Data";

/// `/volume1` of a folder on a Synology's volume, such as `/volume1/Media`.
pub(crate) fn nas_volume(mount: &str) -> Option<&str> {
    let number = mount.strip_prefix("/volume")?;
    let digits = number.bytes().take_while(u8::is_ascii_digit).count();
    let whole = matches!(number.as_bytes().get(digits), None | Some(b'/'));
    (digits > 0 && whole).then(|| &mount[.."/volume".len() + digits])
}

/// The whole path of what is stored as `path`, if it is on a Synology's share. Where the volume
/// was given to a container under another name, the path begins with the share.
pub(crate) fn on_nas(volume: Option<&VolumeStatus>, path: &str) -> Option<String> {
    let in_share = path.strip_prefix(HIDDEN)?;
    let mount = volume.and_then(|v| v.mount_point.as_deref());
    let top = mount.and_then(nas_volume).unwrap_or_default();
    Some(format!("{top}/{in_share}"))
}

/// The whole path of a file on another computer, as that computer writes it. Of a Linux one it is
/// not known: a volume may be mounted there in parts.
pub(crate) fn elsewhere(volume: &VolumeStatus, path: &str) -> Option<String> {
    let mount = volume.mount_point.as_deref()?;
    whole(mount, volume.filesystem.as_deref(), path)
}

/// The same from where the volume is mounted there, and its file system.
pub(crate) fn whole(mount: &str, filesystem: Option<&str>, path: &str) -> Option<String> {
    let is_drive = mount.as_bytes().get(1) == Some(&b':');
    if is_drive {
        let whole = format!("{}/{path}", mount.trim_end_matches('/'));
        return Some(whole.replace('/', r"\"));
    }
    if mount == MAC_DATA {
        return Some(format!("/{path}"));
    }
    // A Mac's own disk, and those beside it.
    let mac = filesystem == Some("apfs") || mount.starts_with("/Volumes/");
    mac.then(|| format!("{}/{path}", mount.trim_end_matches('/')))
}

/// A mount point of another computer, as that one writes it.
pub(crate) fn drive(mount: &str) -> String {
    match mount.as_bytes().get(1) {
        Some(b':') => mount.replace('/', r"\"),
        _ if mount == MAC_DATA => "Main disk".to_string(),
        _ => mount.to_string(),
    }
}

/// [`on_nas`], written as `naming` says.
pub(crate) fn named(
    naming: &PathNaming,
    volume: Option<&VolumeStatus>,
    path: &str,
) -> Option<String> {
    let in_share = path.strip_prefix(HIDDEN)?;
    let server = &naming.server;
    let on_nas = on_nas(volume, path)?;
    Some(match naming.style {
        PathStyle::Nas => on_nas,
        PathStyle::Windows => format!(r"\\{server}\{}", in_share.replace('/', r"\")),
        PathStyle::Mac => format!("/Volumes/{in_share}"),
        PathStyle::Smb => format!("smb://{server}/{}", in_address(in_share)),
        PathStyle::Cifs => format!("//{server}/{in_share}"),
        PathStyle::Nfs => format!("{server}:{on_nas}"),
    })
}

/// A path as part of an address: everything but the plainest characters by its number.
fn in_address(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_on_a_mac_is_where_the_finder_has_it() {
        let of = |mount: &str| whole(mount, Some("apfs"), "Users/me/a.txt").unwrap();
        assert_eq!(of("/System/Volumes/Data"), "/Users/me/a.txt");
        assert_eq!(of("/Volumes/Backup"), "/Volumes/Backup/Users/me/a.txt");
        assert_eq!(drive("/System/Volumes/Data"), "Main disk");
        assert_eq!(drive("/Volumes/Backup"), "/Volumes/Backup");
    }

    #[test]
    fn a_path_can_be_written_for_every_system() {
        let written = |style| {
            let server = "nas.local".to_string();
            let naming = PathNaming { style, server };
            named(&naming, None, "@syno/Media/Été & Co/a b.mkv").unwrap()
        };
        let all = PathStyle::ALL.map(written);
        let expected = [
            "/Media/Été & Co/a b.mkv",
            r"\\nas.local\Media\Été & Co\a b.mkv",
            "/Volumes/Media/Été & Co/a b.mkv",
            "smb://nas.local/Media/%C3%89t%C3%A9%20%26%20Co/a%20b.mkv",
            "//nas.local/Media/Été & Co/a b.mkv",
            "nas.local:/Media/Été & Co/a b.mkv",
        ];
        assert_eq!(all, expected);
        // What is on no share is left to the one who asks.
        assert_eq!(named(&PathNaming::default(), None, "home/a"), None);
    }

    #[test]
    fn a_path_on_a_synology_is_the_one_its_user_knows() {
        let volume = |mount: &str| VolumeStatus {
            volume_id: "v".into(),
            label: None,
            filesystem: None,
            mount_point: Some(mount.into()),
            capacity: None,
            free: None,
            permanent: true,
            state: crate::VolumeState::NotConnected,
            last_seen_at: None,
            last_scan_id: None,
            reference: false,
            marked_folders: Vec::new(),
            computer: None,
        };
        for (mount, path, shown) in [
            (
                "/volume1/Software/NASTest",
                "@syno/Software/a b.txt",
                "/volume1/Software/a b.txt",
            ),
            (
                "/volume12",
                "@syno/Media/film.mkv",
                "/volume12/Media/film.mkv",
            ),
            ("/shares/Media", "@syno/Media/film.mkv", "/Media/film.mkv"),
            ("/volumes/Media", "@syno/Media/film.mkv", "/Media/film.mkv"),
        ] {
            let found = on_nas(Some(&volume(mount)), path);
            assert_eq!(found.as_deref(), Some(shown));
        }
        assert_eq!(on_nas(None, "@syno/Media").as_deref(), Some("/Media"));
        assert_eq!(on_nas(Some(&volume("/volume1")), "Media/@syno/x"), None);
        assert_eq!(nas_volume("/volume1x"), None);
        assert_eq!(nas_volume("/volume"), None);
    }
}
