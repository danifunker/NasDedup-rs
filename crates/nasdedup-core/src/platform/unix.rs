//! Unix (Linux, macOS) side of the platform layer.
//!
//! Volume identity (IDs are described in `identity.rs`):
//!
//! - **Linux** finds the mount in `/proc/self/mountinfo` and asks the filesystem
//!   itself for its UUID, which works inside a container where `/dev/disk` is
//!   absent: Btrfs on any kernel, ext and XFS from Linux 6.9. Otherwise it looks
//!   the device up in `/dev/disk/by-uuid`.
//! - **macOS** asks `getattrlist` for the volume UUID. `/Users` and `/Applications`
//!   are folders of the Data volume shown under `/`, so paths found that way are
//!   stored as the Data volume has them.
//!
//! macOS also says all there is to know of a whole folder's files at once (`list_at_once`).
//!
//! A mount with neither falls back to the scanner's ID, made of the machine and the
//! mount point, which survives a reboot but is not recognised on another machine.

use std::ffi::CString;
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use super::mountinfo::{self, Mount};
use super::{identity, FileMeta, Kind, VolumeInfo};

pub fn stat(path: &Path) -> io::Result<FileMeta> {
    let m = fs::symlink_metadata(path)?;
    let ft = m.file_type();
    let kind = if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    };
    Ok(FileMeta {
        kind,
        size: m.len(),
        allocated: Some(m.blocks() * 512),
        mtime_ns: nanoseconds(m.mtime(), m.mtime_nsec()),
        ctime_ns: Some(nanoseconds(m.ctime(), m.ctime_nsec())),
        created_ns: m.created().ok().and_then(since_1970),
        file_id: Some(format!("{:x}", m.ino())),
        nlink: Some(m.nlink()),
        owner: Some(m.uid().to_string()),
        dev: device(path, &m),
        placeholder: is_placeholder(&m),
    })
}

#[cfg(not(target_os = "macos"))]
pub fn list_at_once(_dir: &Path) -> io::Result<Option<super::Listing>> {
    Ok(None)
}

