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

/// The root and every other mount on a disk that is part of the computer. Not those where a desktop
/// shows what was plugged in, nor what the system and containers mount for themselves.
pub fn own_disks(mounts: &[Mount], built_in: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    const NOT: [&str; 9] = [
        "/boot",
        "/efi",
        "/run",
        "/media",
        "/snap",
        "/nix",
        "/var/snap",
        "/var/lib",
        "/tmp",
    ];
    let mut sorted: Vec<&Mount> = mounts.iter().collect();
    sorted.sort_by_key(|m| (m.mount_point.components().count(), &m.mount_point));
    let mut out = vec![PathBuf::from("/")];
    // A folder that is mounted a second time elsewhere is one folder.
    let mut seen = Vec::new();
    for m in sorted {
        let at = &m.mount_point;
        // Something may have been mounted over it since.
        if mount_of(mounts, at) != Some(m) || !m.source.starts_with("/dev/") {
            continue;
        }
        let inside = |root: &str| {
            let root = root.trim_end_matches('/');
            m.root
                .strip_prefix(root)
                .is_some_and(|r| r.is_empty() || r.starts_with('/'))
        };
        // Below a Btrfs root each subvolume is apart, so only the very same one is a repetition.
        let again = seen.iter().any(|(source, root): &(&String, &String)| {
            *source == &m.source
                && match m.fstype == "btrfs" {
                    true => *root == &m.root,
                    false => inside(root),
                }
        });
        seen.push((&m.source, &m.root));
        let skip = again
            || at == std::path::Path::new("/")
            || NOT.iter().any(|n| at.starts_with(n))
            || !built_in(&m.source);
        if !skip {
            out.push(at.clone());
        }
    }
    out
}

/// The part of a mount that keeps its own file IDs, and what it is called on the volume. Below
/// one Btrfs mount every subvolume (each share of a Synology) is a device and has IDs of its own.
pub fn part_of(
    mount: &Mount,
    path: &Path,
    dev: impl Fn(&Path) -> Option<u64>,
) -> (PathBuf, String) {
    let root = mount.root.trim_matches('/').to_string();
    let whole = (mount.mount_point.clone(), root.clone());
    let Some(here) = dev(path).filter(|_| mount.fstype == "btrfs") else {
        return whole;
    };
    let mut top = path;
    while top != mount.mount_point {
        match top.parent() {
            Some(above) if dev(above) == Some(here) => top = above,
            _ => break,
        }
    }
    match super::relative(&mount.mount_point, top) {
        below if below.is_empty() => whole,
        below if root.is_empty() => (top.to_path_buf(), below),
        below => (top.to_path_buf(), format!("{root}/{below}")),
    }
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

    // Everything on this computer, but no external drive: another disk in it is part of it.
    #[test]
    fn all_of_a_computer_is_every_disk_in_it_and_none_plugged_in() {
        let mounts = parse(
            "\
1 0 0:30 /@ / rw - btrfs /dev/nvme0n1p2 rw
2 1 0:30 /@home /home rw - btrfs /dev/nvme0n1p2 rw
3 1 8:1 / /mnt/data rw - ext4 /dev/sda1 rw
4 1 8:1 /films /srv/films rw - ext4 /dev/sda1 rw
5 1 8:17 / /mnt/stick rw - ext4 /dev/sdb1 rw
6 1 8:33 / /media/me/CARD rw - vfat /dev/sdc1 rw
7 1 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
8 1 0:5 / /proc rw - proc proc rw
9 1 0:60 / /mnt/nas rw - cifs //nas/Media rw
10 1 7:1 / /snap/core/1 ro - squashfs /dev/loop1 ro
",
        );
        let built_in = |source: &str| source != "/dev/sdb1";
        let own = own_disks(&mounts, &built_in);
        let want = ["/", "/home", "/mnt/data"].map(PathBuf::from);
        assert_eq!(own, want);
    }

    // The whole volume mounted once: each share is a part of its own, named as if mounted alone.
    #[test]
    fn a_share_below_a_btrfs_mount_is_a_part_of_its_own() {
        let line = "9 1 0:36 /@syno /volume1 ro - btrfs /dev/mapper/vg1-volume_1 ro";
        let mount = &parse(line)[0];
        let dev = |p: &Path| {
            Some(if p.starts_with("/volume1/Media") {
                41
            } else {
                40
            })
        };
        let part = |p: &str| part_of(mount, Path::new(p), dev);
        let named = |p: &str, name: &str| (PathBuf::from(p), name.to_string());
        let media = named("/volume1/Media", "@syno/Media");
        assert_eq!(part("/volume1/Media"), media);
        assert_eq!(part("/volume1/Media/Films/a"), media);
        assert_eq!(part("/volume1/plain/folder"), named("/volume1", "@syno"));
        assert_eq!(part("/volume1"), named("/volume1", "@syno"));
        let whole = &parse("9 1 0:36 / /volume1 ro - btrfs /dev/md2 ro")[0];
        let at = part_of(whole, Path::new("/volume1/Media"), dev);
        assert_eq!(at, named("/volume1/Media", "Media"));
    }

    #[test]
    fn odd_escapes_and_short_lines_do_not_lose_anything() {
        assert_eq!(unescape(r"a\134b\011c"), "a\\b\tc");
        assert_eq!(unescape(r"end\"), r"end\");
        assert!(parse("garbage\n1 2 3\n").is_empty());
    }
}
