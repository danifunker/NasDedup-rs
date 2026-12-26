//! Windows side of the platform layer.
//!
//! `stat` opens one handle per path, for metadata and the owner only (so it works
//! on files other processes hold open, and never recalls a cloud placeholder), and reads
//! the file index, link count, ChangeTime and allocated size from it. Reparse
//! points (symlinks, junctions, volume mount points) are opened as themselves
//! and reported as `Kind::Symlink`, so the walker never crosses one.
//!
//! A volume is identified by its serial number (`identity.rs`): 64 bits where the
//! filesystem has them, read from the root folder's handle, which needs no
//! privilege. A reformat resets it, which is what we want.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorOwner, LookupAccountSidW,
    OWNER_SECURITY_INFORMATION, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileIdBothDirectoryInfo, FileIdInfo, FileStandardInfo, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx, GetLogicalDrives,
    GetVolumeInformationW, GetVolumePathNameW, BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
    FILE_ID_BOTH_DIR_INFO, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_STANDARD_INFO,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use super::{identity, FileMeta, Kind, Listed, Listing, VolumeInfo};

/// The right to read who owns a file. It gives no access to the content.
const READ_CONTROL: u32 = 0x0002_0000;

/// `GetDriveTypeW`'s answer for a network drive.
const DRIVE_REMOTE: u32 = 4;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// 100 ns ticks between 1601-01-01 and the Unix epoch.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

fn ticks_to_unix_ns(ticks: i64) -> i64 {
    (ticks - EPOCH_DIFF_TICKS).saturating_mul(100)
}

// Never given an access right to the content, so neither a read nor a write is possible.
#[allow(clippy::disallowed_methods)]
fn open_with(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn open_for_metadata(path: &Path) -> io::Result<File> {
    open_with(path, 0)
}

// The owner's SID in its usual text form, `S-1-5-21-...`.
fn owner_of(handle: HANDLE) -> Option<String> {
    // Room for any owner-only descriptor: its header and one SID of at most 68 bytes.
    let mut descriptor = [0u64; 32];
    let mut needed = 0;
    let mut sid: PSID = std::ptr::null_mut();
    let mut defaulted = 0;
    // SAFETY: `descriptor` is live, aligned and its size is passed; `sid` points into it.
    let bytes = unsafe {
        if GetKernelObjectSecurity(
            handle,
            OWNER_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            std::mem::size_of_val(&descriptor) as u32,
            &mut needed,
        ) == 0
            || GetSecurityDescriptorOwner(descriptor.as_mut_ptr().cast(), &mut sid, &mut defaulted)
                == 0
            || sid.is_null()
        {
            return None;
        }
        std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize)
    };
    sid_to_text(bytes)
}

fn sid_to_text(sid: &[u8]) -> Option<String> {
    let (head, subs) = sid.split_at_checked(8)?;
    let authority = head[2..].iter().fold(0u64, |a, b| a << 8 | *b as u64);
    let mut out = format!("S-{}-{authority}", head[0]);
    for sub in subs.chunks_exact(4) {
        out.push_str(&format!("-{}", u32::from_le_bytes(sub.try_into().ok()?)));
    }
    Some(out)
}

pub fn sid_from_text(text: &str) -> Option<Vec<u8>> {
    let mut parts = text.strip_prefix("S-")?.split('-');
    let revision: u8 = parts.next()?.parse().ok()?;
    let authority: u64 = parts.next()?.parse().ok()?;
    let subs: Vec<u32> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
    if subs.is_empty() || subs.len() > 15 || authority >> 48 != 0 {
        return None;
    }
    let mut sid = vec![revision, subs.len() as u8];
    sid.extend(&authority.to_be_bytes()[2..]);
    sid.extend(subs.iter().flat_map(|s| s.to_le_bytes()));
    Some(sid)
}

pub fn account_name(owner_id: &str) -> Option<String> {
    let mut sid = sid_from_text(owner_id)?;
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: `sid` is a well-formed SID and every buffer's length is passed alongside.
    let ok = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid.as_mut_ptr().cast(),
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    } != 0;
    let name = ok.then(|| from_wide(&name)).flatten()?;
    Some(match from_wide(&domain) {
        Some(domain) => format!(r"{domain}\{name}"),
        None => name,
    })
}