/// A folder's names with all there is to know of its files. `None` where the file system does not
/// answer that. Of a file with several names nothing is said, nor of folders and links.
#[cfg(target_os = "macos")]
pub fn list_at_once(dir: &Path) -> io::Result<Option<super::Listing>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::OpenOptionsExt;

    const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
        | ATTR_CMN_ERROR
        | libc::ATTR_CMN_NAME
        | libc::ATTR_CMN_OBJTYPE
        | libc::ATTR_CMN_CRTIME
        | libc::ATTR_CMN_MODTIME
        | libc::ATTR_CMN_CHGTIME
        | libc::ATTR_CMN_OWNERID
        | libc::ATTR_CMN_FLAGS
        | libc::ATTR_CMN_FILEID;
    const OF_FILES: u32 =
        libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
    const ATTR_CMN_ERROR: u32 = 0x2000_0000;
    const REGULAR: u32 = 1;

    /// Reads one entry's fields, which follow each other in the order of their bits.
    struct Fields<'a>(&'a [u8]);
    impl Fields<'_> {
        fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
            let (head, rest) = self.0.split_first_chunk::<N>()?;
            self.0 = rest;
            Some(*head)
        }
        fn u32(&mut self) -> Option<u32> {
            self.take().map(u32::from_ne_bytes)
        }
        fn i64(&mut self) -> Option<i64> {
            self.take().map(i64::from_ne_bytes)
        }
        fn time(&mut self) -> Option<i64> {
            Some(nanoseconds(self.i64()?, self.i64()?))
        }
    }

    /// The name, and the file if it is an ordinary one and all of it is there.
    fn entry(all: &[u8]) -> Option<(Vec<u8>, Option<FileMeta>)> {
        let mut f = Fields(all);
        let (common, _, _) = (f.u32()?, f.u32()?, f.u32()?);
        let (file, _) = (f.u32()?, f.u32()?);
        if common & ATTR_CMN_ERROR != 0 {
            f.u32()?;
        }
        if common & libc::ATTR_CMN_NAME == 0 {
            return None;
        }
        // Where the name is, from here.
        let here = all.len() - f.0.len();
        let (offset, long) = (f.u32()? as i32, f.u32()? as usize);
        let start = here.checked_add_signed(offset as isize)?;
        let name = all.get(start..start.checked_add(long)?)?;
        let name = name.strip_suffix(&[0]).unwrap_or(name).to_vec();
        let not_told = ATTR_CMN_ERROR | libc::ATTR_CMN_RETURNED_ATTRS;
        let whole = common | not_told == COMMON && file == OF_FILES;
        if !whole {
            return Some((name, None));
        }
        let mut told = || {
            let kind = f.u32()?;
            let (created, mtime_ns, ctime) = (f.time()?, f.time()?, f.time()?);
            let (owner, flags, id) = (f.u32()?, f.u32()?, f.i64()?);
            let (links, allocated, size) = (f.u32()?, f.i64()?, f.i64()?);
            let file = kind == REGULAR && links == 1;
            file.then(|| FileMeta {
                kind: Kind::File,
                size: size as u64,
                allocated: Some(allocated as u64),
                mtime_ns,
                ctime_ns: Some(ctime),
                created_ns: Some(created).filter(|ns| *ns > 0),
                file_id: Some(format!("{:x}", id as u64)),
                nlink: Some(1),
                owner: Some(owner.to_string()),
                dev: None,
                placeholder: flags & SF_DATALESS != 0,
            })
        };
        let meta = told();
        Some((name, meta))
    }

    // It lists the folder itself, and reads no file.
    #[allow(clippy::disallowed_methods)]
    let folder = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    // SAFETY: a zeroed attrlist asks for nothing; the fields below are the whole request.
    let mut want: libc::attrlist = unsafe { std::mem::zeroed() };
    want.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    want.commonattr = COMMON;
    want.fileattr = OF_FILES;
    let mut answer = vec![0u8; 64 << 10];
    let (mut entries, mut errors) = (Vec::new(), Vec::new());
    loop {
        // SAFETY: every pointer is live and the buffer's size is passed alongside.
        let count = unsafe {
            libc::getattrlistbulk(
                folder.as_raw_fd(),
                (&mut want as *mut libc::attrlist).cast(),
                answer.as_mut_ptr().cast(),
                answer.len(),
                0,
            )
        };
        if count == 0 {
            return Ok(Some(super::Listing { entries, errors }));
        }
        if count < 0 {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ENOTSUP | libc::EINVAL | libc::ENOTTY) if entries.is_empty() => {
                    return Ok(None)
                }
                _ if entries.is_empty() => return Err(e),
                _ => errors.push(e),
            }
            return Ok(Some(super::Listing { entries, errors }));
        }
        let mut rest = &answer[..];
        for _ in 0..count {
            let long = rest.first_chunk().map(|l| u32::from_ne_bytes(*l) as usize);
            let one = long.and_then(|l| rest.get(4..l).zip(rest.get(l..)));
            let Some((name, meta)) = one.and_then(|(one, after)| {
                rest = after;
                entry(one)
            }) else {
                // Nothing after it could be trusted: ask in the way that always works.
                return Ok(None);
            };
            entries.push(super::Listed {
                name: std::ffi::OsString::from_vec(name),
                whole: meta.is_some(),
                meta,
            });
        }
    }
}

fn since_1970(t: std::time::SystemTime) -> Option<i64> {
    let after = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    // Some file systems have the field and leave it at zero.
    i64::try_from(after.as_nanos()).ok().filter(|ns| *ns > 0)
}

#[cfg(not(target_os = "macos"))]
fn device(_path: &Path, m: &Metadata) -> Option<u64> {
    Some(m.dev())
}

// The System and Data volumes of a Mac report one device number between them, so a folder is asked
// for the ID of its file system. Only folders are ever mounted on; for the rest it says nothing.
#[cfg(target_os = "macos")]
fn device(path: &Path, m: &Metadata) -> Option<u64> {
    if !m.is_dir() {
        return None;
    }
    let (_, st) = mounted_at(path)?;
    // SAFETY: an fsid_t is two 32-bit numbers, which libc keeps private; any bits are valid.
    let id: [u32; 2] = unsafe { std::mem::transmute(st.f_fsid) };
    Some(((id[1] as u64) << 32) | id[0] as u64)
}

