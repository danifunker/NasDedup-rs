//! Everything that differs by operating system: file metadata beyond what `std`
//! exposes portably, volume identity, and opening a file for reading without
//! side effects.
//!
//! All OS-specific code lives here (`unix.rs`, `windows.rs`, `sync.rs`); the
//! scanner sees only [`FileMeta`], [`VolumeInfo`] and [`SyncRoot`]. How a volume
//! gets its ID is in `identity.rs`. Nothing here follows a symlink or a
//! junction, and nothing opens a file for writing.

use std::path::{Path, PathBuf};

pub mod confine;
mod identity;
mod listing;
#[cfg(any(target_os = "linux", test))]
mod mountinfo;
mod names;
mod program;
mod space;
mod sync;

pub use listing::{list, Listed, Listing};
pub use names::{from_text as name_from_text, to_text as name_to_text};
pub use program::run_lines;
pub use space::{candidates as space_candidates, Candidate, Measure};
pub use sync::{is_within, marked, sync_roots, synced_at, SyncRoot};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

/// What to scan for all of this computer when the user chose `/`, and what under it to leave out.
/// A scan stays on one volume, and `/` alone is not where a Mac has its users' files. External
/// drives, network shares and what belongs to the system are not in it. Any other folder is itself.
pub fn own_disks(folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    match folder == Path::new("/") {
        true => imp::own_disks(),
        false => (vec![folder.to_path_buf()], Vec::new()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symlink, junction or other reparse point. Recorded, never followed.
    Symlink,
    /// Devices, sockets, FIFOs.
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Dir => "dir",
            Kind::Symlink => "symlink",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub kind: Kind,
    pub size: u64,
    /// Bytes allocated on disk, so sparse and compressed files do not mislead.
    pub allocated: Option<u64>,
    pub mtime_ns: i64,
    /// Status-change time (Unix ctime, NTFS ChangeTime); `None` when the OS would not say.
    pub ctime_ns: Option<i64>,
    /// When it was put where it is; `None` where the file system or the kernel does not say.
    pub created_ns: Option<i64>,
    /// The file's ID within its volume (inode number, NTFS file index), as hex.
    pub file_id: Option<String>,
    pub nlink: Option<u64>,
    /// The raw owner ID, a Unix UID or a Windows SID; [`account_name`] names it.
    pub owner: Option<String>,
    /// The file system it is on; a change below the scan root marks a mount point. On macOS only
    /// folders say it.
    pub dev: Option<u64>,
    /// A cloud-only placeholder (iCloud, OneDrive). Its content must never be read.
    pub placeholder: bool,
}

#[derive(Debug, Clone)]
pub struct VolumeInfo {
    /// The volume's own ID; `None` when this platform's lookup found nothing.
    pub volume_id: Option<String>,
    pub mount_root: PathBuf,
    /// Where `mount_root` is inside the volume, `/`-separated; empty when all of it is mounted.
    /// Each share of a Synology is a Btrfs subvolume of one volume, mounted on its own.
    pub prefix: String,
    pub label: Option<String>,
    pub filesystem: Option<String>,
    pub capacity: Option<u64>,
    pub free: Option<u64>,
}

impl VolumeInfo {
    /// `path` as the index stores it: relative to the volume, whatever part of it is mounted here.
    pub fn relative(&self, path: &Path) -> String {
        let rel = relative(&self.mount_root, path);
        match (self.prefix.is_empty(), rel.is_empty()) {
            (true, _) => rel,
            (_, true) => self.prefix.clone(),
            _ => format!("{}/{rel}", self.prefix),
        }
    }

    /// Whether a file's ID stays its own. FAT has none: what the system reports there is the place
    /// of its folder entry (Windows) or made up at each mount (Linux).
    pub fn keeps_file_ids(&self) -> bool {
        let fs = self.filesystem.as_deref().unwrap_or("").to_lowercase();
        !(fs.starts_with("fat") || ["exfat", "vfat", "msdos"].contains(&fs.as_str()))
    }

    /// Whether `path` is all of this volume, and not just all of the part that is mounted here.
    pub fn is_all(&self, path: &Path) -> bool {
        self.prefix.is_empty() && path == self.mount_root
    }

    /// What `path`, which was reached through `other`, is called through this mount, when both
    /// are parts of one volume and this one shows it.
    pub fn name_here(&self, other: &VolumeInfo, path: &Path) -> Option<PathBuf> {
        let same = self.volume_id.is_some() && self.volume_id == other.volume_id;
        same.then(|| self.locate(&other.relative(path))).flatten()
    }

    /// Where a stored path is on this machine, or `None` when that part is not mounted here.
    pub fn locate(&self, stored: &str) -> Option<PathBuf> {
        let rel = if self.prefix.is_empty() {
            stored
        } else {
            let rest = stored.strip_prefix(self.prefix.as_str())?;
            if !rest.is_empty() && !rest.starts_with('/') {
                return None;
            }
            rest
        };
        let mut out = self.mount_root.clone();
        out.extend(rel.split('/').filter(|p| !p.is_empty()).map(name_from_text));
        Some(out)
    }
}

/// Metadata for one path, never following a link.
pub fn stat(path: &Path) -> std::io::Result<FileMeta> {
    imp::stat(path)
}

/// Open for reading only, without updating the access time where the OS allows.
pub fn open_read(path: &Path) -> std::io::Result<std::fs::File> {
    imp::open_read(path)
}

/// Have the next read of a file come from the disk and not from memory, where a system can be asked
/// for that by a program without rights.
pub fn forget_cached(path: &Path) {
    #[cfg(target_os = "linux")]
    if let Ok(file) = open_read(path) {
        use std::os::fd::AsRawFd;
        // SAFETY: an open file of ours; it only gives advice.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
}

/// Whether reading failed because of the disk or what is on it, and not since somebody has the
/// file locked or it may not be read.
pub fn is_disk_error(e: &std::io::Error) -> bool {
    match e.raw_os_error() {
        // EIO, which is also what a file system says whose checksum does not fit.
        #[cfg(unix)]
        Some(code) => code == libc::EIO,
        // CRC, SECTOR_NOT_FOUND, DATA_CHECKSUM_ERROR, IO_DEVICE, FILE_CORRUPT, DISK_CORRUPT.
        #[cfg(windows)]
        Some(code) => matches!(code, 23 | 27 | 323 | 1117 | 1392 | 1393),
        _ => false,
    }
}

/// Put the calling thread, and only it, behind everything else the machine is doing, for
/// CPU and for disk. There is no way back on some systems, so use a thread of the scan's own.
pub fn lower_thread_priority() -> std::io::Result<()> {
    imp::lower_thread_priority()
}

/// The volume holding `path`, which must already be canonical.
pub fn volume_info(path: &Path) -> std::io::Result<VolumeInfo> {
    imp::volume_info(path)
}

/// The wall clock where this machine is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl LocalTime {
    /// Seconds from the start of 1970 to what the clock on the wall shows, as if no clock were
    /// ever changed. Not the time itself: only good to compare with another such.
    pub fn wall_seconds(&self) -> i64 {
        // Counting years from March puts the leap day at a year's end.
        let (y, m) = (self.year as i64, self.month as i64);
        let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
        let leap_days = y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
        let days = y * 365 + leap_days + (m * 153 + 2) / 5 + self.day as i64 - 1 - 719_468;
        days * 86_400 + (self.hour as i64 * 60 + self.minute as i64) * 60 + self.second as i64
    }
}

impl std::fmt::Display for LocalTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (y, m, d) = (self.year, self.month, self.day);
        write!(
            f,
            "{y:04}-{m:02}-{d:02} {:02}:{:02}",
            self.hour, self.minute
        )
    }
}

