//! Windows: two pipes, and a process that starts out confined.
//!
//! It has two tokens, as Chromium's renderers do. The process token grants
//! nothing: no privileges, low integrity, every group and the user only good for
//! refusals, and *restricted* to the null SID, which no file, device or registry key
//! grants anything to. That also keeps it off the network, since sockets are
//! opened through a device. No program can load its libraries like that, so the
//! first thread starts out impersonating a token that can still read, and gives it up
//! for good in [`confine`], before the first archive arrives.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{
    DuplicateHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DuplicateTokenEx, GetTokenInformation, RevertToSelf,
    SecurityImpersonation, SetTokenInformation, TokenGroups, TokenImpersonation,
    TokenIntegrityLevel, TokenUser, DISABLE_MAX_PRIVILEGE, PSID, SECURITY_ATTRIBUTES,
    SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_GROUPS,
    TOKEN_IMPERSONATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicUIRestrictions,
    JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, DeleteProcThreadAttributeList, GetCurrentProcess, GetCurrentThread,
    InitializeProcThreadAttributeList, OpenProcessToken, OpenThreadToken, ResumeThread,
    SetThreadToken, TerminateProcess, UpdateProcThreadAttribute, CREATE_SUSPENDED,
    DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::{body, header, parse, HEADER};
use crate::platform::imp::sid_from_text;

/// Low integrity: may not write to anything of the user's.
const LOW: &str = "S-1-16-4096";

/// Marks a SID in a token's groups as its integrity level.
const SE_GROUP_INTEGRITY: u32 = 0x20;

/// All eight things a job can keep from a process on the desktop: the clipboard, other
/// programs' windows, logging off and so on.
const NO_DESKTOP: u32 = 0xFF;

fn check(ok: i32) -> io::Result<()> {
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    h.as_raw_handle()
}

/// The scanner's end.
pub struct Link {
    process: OwnedHandle,
    /// Closing it ends the process, also when the scanner is killed.
    _job: OwnedHandle,
    to: File,
    from: Option<File>,
}

/// A way to pass bytes on: (read end, write end).
pub fn pipe() -> io::Result<(File, File)> {
    let (read, write) = new_pipe(1 << 20)?;
    Ok((File::from(read), File::from(write)))
}

/// A pipe, (read end, write end), neither inherited yet.
fn new_pipe(buffer: u32) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    let security: *const SECURITY_ATTRIBUTES = std::ptr::null();
    // SAFETY: live out-parameters; both handles are new and ours.
    unsafe {
        check(CreatePipe(&mut read, &mut write, security, buffer))?;
        Ok((
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        ))
    }
}

/// One of the token's lists of SIDs, as the raw structure the system fills in.
fn token_info(token: &OwnedHandle, class: i32) -> io::Result<Vec<u64>> {
    let mut size = 0;
    // SAFETY: first asks for the size, then fills an aligned buffer of at least that size.
    unsafe {
        GetTokenInformation(raw(token), class, std::ptr::null_mut(), 0, &mut size);
        let mut out = vec![0u64; size as usize / 8 + 1];
        let buf = out.as_mut_ptr().cast();
        check(GetTokenInformation(raw(token), class, buf, size, &mut size))?;
        Ok(out)
    }
}