// A damaged or invented time may lie past the year 2262, where 64 bits of nanoseconds end.
pub(super) fn nanoseconds(seconds: i64, rest: i64) -> i64 {
    seconds.saturating_mul(1_000_000_000).saturating_add(rest)
}

pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: a live buffer; one byte is kept back so that it always ends in a NUL.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    let len = buf.iter().position(|b| *b == 0)?;
    let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
    (rc == 0 && !name.is_empty()).then_some(name)
}

// SF_DATALESS: an iCloud (or other file-provider) file whose content is not on disk.
#[cfg(target_os = "macos")]
fn is_placeholder(m: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    m.st_flags() & SF_DATALESS != 0
}

#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

#[cfg(not(target_os = "macos"))]
fn is_placeholder(_m: &Metadata) -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(clippy::disallowed_methods)]
pub fn open_read(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = |flags| {
        let mut how = fs::OpenOptions::new();
        how.read(true).custom_flags(flags).open(path)
    };
    // O_NOATIME is refused (EPERM) unless we own the file or are root; then read normally.
    match open(libc::O_NOFOLLOW | libc::O_NOATIME) {
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => open(libc::O_NOFOLLOW),
        other => other,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
#[allow(clippy::disallowed_methods)]
pub fn open_read(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut how = fs::OpenOptions::new();
    how.read(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

/// Nice value for a scan: well behind normal work, yet it still moves on a busy machine.
#[cfg(target_os = "linux")]
const SCAN_NICE: libc::c_int = 10;

/// `IOPRIO_PRIO_VALUE(IOPRIO_CLASS_BE, 7)`: last among normal readers. The idle class could
/// starve on a NAS that is never idle, and older kernels keep it for root.
#[cfg(target_os = "linux")]
const SCAN_IOPRIO: libc::c_int = (2 << 13) | 7;

// On Linux both calls act on one thread when given 0, whatever POSIX says about processes.
#[cfg(target_os = "linux")]
pub fn lower_thread_priority() -> io::Result<()> {
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    // SAFETY: plain system calls with integer arguments.
    let io = unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, SCAN_IOPRIO) };
    let io = if io == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    };
    // SAFETY: as above.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, SCAN_NICE) } != 0 {
        return Err(io::Error::last_os_error());
    }
    io
}

// Behind what a person is doing, for CPU and disk. Darwin's background state (PRIO_DARWIN_BG)
// all but stops on a busy Mac: 280 to 410 seconds for a tree this class scans in 17.
#[cfg(target_os = "macos")]
pub fn lower_thread_priority() -> io::Result<()> {
    // SAFETY: a plain call about the calling thread.
    match unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) } {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e)),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn lower_thread_priority() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The accounts of the machine a container runs on, where the container is given them
/// (`docker/compose.yml`): its own do not own the files.
const HOST_ACCOUNTS: &str = "/etc/nas-passwd";

/// The name of an account in a file like `/etc/passwd`.
fn name_in(passwd: &str, uid: libc::uid_t) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let (name, _, id) = (fields.next()?, fields.next()?, fields.next()?);
        (!name.is_empty() && id.parse() == Ok(uid)).then(|| name.to_string())
    })
}

pub fn account_name(owner_id: &str) -> Option<String> {
    let uid: libc::uid_t = owner_id.parse().ok()?;
    // A file of the container's own setup, never a scanned one.
    #[allow(clippy::disallowed_methods)]
    let accounts = std::fs::read_to_string(HOST_ACCOUNTS);
    if let Ok(accounts) = accounts {
        return name_in(&accounts, uid);
    }
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: a zeroed passwd is only read once the call says it filled it in.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer is to a live local buffer whose length is passed alongside.
    let rc = unsafe { libc::getpwuid_r(uid, &mut entry, buf.as_mut_ptr(), buf.len(), &mut found) };
    if rc != 0 || found.is_null() {
        return None;
    }
    // SAFETY: on success `pw_name` is a NUL-terminated string inside `buf`.
    let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
    Some(name.to_string_lossy().into_owned())
}

/// What the OS says about the mount a path is on.
struct Identity {
    volume_id: Option<String>,
    filesystem: Option<String>,
    mount_root: PathBuf,
    prefix: String,
}

/// By `/etc/localtime` or `TZ`, which a container has to be given.
pub fn local_time() -> super::LocalTime {
    local_time_at(crate::scan::now_secs())
}