pub fn local_time() -> LocalTime {
    imp::local_time()
}

/// What the clock on the wall showed, or will show, at a moment in Unix seconds.
pub fn local_time_at(unix: i64) -> LocalTime {
    imp::local_time_at(unix)
}

/// The number of the user this runs as, where users have one.
pub fn user_id() -> Option<u32> {
    #[cfg(unix)]
    // SAFETY: a plain query.
    return Some(unsafe { libc::getuid() });
    #[cfg(not(unix))]
    None
}

/// Whether this process runs as root, on systems that have one.
pub fn is_root() -> bool {
    #[cfg(unix)]
    // SAFETY: a plain call.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

/// The memory this program has now, and the most it ever had, in bytes; where that is easily known.
pub fn memory() -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        // Not one of the user's files: what the kernel says of us.
        #[allow(clippy::disallowed_methods)]
        let said = std::fs::read_to_string("/proc/self/status").ok()?;
        let of = |name: &str| {
            let line = said.lines().find_map(|l| l.strip_prefix(name))?;
            let kb: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
            Some(kb << 10)
        };
        Some((of("VmRSS:")?, of("VmHWM:")?))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Whether the user let this program read everything (Full Disk Access). `None` where a system has
/// no such thing, or it cannot be told. Asking opens no window. `NASDEDUP_FULL_ACCESS` (`yes` or
/// `no`) answers instead, to try what depends on it.
pub fn full_access() -> Option<bool> {
    match std::env::var("NASDEDUP_FULL_ACCESS").as_deref() {
        Ok("yes") => return Some(true),
        Ok("no") => return Some(false),
        _ => {}
    }
    #[cfg(target_os = "macos")]
    {
        // The system's own list of such rights: there on every Mac, and readable only with this one.
        let list = "Library/Application Support/com.apple.TCC/TCC.db";
        let own = std::env::var_os("HOME").map(|h| Path::new(&h).join(list));
        let all = own.into_iter().chain([Path::new("/").join(list)]);
        for path in all {
            match open_read(&path) {
                Ok(_) => return Some(true),
                Err(e) if e.raw_os_error() == Some(libc::EPERM) => return Some(false),
                Err(_) => {}
            }
        }
    }
    None
}

/// Whether a path is on another machine. Quick, also when that machine is not there.
pub fn is_network(path: &Path) -> bool {
    imp::is_network(path)
}

/// The account an owner ID belongs to on this machine, or `None` when it has no name here.
pub fn account_name(owner_id: &str) -> Option<String> {
    imp::account_name(owner_id)
}

/// The volumes connected to this machine now, with an entry for every part of one that is mounted
/// on its own: in a container that is given shares, none of them is the volume. Drives with no
/// medium, and network shares on Windows (asking a dead one can take a minute), are left out.
pub fn mounted_parts() -> Vec<VolumeInfo> {
    let roots = imp::mount_roots().into_iter();
    let found = roots.filter_map(|root| volume_info(&root).ok());
    found.filter(|v| v.volume_id.is_some()).collect()
}

/// The device a directory entry's metadata is on; `None` where reparse points mark mounts instead.
pub fn metadata_dev(md: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(md.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

/// Canonicalize, without the `\\?\` prefix Windows adds to ordinary drive paths.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if rest.as_bytes().get(1) == Some(&b':') {
                return Ok(PathBuf::from(rest));
            }
            if let Some(share) = rest.strip_prefix(r"UNC\") {
                return Ok(PathBuf::from(format!(r"\\{share}")));
            }
        }
    }
    Ok(p)
}