/// The token of the process and the one its first thread starts with.
fn tokens() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let rights = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: a live out-parameter; the handle is new and ours.
    let ours = unsafe {
        check(OpenProcessToken(GetCurrentProcess(), rights, &mut handle))?;
        OwnedHandle::from_raw_handle(handle)
    };
    let (user, groups) = (
        token_info(&ours, TokenUser)?,
        token_info(&ours, TokenGroups)?,
    );
    let entry = |sid: PSID| SID_AND_ATTRIBUTES {
        Sid: sid,
        Attributes: 0,
    };
    // SAFETY: both buffers hold the structure asked for and outlive `everyone`, whose SIDs
    // point into them.
    let everyone: Vec<SID_AND_ATTRIBUTES> = unsafe {
        let user = &*(user.as_ptr() as *const TOKEN_USER);
        let list = groups.as_ptr() as *const TOKEN_GROUPS;
        let first = std::ptr::addr_of!((*list).Groups) as *const SID_AND_ATTRIBUTES;
        let all = std::slice::from_raw_parts(first, (*list).GroupCount as usize);
        let real = all
            .iter()
            .filter(|g| g.Attributes & SE_GROUP_INTEGRITY == 0);
        let real = real.map(|g| entry(g.Sid));
        std::iter::once(entry(user.User.Sid)).chain(real).collect()
    };
    let mut null = sid_from_text("S-1-0-0").expect("a well-known SID");
    let nobody = [entry(null.as_mut_ptr().cast())];
    let process = restrict(&ours, &everyone, &nobody)?;
    // The same access as ours, but restricted too: the system lets no other be impersonated.
    let start = restrict(&ours, &[], &everyone)?;
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: a live token and out-parameter; the new handle is ours.
    let start = unsafe {
        check(DuplicateTokenEx(
            raw(&start),
            TOKEN_IMPERSONATE | TOKEN_QUERY,
            std::ptr::null(),
            SecurityImpersonation,
            TokenImpersonation,
            &mut handle,
        ))?;
        OwnedHandle::from_raw_handle(handle)
    };
    Ok((process, start))
}

/// A copy of a token at low integrity, without privileges, in which the SIDs in `deny` can only
/// refuse and access must also be granted to one of `only`.
fn restrict(
    token: &OwnedHandle,
    deny: &[SID_AND_ATTRIBUTES],
    only: &[SID_AND_ATTRIBUTES],
) -> io::Result<OwnedHandle> {
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: both lists and the SIDs they point to are live, with their lengths alongside.
    let token = unsafe {
        check(CreateRestrictedToken(
            raw(token),
            DISABLE_MAX_PRIVILEGE,
            deny.len() as u32,
            deny.as_ptr(),
            0,
            std::ptr::null(),
            only.len() as u32,
            only.as_ptr(),
            &mut handle,
        ))?;
        OwnedHandle::from_raw_handle(handle)
    };
    let mut low = sid_from_text(LOW).expect("a well-known SID");
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    // SAFETY: `label` and its SID are live, and the size is the struct's.
    unsafe {
        check(SetTokenInformation(
            raw(&token),
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        ))?;
    }
    Ok(token)
}

/// A job with one process in it, that ends with us.
fn job(memory: u64) -> io::Result<OwnedHandle> {
    // SAFETY: plain calls; both structs are live and their sizes are passed alongside.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = usize::try_from(memory).unwrap_or(usize::MAX);
        check(SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        let desktop = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: NO_DESKTOP,
        };
        check(SetInformationJobObject(
            raw(&job),
            JobObjectBasicUIRestrictions,
            (&desktop as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
            std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        ))?;
        Ok(job)
    }
}