pub fn local_time_at(unix: i64) -> super::LocalTime {
    let now = unix as libc::time_t;
    // SAFETY: both pointers are to live locals; `tm` is plain data.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    super::LocalTime {
        year: tm.tm_year + 1900,
        month: tm.tm_mon as u32 + 1,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
    }
}

/// By the file system the path is on.
pub fn is_network(path: &Path) -> bool {
    let id = volume_info(path).ok().and_then(|v| v.volume_id);
    id.is_some_and(|id| id.starts_with("share:"))
}

pub fn volume_info(path: &Path) -> io::Result<VolumeInfo> {
    let id = match identify(path) {
        Some(id) => id,
        None => Identity {
            volume_id: None,
            filesystem: None,
            mount_root: highest_on_device(path)?,
            prefix: String::new(),
        },
    };
    let (capacity, free) = match statvfs(&id.mount_root) {
        Ok((c, f)) => (Some(c), Some(f)),
        Err(_) => (None, None),
    };
    Ok(VolumeInfo {
        volume_id: id.volume_id,
        mount_root: id.mount_root,
        prefix: id.prefix,
        label: None,
        filesystem: id.filesystem,
        capacity,
        free,
    })
}

// The highest ancestor still on the same device: the mount root, where nothing says better.
fn highest_on_device(path: &Path) -> io::Result<PathBuf> {
    let dev = fs::metadata(path)?.dev();
    let mut root = path.to_path_buf();
    while let Some(parent) = root.parent() {
        match fs::metadata(parent) {
            Ok(m) if m.dev() == dev => root = parent.to_path_buf(),
            _ => break,
        }
    }
    Ok(root)
}

// Not statvfs, whose block counts have 32 bits here: a share of more than 16 TiB would wrap.
#[cfg(target_os = "macos")]
fn statvfs(path: &Path) -> io::Result<(u64, u64)> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: `c` is a valid path and `st` is a properly sized out-parameter.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = st.f_bsize as u64;
    Ok((st.f_blocks * unit, st.f_bavail * unit))
}

// The statvfs field widths differ by platform, so the casts are not always no-ops.
#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_cast)]
fn statvfs(path: &Path) -> io::Result<(u64, u64)> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized out-parameter.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = st.f_frsize as u64;
    Ok((st.f_blocks as u64 * unit, st.f_bavail as u64 * unit))
}

#[cfg(target_os = "linux")]
fn mounts() -> Vec<Mount> {
    // The kernel's own list, not something a scan found.
    #[allow(clippy::disallowed_methods)]
    let text = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    mountinfo::parse(&text)
}

#[cfg(target_os = "linux")]
fn identify(path: &Path) -> Option<Identity> {
    let mounts = mounts();
    let mount = mountinfo::mount_of(&mounts, path)?;
    let dev = |p: &Path| fs::symlink_metadata(p).ok().map(|m| m.dev());
    let (mount_root, prefix) = mountinfo::part_of(mount, path, dev);
    Some(Identity {
        volume_id: mount_id(mount),
        filesystem: Some(mount.fstype.clone()),
        mount_root,
        prefix,
    })
}

#[cfg(target_os = "linux")]
fn mount_id(mount: &Mount) -> Option<String> {
    match mount.fstype.as_str() {
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" => identity::from_share(&mount.source),
        fstype => {
            fs_uuid(&mount.mount_point, fstype).or_else(|| uuid_of_device(Path::new(&mount.source)))
        }
    }
}

/// `BTRFS_IOC_FS_INFO`: needs no privilege, and has been there since long before the NAS's kernel.
#[cfg(target_os = "linux")]
const BTRFS_IOC_FS_INFO: u32 = 0x8400_941F;

/// `FS_IOC_GETFSUUID`, Linux 6.9 and later.
#[cfg(target_os = "linux")]
const FS_IOC_GETFSUUID: u32 = 0x8011_1500;