/// A path as rules and reports see it: `/` separators on every platform.
pub fn slashed(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

/// `path` relative to `root`, `/`-separated; the root itself is the empty string.
pub fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| name_to_text(c.as_os_str()))
        .collect::<Vec<_>>()
        .join("/")
}

pub fn hostname() -> String {
    for var in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(h) = std::env::var(var) {
            if !h.trim().is_empty() {
                return h.trim().to_string();
            }
        }
    }
    imp::hostname().unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_reports_a_file_with_an_id_and_does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        std::fs::write(&f, b"hello").unwrap();
        let m = stat(&f).unwrap();
        assert_eq!(m.kind, Kind::File);
        assert_eq!(m.size, 5);
        assert!(m.file_id.is_some());
        assert!(!m.placeholder);
        assert_eq!(stat(dir.path()).unwrap().kind, Kind::Dir);
    }

    #[test]
    fn the_clock_on_the_wall_counts_every_day_once() {
        let at = |year, month, day| LocalTime {
            year,
            month,
            day,
            ..LocalTime::default()
        };
        assert_eq!(at(1970, 1, 1).wall_seconds(), 0);
        assert_eq!(at(2026, 12, 22).wall_seconds(), 1_797_897_600);
        for (a, b) in [
            (at(2028, 2, 28), at(2028, 2, 29)),
            (at(2028, 2, 29), at(2028, 3, 1)),
            (at(2026, 12, 31), at(2027, 1, 1)),
        ] {
            assert_eq!(b.wall_seconds() - a.wall_seconds(), 86_400);
        }
    }

    // Whichever it is: that it cannot be told would mean the user is never told.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_says_whether_everything_may_be_read() {
        assert!(full_access().is_some());
    }

    // Between the look at a file and its opening, someone may have put a link in its place.
    #[cfg(unix)]
    #[test]
    fn a_link_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("a"), dir.path().join("link"));
        std::fs::write(&file, b"x").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(open_read(&file).is_ok());
        assert!(open_read(&link).is_err());
    }

    // Two Macs both called "unknown" could not be told apart.
    #[test]
    fn this_machine_has_a_name() {
        assert!(imp::hostname().is_some_and(|n| !n.is_empty()));
    }

    #[test]
    fn a_time_no_calendar_reaches_is_not_a_crash() {
        #[cfg(unix)]
        assert_eq!(unix::nanoseconds(i64::MAX / 1000, 1), i64::MAX);
        for fs in ["FAT32", "exFAT", "vfat", "msdos"] {
            let mut v = volume_info(&canonical(Path::new(".")).unwrap()).unwrap();
            v.filesystem = Some(fs.into());
            assert!(!v.keeps_file_ids(), "{fs}");
        }
    }

    #[test]
    fn hard_links_share_a_file_id() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"x").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let (ma, mb) = (stat(&a).unwrap(), stat(&b).unwrap());
        assert_eq!(ma.file_id, mb.file_id);
        assert_eq!(ma.nlink, Some(2));
    }

    #[test]
    fn the_volume_root_contains_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let c = canonical(dir.path()).unwrap();
        let v = volume_info(&c).unwrap();
        assert!(c.starts_with(&v.mount_root));
        assert!(v.capacity.unwrap_or(1) > 0);
        assert_eq!(v.locate(&v.relative(&c)).as_deref(), Some(c.as_path()));
        let again = volume_info(&v.mount_root).unwrap();
        assert_eq!(again.volume_id, v.volume_id);
    }

    #[test]
    fn a_mounted_part_of_a_volume_keeps_the_volumes_own_paths() {
        let media = VolumeInfo {
            volume_id: None,
            mount_root: PathBuf::from("/shares/Media"),
            prefix: "@syno/Media".into(),
            label: None,
            filesystem: None,
            capacity: None,
            free: None,
        };
        let root = Path::new("/shares/Media");
        assert_eq!(media.relative(root), "@syno/Media");
        assert_eq!(media.relative(&root.join("a").join("b")), "@syno/Media/a/b");
        assert_eq!(media.locate("@syno/Media/a"), Some(root.join("a")));
        assert_eq!(media.locate("@syno/Media"), Some(root.to_path_buf()));
        assert_eq!(media.locate("@syno/MediaOther/a"), None);
        assert_eq!(media.locate("@syno/Software/a"), None);
        // A folder of a share that is also mounted by itself, as the data folder may be.
        let id = |v: &VolumeInfo| VolumeInfo {
            volume_id: Some("uuid:1".into()),
            ..v.clone()
        };
        let data = VolumeInfo {
            mount_root: PathBuf::from("/data"),
            prefix: "@syno/Media/hub/data".into(),
            ..id(&media)
        };
        let db = Path::new("/data/agent.db");
        let there = id(&media).name_here(&data, db);
        assert_eq!(there, Some(root.join("hub/data/agent.db")));
        assert_eq!(media.name_here(&data, db), None, "no ID, no telling");
        // One share leaves the rest of the volume's space unseen, not unexplained.
        assert!(!media.is_all(root));
        let all = VolumeInfo {
            prefix: String::new(),
            ..media
        };
        assert!(all.is_all(root) && !all.is_all(&root.join("a")));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn the_volume_a_path_is_on_is_listed_as_connected() {
        let here = canonical(&std::env::current_dir().unwrap()).unwrap();
        let v = volume_info(&here).unwrap();
        // An overlay or a 9p mount has no ID of its own and is not listed.
        if v.volume_id.is_some() {
            assert!(mounted_parts().iter().any(|m| m.volume_id == v.volume_id));
        }
    }

    // Milestone 2, low CPU and I/O priority: the OS accepts it, for this thread alone.
    #[test]
    fn a_thread_can_lower_its_own_priority() {
        std::thread::spawn(|| lower_thread_priority().unwrap())
            .join()
            .unwrap();
        std::thread::spawn(|| lower_thread_priority().unwrap())
            .join()
            .unwrap();
    }

    // Milestone 2, owners: a file we made has an owner, and the owner has a name.
    #[test]
    fn a_files_owner_has_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a");
        std::fs::write(&f, b"x").unwrap();
        let owner = stat(&f).unwrap().owner.expect("an owner");
        // A container may run as a UID nobody named.
        if cfg!(windows) || owner == "0" {
            assert!(!account_name(&owner).unwrap().is_empty());
        }
        assert_eq!(account_name("S-1-5-21-1-2-3-4567"), None);
        assert_eq!(account_name("not an id"), None);
    }

    #[test]
    fn relative_paths_use_forward_slashes() {
        let root = Path::new("/vol");
        assert_eq!(relative(root, Path::new("/vol")), "");
        assert_eq!(relative(root, &root.join("a").join("b")), "a/b");
    }
}