pub fn stat(path: &Path) -> io::Result<FileMeta> {
    // Reading the owner needs a right a few system files refuse; the rest needs none.
    let (file, may_read_owner) = match open_with(path, READ_CONTROL) {
        Ok(file) => (file, true),
        Err(_) => (open_for_metadata(path)?, false),
    };
    let handle = file.as_raw_handle();

    // SAFETY: `handle` is open for the life of `file`; each struct is a plain out-parameter.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let have_basic = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } != 0;
    let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    let have_standard = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&mut standard as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } != 0;

    let attrs = info.dwFileAttributes;
    let kind = if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Kind::Symlink
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Dir
    } else {
        Kind::File
    };
    let mtime_ticks = ((info.ftLastWriteTime.dwHighDateTime as i64) << 32)
        | info.ftLastWriteTime.dwLowDateTime as i64;
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    let placeholder = attrs & PLACEHOLDER != 0;

    Ok(FileMeta {
        kind,
        size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
        allocated: have_standard.then_some(standard.AllocationSize as u64),
        mtime_ns: ticks_to_unix_ns(mtime_ticks),
        ctime_ns: have_basic.then(|| ticks_to_unix_ns(basic.ChangeTime)),
        created_ns: (have_basic && basic.CreationTime > 0)
            .then(|| ticks_to_unix_ns(basic.CreationTime)),
        // FAT and some network shares report index 0; that is no identity at all.
        file_id: (index != 0).then(|| format!("{index:x}")),
        nlink: Some(info.nNumberOfLinks as u64),
        owner: may_read_owner.then(|| owner_of(handle)).flatten(),
        dev: Some(info.dwVolumeSerialNumber as u64),
        placeholder,
    })
}

const PLACEHOLDER: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

/// A folder's names with what the folder itself knows of its files. `None` where the file system
/// does not answer that.
pub fn list_at_once(dir: &Path) -> io::Result<Option<Listing>> {
    const NO_MORE_FILES: i32 = 18;
    const FILE_NOT_FOUND: i32 = 2;
    // Not a folder, no such question, not supported, a wrong parameter, no such level.
    const CANNOT: [i32; 5] = [267, 1, 50, 87, 124];
    // The right to list a folder is none to read a file.
    #[allow(clippy::disallowed_methods)]
    let folder = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    // 64-bit words, since that is how the entries are aligned.
    let mut answer = vec![0u64; 8 << 10];
    let size = answer.len() * 8;
    let (mut entries, mut errors) = (Vec::new(), Vec::new());
    loop {
        // SAFETY: an open folder, and a live buffer whose size is passed alongside.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                FileIdBothDirectoryInfo,
                answer.as_mut_ptr().cast(),
                size as u32,
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(NO_MORE_FILES | FILE_NOT_FOUND) => {}
                Some(code) if entries.is_empty() && CANNOT.contains(&code) => return Ok(None),
                _ if entries.is_empty() => return Err(e),
                _ => errors.push(e),
            }
            return Ok(Some(Listing { entries, errors }));
        }
        let mut at = 0;
        loop {
            let head = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            assert!(at + std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>() <= size);
            // SAFETY: an entry begins here, all of it in the buffer; any bits are valid.
            let info: FILE_ID_BOTH_DIR_INFO =
                unsafe { std::ptr::read_unaligned(answer.as_ptr().byte_add(at).cast()) };
            let long = info.FileNameLength as usize / 2;
            assert!(at + head + long * 2 <= size);
            // SAFETY: the name follows its entry, as long as that says, in the buffer.
            let name = unsafe {
                std::slice::from_raw_parts(answer.as_ptr().byte_add(at + head).cast::<u16>(), long)
            };
            let dot = u16::from(b'.');
            if name != [dot] && name != [dot, dot] {
                entries.push(Listed {
                    name: std::ffi::OsString::from_wide(name),
                    meta: listed_file(&info),
                    whole: false,
                });
            }
            match info.NextEntryOffset as usize {
                0 => break,
                next => at += next,
            }
        }
    }
}