impl Link {
    pub fn start(program: &Path, arg: &str, memory: u64) -> io::Result<Link> {
        let (token, start_token) = tokens()?;
        let job = job(memory)?;
        let (their_in, to) = new_pipe(0)?;
        let (from, their_out) = new_pipe(0)?;
        let inherit = [raw(&their_in), raw(&their_out)];
        let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
        let app = wide(program.as_os_str());
        // A path cannot hold a quote, so this is all the quoting there is.
        let mut line = std::ffi::OsString::from("\"");
        line.push(program);
        line.push(format!("\" {arg}"));
        let mut line = wide(&line);
        // Not the user's folder: a process keeps its current folder open.
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let dir = wide(&system);

        // SAFETY: every pointer is to a live local; the attribute list is set up in a buffer of
        // the size asked for and deleted after use; the process and thread handles are ours.
        unsafe {
            for h in inherit {
                check(SetHandleInformation(
                    h,
                    HANDLE_FLAG_INHERIT,
                    HANDLE_FLAG_INHERIT,
                ))?;
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut attributes = vec![0u64; size / 8 + 1];
            let list = attributes.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(list, 1, 0, &mut size))?;
            let mut start: STARTUPINFOEXW = std::mem::zeroed();
            start.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            start.StartupInfo.hStdInput = inherit[0];
            start.StartupInfo.hStdOutput = inherit[1];
            start.lpAttributeList = list;
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            // Only these two handles are inherited, whatever else we have open.
            let created = check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherit.as_ptr().cast(),
                std::mem::size_of_val(&inherit),
                std::ptr::null_mut(),
                std::ptr::null(),
            ))
            .and_then(|()| {
                check(CreateProcessAsUserW(
                    raw(&token),
                    app.as_ptr(),
                    line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    CREATE_SUSPENDED | DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT,
                    std::ptr::null(),
                    dir.as_ptr(),
                    &start.StartupInfo,
                    &mut made,
                ))
            });
            DeleteProcThreadAttributeList(list);
            created?;
            let process = OwnedHandle::from_raw_handle(made.hProcess);
            let thread = OwnedHandle::from_raw_handle(made.hThread);
            // It has not run yet; it only does once the job holds it.
            let held = check(AssignProcessToJobObject(raw(&job), raw(&process)));
            let ready = held.and_then(|()| check(SetThreadToken(&raw(&thread), raw(&start_token))));
            if let Err(e) = ready {
                TerminateProcess(raw(&process), 1);
                return Err(e);
            }
            ResumeThread(raw(&thread));
            Ok(Link {
                process,
                _job: job,
                to: File::from(to),
                from: Some(File::from(from)),
            })
        }
    }

    /// Whether the helper can be ended at any time: it is in our own job.
    pub fn can_end(&self) -> bool {
        true
    }

    pub fn reader(&mut self) -> Box<dyn Read + Send> {
        match self.from.take() {
            Some(from) => Box::new(from),
            None => Box::new(io::empty()),
        }
    }

    /// Whether it holds more memory than it may. The job sees to that.
    pub fn over_memory(&self) -> bool {
        false
    }

    /// Send a message, with a file the helper may then read, or also write.
    pub fn send(&mut self, message: &[u8], file: Option<(&File, bool)>) -> io::Result<()> {
        let theirs = match file {
            Some((file, writable)) => {
                let access = if writable {
                    FILE_GENERIC_READ | FILE_GENERIC_WRITE
                } else {
                    FILE_GENERIC_READ
                };
                let mut handle: HANDLE = std::ptr::null_mut();
                // SAFETY: both processes and the file are open; the new handle belongs to the
                // helper, which closes it.
                unsafe {
                    check(DuplicateHandle(
                        GetCurrentProcess(),
                        file.as_raw_handle(),
                        raw(&self.process),
                        &mut handle,
                        access,
                        0,
                        0,
                    ))?;
                }
                Some(handle as usize as u64)
            }
            None => None,
        };
        self.to.write_all(&header(message.len(), theirs))?;
        self.to.write_all(message)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: a plain call on our own child.
        unsafe { TerminateProcess(raw(&self.process), 1) };
    }
}

/// The helper's end.
pub struct HelperLink {
    from: File,
    to: File,
}

impl HelperLink {
    pub fn from_std() -> io::Result<Self> {
        use std::os::windows::io::AsHandle;
        Ok(HelperLink {
            from: File::from(io::stdin().as_handle().try_clone_to_owned()?),
            to: File::from(io::stdout().as_handle().try_clone_to_owned()?),
        })
    }

    pub fn send(&mut self, message: &[u8]) -> io::Result<()> {
        self.to.write_all(&header(message.len(), None))?;
        self.to.write_all(message)
    }

    pub fn recv(&mut self) -> io::Result<(Vec<u8>, Option<File>)> {
        let mut head = [0; HEADER];
        self.from.read_exact(&mut head)?;
        let (len, handle) = parse(&head)?;
        // SAFETY: the scanner made this handle in this process for us to own.
        let file = handle.map(|h| unsafe { File::from_raw_handle(h as usize as HANDLE) });
        Ok((body(&mut self.from, len)?, file))
    }
}

/// Give up the token this thread started with. What is left can open nothing.
pub fn confine(_memory: u64) -> Result<Vec<String>, String> {
    let mut left: HANDLE = std::ptr::null_mut();
    // SAFETY: plain calls; `left` is a live out-parameter.
    let still_has_one = unsafe {
        let reverted = RevertToSelf() != 0;
        !reverted || OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut left) != 0
    };
    if still_has_one {
        return Err("it still acts for the user who started it".into());
    }
    Ok(Vec::new())
}
