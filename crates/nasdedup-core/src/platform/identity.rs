//! Turning what each OS reports into one volume ID, the same on every machine.
//!
//! | Filesystem | ID | Same on |
//! | --- | --- | --- |
//! | NTFS | `ntfs:` + the 64-bit serial | Windows, Linux |
//! | FAT, exFAT | `fat:` + the 32-bit serial | Windows, Linux |
//! | ReFS | `refs:` + the 64-bit serial | Windows |
//! | anything with a UUID (ext4, XFS, Btrfs, APFS, HFS+) | `uuid:` + the UUID | Linux, macOS |
//! | a network share | `share:` + server and share name | every OS, for one server name |
//! | anything else on Windows | `win:` + the 32-bit serial | Windows |
//!
//! macOS reports a UUID it derives itself for NTFS and FAT volumes, so those two
//! are not recognised between a Mac and the other systems yet (OUTSTANDINGWORK.md).
//!
//! The Windows volume GUID path is deliberately not used: Windows makes it up per
//! machine for many external drives, so it would break recognition elsewhere. A
//! sector-by-sector clone shares every one of these IDs with its original.

/// The ID for a filesystem UUID as `/dev/disk/by-uuid` spells it.
#[cfg_attr(windows, allow(dead_code))]
pub fn from_uuid_name(name: &str) -> Option<String> {
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    match name.split_once('-') {
        // blkid's spelling of an NTFS serial: 16 hex digits.
        None if name.len() == 16 && hex(name) => Some(format!("ntfs:{}", name.to_uppercase())),
        // ...and of a FAT or exFAT one.
        Some((a, b)) if a.len() == 4 && b.len() == 4 && hex(a) && hex(b) => {
            Some(format!("fat:{}", name.to_uppercase()))
        }
        _ if name.is_empty() => None,
        _ => Some(format!("uuid:{}", name.to_lowercase())),
    }
}

/// The ID for a Windows volume from its filesystem name and serial numbers.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn from_serial(filesystem: &str, serial32: u32, serial64: Option<u64>) -> Option<String> {
    // Only trust the long form when it extends the short one Windows shows everywhere else.
    let long = serial64.filter(|s| *s as u32 == serial32 && *s != 0);
    match (filesystem.to_ascii_uppercase().as_str(), long) {
        ("NTFS", Some(s)) => Some(format!("ntfs:{s:016X}")),
        ("REFS", Some(s)) => Some(format!("refs:{s:016X}")),
        _ if serial32 == 0 => None,
        ("FAT" | "FAT12" | "FAT16" | "FAT32" | "EXFAT", _) => Some(format!(
            "fat:{:04X}-{:04X}",
            serial32 >> 16,
            serial32 & 0xFFFF
        )),
        _ => Some(format!("win:{serial32:08X}")),
    }
}

/// The ID for a network share from its mount source: `//user@nas/Media`, `\\nas\Media`,
/// `nas:/volume1/Media`. The login is dropped: it is not part of what the share is.
pub fn from_share(source: &str) -> Option<String> {
    let s = source.replace('\\', "/");
    let s = s.strip_prefix("//?/UNC/").unwrap_or(&s);
    let windows_style = s.starts_with("//") || source.starts_with(r"\\?\UNC\");
    let s = s.trim_matches('/');
    let (host, path) = if windows_style {
        s.split_once('/')?
    } else {
        s.split_once(":/")?
    };
    let host = host.rsplit('@').next()?.to_lowercase();
    // SMB share names ignore case; NFS exports are paths and do not.
    let path = if windows_style {
        path.to_lowercase()
    } else {
        path.to_string()
    };
    (!host.is_empty() && !path.is_empty()).then(|| format!("share:{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Milestone 2, volume identity: an external drive is recognised on any machine.
    #[test]
    fn windows_and_linux_agree_on_ntfs_and_fat() {
        assert_eq!(
            from_serial("NTFS", 0x9ABC_DEF0, Some(0x1234_5678_9ABC_DEF0)),
            from_uuid_name("123456789ABCDEF0")
        );
        assert_eq!(
            from_serial("exFAT", 0x1234_ABCD, None),
            from_uuid_name("1234-ABCD")
        );
        assert_eq!(
            from_serial("FAT32", 0x0000_0001, Some(1)).as_deref(),
            Some("fat:0000-0001")
        );
    }

    #[test]
    fn a_long_serial_that_does_not_extend_the_short_one_is_not_used() {
        assert_eq!(
            from_serial("NTFS", 7, Some(0x1_0000_0008)).as_deref(),
            Some("win:00000007")
        );
        assert_eq!(from_serial("NTFS", 0, None), None);
    }

    #[test]
    fn other_uuids_are_lower_case_whoever_reports_them() {
        assert_eq!(
            from_uuid_name("F3CF5C0F-78DA-4593-BDD2-35911D4AA155").as_deref(),
            Some("uuid:f3cf5c0f-78da-4593-bdd2-35911d4aa155")
        );
        assert_eq!(from_uuid_name(""), None);
    }

    #[test]
    fn a_share_is_the_same_from_every_os_and_never_holds_a_login() {
        let want = Some("share:nas/media".to_string());
        assert_eq!(from_share(r"\\NAS\Media"), want);
        assert_eq!(from_share(r"\\?\UNC\NAS\Media\"), want);
        assert_eq!(from_share("//dani@nas/Media"), want);
        assert_eq!(from_share("//dani:secret@nas/Media"), want);
        assert_eq!(
            from_share("nas:/volume1/Media").as_deref(),
            Some("share:nas/volume1/Media")
        );
        assert_eq!(from_share("tmpfs"), None);
    }
}