/// What a folder knows of an ordinary file in it.
fn listed_file(info: &FILE_ID_BOTH_DIR_INFO) -> Option<FileMeta> {
    let attrs = info.FileAttributes;
    let other = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | PLACEHOLDER;
    (attrs & other == 0).then(|| FileMeta {
        kind: Kind::File,
        size: info.EndOfFile as u64,
        allocated: Some(info.AllocationSize as u64),
        mtime_ns: ticks_to_unix_ns(info.LastWriteTime),
        ctime_ns: Some(ticks_to_unix_ns(info.ChangeTime)),
        created_ns: (info.CreationTime > 0).then(|| ticks_to_unix_ns(info.CreationTime)),
        file_id: (info.FileId != 0).then(|| format!("{:x}", info.FileId)),
        nlink: None,
        owner: None,
        dev: None,
        placeholder: false,
    })
}

pub fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

pub fn local_time() -> super::LocalTime {
    // SAFETY: `t` is plain data and a live out-parameter.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    from_system(&t)
}

pub fn local_time_at(unix: i64) -> super::LocalTime {
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // File times count 100 ns from 1601.
    let ticks = (unix.saturating_add(11_644_473_600).max(0) as u64).saturating_mul(10_000_000);
    let ft = windows_sys::Win32::Foundation::FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain conversions between live locals; one that fails leaves zeros.
    unsafe {
        let (mut utc, mut local) = (std::mem::zeroed(), std::mem::zeroed());
        FileTimeToSystemTime(&ft, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        from_system(&local)
    }
}

fn from_system(t: &windows_sys::Win32::Foundation::SYSTEMTIME) -> super::LocalTime {
    super::LocalTime {
        year: t.wYear as i32,
        month: t.wMonth as u32,
        day: t.wDay as u32,
        hour: t.wHour as u32,
        minute: t.wMinute as u32,
        second: t.wSecond as u32,
    }
}

/// By the look of the path and the kind of the drive, which asks no server.
pub fn is_network(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
            // SAFETY: a NUL-terminated string that outlives the call.
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
        }
        _ => false,
    }
}

// std opens with FILE_SHARE_READ | WRITE | DELETE, so a scan never blocks another program.
#[allow(clippy::disallowed_methods)]
pub fn open_read(path: &Path) -> io::Result<File> {
    File::open(path)
}

// Background mode lowers CPU, disk and memory priority together, and needs no privilege.
pub fn lower_thread_priority() -> io::Result<()> {
    // SAFETY: a plain call on the calling thread's own pseudo-handle.
    match unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn from_wide(buf: &[u16]) -> Option<String> {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.is_empty()).then_some(s)
}

// The root of the volume holding `path`: a drive, a share, or a folder a volume is mounted at.
fn volume_root(path: &Path) -> io::Result<PathBuf> {
    let path_w = wide(path);
    let mut buf = vec![0u16; path_w.len().max(261) + 1];
    // SAFETY: both buffers are live and the output's length is passed alongside.
    let ok =
        unsafe { GetVolumePathNameW(path_w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } != 0;
    if let Some(root) = ok.then(|| from_wide(&buf)).flatten().map(PathBuf::from) {
        if path.starts_with(&root) {
            return Ok(root);
        }
    }
    // Fall back to the drive or share prefix plus the root directory.
    let root: PathBuf = path
        .components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect();
    if root.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path has no volume root",
        ));
    }
    Ok(root)
}

fn serial64(root: &Path) -> Option<u64> {
    let file = open_for_metadata(root).ok()?;
    // SAFETY: the handle is open for the life of `file`; `id` is a plain out-parameter.
    let mut id: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut id as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0;
    ok.then_some(id.VolumeSerialNumber)
}

fn is_remote(root_w: &[u16]) -> bool {
    // SAFETY: `root_w` is NUL-terminated.
    unsafe { GetDriveTypeW(root_w.as_ptr()) == DRIVE_REMOTE }
}

