//! `/proc/self/mountinfo`, as much of it as volume identity needs. Pure parsing,
//! so it is tested on every platform.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// The folder of the filesystem that is mounted: `/` for a whole one, a Btrfs
    /// subvolume or a bind-mounted folder otherwise.
    pub root: String,
    pub mount_point: PathBuf,
    pub fstype: String,
    pub source: String,
}

/// Every mount, in mount order.
pub fn parse(text: &str) -> Vec<Mount> {
    text.lines().filter_map(parse_line).collect()
}

/// The mount `path` is on: the deepest one above it, and the latest where two share a folder.
pub fn mount_of<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.mount_point))
        .max_by_key(|m| m.mount_point.components().count())
}

fn parse_line(line: &str) -> Option<Mount> {
    let (left, right) = line.split_once(" - ")?;
    let mut left = left.split(' ').skip(3);
    let (root, mount_point) = (left.next()?, left.next()?);
    let mut right = right.split(' ');
    Some(Mount {
        root: unescape(root),
        mount_point: PathBuf::from(unescape(mount_point)),
        fstype: right.next()?.to_string(),
        source: unescape(right.next()?),
    })
}

// The kernel writes space, tab, newline and backslash as three octal digits.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let code = rest
            .get(i + 1..i + 4)
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(c) if c.is_ascii() => {
                out.push(c as char);
                rest = &rest[i + 4..];
            }
            _ => {
                out.push('\\');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAS: &str = "\
620 500 0:70 / / rw,relatime master:1 - overlay overlay rw,lowerdir=/a
700 620 0:36 /@syno/Media /shares/Media ro,nodev shared:5 - btrfs /dev/mapper/vg1-volume_1 ro,subvolid=257
701 620 0:36 /@syno/Software /shares/Software ro,nodev - btrfs /dev/mapper/vg1-volume_1 ro,subvolid=258
702 620 0:36 /@syno/My\\040Games /shares/My\\040Games ro - btrfs /dev/mapper/vg1-volume_1 ro
703 620 8:1 / /mnt/usb rw - vfat /dev/sdb1 rw
704 620 8:2 / /mnt/usb rw - ext4 /dev/sdc1 rw
";

    #[test]
    fn a_path_is_on_the_deepest_and_latest_mount_above_it() {
        let mounts = parse(NAS);
        assert_eq!(mounts.len(), 6);
        let at = |p: &str| mount_of(&mounts, Path::new(p)).unwrap();
        assert_eq!(at("/shares/Media/Films").root, "/@syno/Media");
        assert_eq!(at("/shares/MediaOther").fstype, "overlay");
        assert_eq!(at("/shares/My Games/a").root, "/@syno/My Games");
        assert_eq!(at("/mnt/usb").fstype, "ext4", "mounted over the vfat one");
    }

    #[test]
    fn odd_escapes_and_short_lines_do_not_lose_anything() {
        assert_eq!(unescape(r"a\134b\011c"), "a\\b\tc");
        assert_eq!(unescape(r"end\"), r"end\");
        assert!(parse("garbage\n1 2 3\n").is_empty());
    }
}