// Ask the filesystem for its own UUID. Only kinds that keep it on disk: tmpfs makes one up per mount.
#[cfg(target_os = "linux")]
fn fs_uuid(mount_point: &Path, fstype: &str) -> Option<String> {
    use std::os::fd::AsRawFd;
    let (request, at) = match fstype {
        // struct btrfs_ioctl_fs_info_args: max_id, num_devices (u64 each), then fsid.
        "btrfs" => (BTRFS_IOC_FS_INFO, 16),
        // struct fsuuid2: a length byte, then the UUID.
        "ext2" | "ext3" | "ext4" | "xfs" | "f2fs" => (FS_IOC_GETFSUUID, 1),
        _ => return None,
    };
    let dir = open_read(mount_point).ok()?;
    let mut buf = [0u64; 128];
    // SAFETY: both requests write at most 1024 bytes, which is the size of `buf`.
    let rc = unsafe { libc::ioctl(dir.as_raw_fd(), request as _, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let bytes: Vec<u8> = buf[..5].iter().flat_map(|w| w.to_ne_bytes()).collect();
    if request == FS_IOC_GETFSUUID && bytes[0] != 16 {
        return None;
    }
    let uuid: [u8; 16] = bytes[at..at + 16].try_into().ok()?;
    from_uuid_bytes(uuid)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn from_uuid_bytes(uuid: [u8; 16]) -> Option<String> {
    (uuid != [0; 16])
        .then(|| identity::from_uuid_name(&uuid::Uuid::from_bytes(uuid).to_string()))
        .flatten()
}

#[cfg(target_os = "linux")]
fn uuid_of_device(source: &Path) -> Option<String> {
    if !source.is_absolute() {
        return None;
    }
    let source = fs::canonicalize(source).ok()?;
    for entry in fs::read_dir("/dev/disk/by-uuid").ok()?.flatten() {
        if fs::canonicalize(entry.path()).ok().as_deref() == Some(source.as_path()) {
            return identity::from_uuid_name(&entry.file_name().to_string_lossy());
        }
    }
    None
}

#[cfg(target_os = "linux")]
pub fn mount_roots() -> Vec<PathBuf> {
    mounts()
        .into_iter()
        // Disks and shares; the rest is proc, tmpfs and the like.
        .filter(|m| m.source.starts_with('/') || m.source.contains(":/"))
        .map(|m| m.mount_point)
        // Docker mounts single files (/etc/hosts), which no share of the volume is.
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(target_os = "linux")]
pub fn own_disks() -> (Vec<PathBuf>, Vec<PathBuf>) {
    (mountinfo::own_disks(&mounts(), &built_in), Vec::new())
}

/// Whether a disk is part of the computer. The kernel says of a stick or a card that it is
/// removable, and of what is plugged into a USB or Thunderbolt port that the device is.
#[cfg(target_os = "linux")]
fn built_in(source: &str) -> bool {
    let name = fs::canonicalize(source).ok();
    let name = name.as_deref().and_then(Path::file_name);
    name.is_some_and(|n| built_in_block(&Path::new("/sys/class/block").join(n), 0))
}

#[cfg(target_os = "linux")]
fn built_in_block(block: &Path, depth: u8) -> bool {
    let Ok(at) = fs::canonicalize(block) else {
        return false;
    };
    // An encrypted or joined disk is where the disks it is made of are.
    let parts = fs::read_dir(at.join("slaves")).into_iter().flatten();
    let parts: Vec<PathBuf> = parts.flatten().map(|e| e.path()).collect();
    if !parts.is_empty() {
        return depth < 8 && parts.iter().all(|p| built_in_block(p, depth + 1));
    }
    let says = |folder: &Path| {
        // The kernel's word on a device, not something a scan found.
        #[allow(clippy::disallowed_methods)]
        let said = fs::read_to_string(folder.join("removable")).unwrap_or_default();
        said.trim().to_string()
    };
    !at.ancestors()
        .any(|p| ["1", "removable"].contains(&says(p).as_str()))
}

/// The folders of the Data volume that are shown under `/`, such as `/Users`. The rest is
/// macOS itself, its caches and swap space (`/private`), and every other disk (`/Volumes`).
#[cfg(target_os = "macos")]
pub fn own_disks() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let on = |p: &Path| stat(p).ok().filter(|m| m.kind == Kind::Dir)?.dev;
    let data = on(Path::new("/System/Volumes/Data"));
    let (mut own, mut other) = (Vec::new(), Vec::new());
    for entry in fs::read_dir("/").into_iter().flatten().flatten() {
        let path = entry.path();
        let system = ["Volumes", "private", "cores"].iter();
        let system = system.into_iter().any(|s| path == Path::new("/").join(s));
        match data.is_some() && on(&path) == data && !system {
            true => own.push(path),
            false => other.push(path),
        }
    }
    own.sort();
    match own.is_empty() {
        true => (vec![PathBuf::from("/")], Vec::new()),
        false => (own, other),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn own_disks() -> (Vec<PathBuf>, Vec<PathBuf>) {
    (vec![PathBuf::from("/")], Vec::new())
}

/// Where the file system a path is on is mounted, and what statfs says of it.
#[cfg(target_os = "macos")]
fn mounted_at(path: &Path) -> Option<(PathBuf, libc::statfs)> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a valid path and `st` is a properly sized out-parameter.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((PathBuf::from(text(&st.f_mntonname)), st))
}

#[cfg(target_os = "macos")]
fn text(field: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = field.iter().map(|c| *c as u8).collect();
    let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}

#[cfg(target_os = "macos")]
fn identify(path: &Path) -> Option<Identity> {
    let (mount_point, st) = mounted_at(path)?;
    let fstype = text(&st.f_fstypename);
    let volume_id = match fstype.as_str() {
        "smbfs" | "nfs" | "afpfs" => identity::from_share(&text(&st.f_mntfromname)),
        _ => volume_uuid(&mount_point),
    };
    let (mount_root, prefix) = if path.starts_with(&mount_point) {
        (mount_point, String::new())
    } else {
        // Reached through a firmlink: `/Users` is `Users` on the Data volume. The device number is
        // no guide here, since the folders above may have the same one on the System volume.
        let same = |p: &&Path| mounted_at(p).is_some_and(|(at, _)| at == mount_point);
        let shown_at = path.ancestors().take_while(same).last()?.to_path_buf();
        let prefix = super::relative(Path::new("/"), &shown_at);
        (shown_at, prefix)
    };
    Some(Identity {
        volume_id,
        filesystem: Some(fstype),
        mount_root,
        prefix,
    })
}

#[cfg(target_os = "macos")]
fn volume_uuid(mount_point: &Path) -> Option<String> {
    #[repr(C)]
    struct Reply {
        length: u32,
        uuid: [u8; 16],
    }
    let c = CString::new(mount_point.as_os_str().as_bytes()).ok()?;
    // SAFETY: a zeroed attrlist asks for nothing; the fields below are the whole request.
    let mut want: libc::attrlist = unsafe { std::mem::zeroed() };
    want.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    want.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID;
    let mut reply = Reply {
        length: 0,
        uuid: [0; 16],
    };
    // SAFETY: every pointer is live and the reply's size is passed alongside.
    let rc = unsafe {
        libc::getattrlist(
            c.as_ptr(),
            (&mut want as *mut libc::attrlist).cast(),
            (&mut reply as *mut Reply).cast(),
            std::mem::size_of::<Reply>(),
            0,
        )
    };
    (rc == 0 && reply.length as usize == std::mem::size_of::<Reply>())
        .then(|| from_uuid_bytes(reply.uuid))
        .flatten()
}

#[cfg(target_os = "macos")]
pub fn mount_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/"), PathBuf::from("/System/Volumes/Data")];
    let here = |p: &Path| fs::symlink_metadata(p).ok();
    let around = here(Path::new("/Volumes")).map(|m| m.dev());
    // The startup disk is a link here, and a folder left behind by a drive is not a volume.
    let mounted = |p: &PathBuf| here(p).is_some_and(|m| m.is_dir() && Some(m.dev()) != around);
    if let Ok(volumes) = fs::read_dir("/Volumes") {
        roots.extend(volumes.flatten().map(|e| e.path()).filter(mounted));
    }
    roots
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn identify(_path: &Path) -> Option<Identity> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn mount_roots() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    // Everything on this computer: a scan of `/` alone has no file of any user in it.
    #[test]
    fn all_of_a_mac_is_its_users_files_and_no_other_disk() {
        let (own, other) = own_disks();
        assert!(own.contains(&"/Users".into()), "{own:?}");
        assert!(own.contains(&"/Applications".into()), "{own:?}");
        for system in ["/Volumes", "/System", "/private", "/usr"] {
            assert!(other.contains(&system.into()), "{system} {other:?}");
        }
    }

    // A scan stays on its volume by the device number, so System and Data must differ in it, or
    // a scan of `/` would list everything on Data twice under the wrong volume.
    #[test]
    fn the_system_and_data_volumes_are_told_apart() {
        let paths = [
            "/",
            "/private",
            "/private/var",
            "/Users",
            "/System/Volumes/Data",
        ];
        let look = |p: &str| {
            let path = Path::new(p);
            let v = volume_info(path).unwrap();
            let dev = stat(path).unwrap().dev;
            (p.to_string(), dev, v.volume_id, v.mount_root, v.prefix)
        };
        let all = paths.map(look);
        let (system, users, data) = (&all[0], &all[3], &all[4]);
        assert!(system.2.is_some() && data.2.is_some(), "{all:#?}");
        assert_ne!(system.2, data.2, "{all:#?}");
        assert_eq!(users.2, data.2, "{all:#?}");
        assert_eq!(users.4, "Users", "{all:#?}");
        assert_ne!(system.1, data.1, "{all:#?}");
        assert_eq!(users.1, data.1, "{all:#?}");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn all_of_this_computer_has_its_root_and_only_folders() {
        let (own, _) = own_disks();
        assert_eq!(own[0], Path::new("/"));
        assert!(own.iter().all(|p| p.is_dir()), "{own:?}");
    }

    // Milestone 2, volume identity in a container: the ioctl and the device lookup must agree.
    #[test]
    fn the_filesystem_and_dev_disk_give_the_same_id() {
        let mut compared = 0;
        for m in mounts() {
            let (asked, looked_up) = (
                fs_uuid(&m.mount_point, &m.fstype),
                uuid_of_device(Path::new(&m.source)),
            );
            if let (Some(a), Some(b)) = (asked, looked_up) {
                assert_eq!(a, b, "{m:?}");
                compared += 1;
            }
        }
        println!("compared {compared} mounts");
    }

    // Read back from the kernel, and from a second thread to show it was not touched.
    #[test]
    fn lower_priority_covers_cpu_and_disk_and_stays_on_its_thread() {
        // SAFETY: plain system calls with integer arguments.
        let current = || unsafe {
            (
                libc::getpriority(libc::PRIO_PROCESS, 0),
                libc::syscall(libc::SYS_ioprio_get, 1, 0) as libc::c_int,
            )
        };
        let before = std::thread::spawn(current).join().unwrap();
        let lowered = std::thread::spawn(move || {
            lower_thread_priority().unwrap();
            current()
        });
        assert_eq!(lowered.join().unwrap(), (SCAN_NICE, SCAN_IOPRIO));
        assert_eq!(std::thread::spawn(current).join().unwrap(), before);
    }

    #[test]
    fn a_tmpfs_has_no_id() {
        assert_eq!(fs_uuid(Path::new("/dev/shm"), "tmpfs"), None);
    }

    #[test]
    fn an_account_is_found_by_its_number() {
        let passwd =
            "root:x:0:0::/root:/bin/sh\nbroken\ndani:x:1030:100:D:/var/x:/bin/sh\n:x:7:7::/:";
        assert_eq!(name_in(passwd, 1030).as_deref(), Some("dani"));
        assert_eq!(name_in(passwd, 0).as_deref(), Some("root"));
        assert_eq!((name_in(passwd, 100), name_in(passwd, 7)), (None, None));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_priority {
    use super::*;

    // Milestone 2, low CPU and I/O priority: read back from the system, on its own thread alone.
    #[test]
    fn a_scan_is_behind_what_a_person_does_and_not_in_the_background() {
        // SAFETY: plain calls about the calling thread, into a local.
        let current = || unsafe {
            let (mut class, mut relative) = (libc::qos_class_t::QOS_CLASS_UNSPECIFIED, 0);
            let rc =
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative);
            assert_eq!(rc, 0);
            class as u32
        };
        let before = std::thread::spawn(current).join().unwrap();
        let lowered = std::thread::spawn(move || {
            lower_thread_priority().unwrap();
            current()
        });
        let utility = libc::qos_class_t::QOS_CLASS_UTILITY as u32;
        assert_eq!(lowered.join().unwrap(), utility);
        assert_eq!(std::thread::spawn(current).join().unwrap(), before);
    }
}
