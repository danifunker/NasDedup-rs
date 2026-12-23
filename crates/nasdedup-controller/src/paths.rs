//! Paths as people know them. The index names a file by its place inside the volume, and on a
//! Synology each share lies in a hidden folder there: `@syno/Media/film.mkv` is what File
//! Station and everybody else calls `/volume1/Media/film.mkv`.

use crate::VolumeStatus;

const HIDDEN: &str = "@syno/";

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

#[cfg(test)]
mod tests {
    use super::*;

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