pub fn volume_info(path: &Path) -> io::Result<VolumeInfo> {
    let mount_root = volume_root(path)?;
    fs::metadata(&mount_root)?;
    let root_w = wide(&mount_root);

    let mut label = [0u16; 261];
    let mut fsname = [0u16; 261];
    let mut serial = 0u32;
    // SAFETY: every pointer is to a live local buffer whose length is passed alongside.
    let have_info = unsafe {
        GetVolumeInformationW(
            root_w.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fsname.as_mut_ptr(),
            fsname.len() as u32,
        )
    } != 0;

    let (mut total, mut free) = (0u64, 0u64);
    // SAFETY: as above; the unused out-parameter may be null.
    let have_space = unsafe {
        GetDiskFreeSpaceExW(root_w.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
    } != 0;

    let filesystem = have_info.then(|| from_wide(&fsname)).flatten();
    // A share reports its server's serial, which every share of that disk has in common.
    let volume_id = if is_remote(&root_w) {
        identity::from_share(&mount_root.to_string_lossy())
    } else if have_info {
        identity::from_serial(
            filesystem.as_deref().unwrap_or(""),
            serial,
            serial64(&mount_root),
        )
    } else {
        None
    };
    Ok(VolumeInfo {
        volume_id,
        mount_root,
        prefix: String::new(),
        label: have_info.then(|| from_wide(&label)).flatten(),
        filesystem,
        capacity: have_space.then_some(total),
        free: have_space.then_some(free),
    })
}

/// The local drive letters with something in them.
pub fn own_disks() -> (Vec<PathBuf>, Vec<PathBuf>) {
    (vec![PathBuf::from("/")], Vec::new())
}

pub fn mount_roots() -> Vec<PathBuf> {
    let mut old = 0;
    // SAFETY: plain calls. The mode stops a "no disk in the drive" box for empty card readers.
    let drives = unsafe {
        SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old);
        GetLogicalDrives()
    };
    let roots = (0..26u8)
        .filter(|i| drives & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .filter(|root| !is_remote(&wide(root)) && fs::metadata(root).is_ok())
        .collect();
    // SAFETY: puts back the mode read above.
    unsafe { SetThreadErrorMode(old, std::ptr::null_mut()) };
    roots
}

/// A registry key opened for reading, closed on drop.
struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let path = wide(Path::new(path));
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: `path` is NUL-terminated and `key` is a live out-parameter.
        let rc = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ, &mut key) };
        (rc == 0).then_some(Key(key))
    }

    fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            // A key name is at most 255 characters.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: `name` is live and its length is passed; the rest may be null.
            let rc = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 {
                break;
            }
            out.extend(from_wide(&name[..len as usize]));
        }
        out
    }

    /// The data of every string value.
    fn strings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            // The longest path Windows has, plus a NUL.
            let mut data = vec![0u16; 32 * 1024];
            let mut bytes = (data.len() * 2) as u32;
            let mut kind = 0;
            // SAFETY: both buffers are live and their sizes are passed alongside.
            let rc = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if rc != 0 {
                break;
            }
            if kind == REG_SZ {
                out.extend(from_wide(&data[..bytes as usize / 2]));
            }
        }
        out
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open` and closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

/// (registration ID, folder) of every sync root, for every user of this machine.
pub fn registered_sync_roots() -> Vec<(String, PathBuf)> {
    const ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let Some(roots) = Key::open(HKEY_LOCAL_MACHINE, ROOTS) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in roots.subkeys() {
        // Its values are named by user SID and hold that user's folder.
        let Some(users) = Key::open(roots.0, &format!(r"{id}\UserSyncRoots")) else {
            continue;
        };
        out.extend(users.strings().into_iter().map(|p| (id.clone(), p.into())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_keys_and_values_are_read() {
        let key = Key::open(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        )
        .unwrap();
        assert!(key.subkeys().len() > 1);
        let root = std::env::var("SystemRoot").unwrap().to_lowercase();
        assert!(key.strings().iter().any(|s| s.to_lowercase() == root));
        assert!(Key::open(HKEY_LOCAL_MACHINE, r"SOFTWARE\NasDedup\No such key").is_none());
    }

    #[test]
    fn a_sid_survives_both_spellings() {
        for text in ["S-1-5-18", "S-1-5-21-2014225481-2656052482-1520296362-1005"] {
            let bytes = sid_from_text(text).unwrap();
            assert_eq!(sid_to_text(&bytes).as_deref(), Some(text));
        }
        assert!(account_name("S-1-5-18").is_some(), "the system account");
        assert_eq!(sid_from_text("S-1"), None);
    }

    #[test]
    fn the_system_drive_has_its_full_serial() {
        let v = volume_info(Path::new(r"C:\Windows")).unwrap();
        assert_eq!(v.mount_root, Path::new(r"C:\"));
        if v.filesystem.as_deref() == Some("NTFS") {
            let id = v.volume_id.unwrap();
            assert_eq!(id.len(), "ntfs:".len() + 16, "{id}");
        }
    }
}
