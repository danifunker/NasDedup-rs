//! Linux and macOS: one socket on the helper's standard input, both ways.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::{body, header, parse, HEADER};

/// The scanner's end.
pub struct Link {
    child: Child,
    socket: UnixStream,
    #[cfg(target_os = "macos")]
    memory: u64,
}

impl Link {
    /// On Linux the helper ends when the calling thread does, so call it from one that lives as
    /// long as the helper should.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn start(program: &Path, arg: &str, memory: u64) -> io::Result<Link> {
        let (socket, theirs) = UnixStream::pair()?;
        let child = Command::new(program)
            .arg(arg)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Ctrl-C in a terminal goes to the whole group; ending the helper is up to us.
            .process_group(0)
            .spawn()?;
        Ok(Link {
            child,
            socket,
            #[cfg(target_os = "macos")]
            memory,
        })
    }

    /// Whether it holds more memory than it may. Elsewhere the system sees to that.
    #[cfg(not(target_os = "macos"))]
    pub fn over_memory(&self) -> bool {
        false
    }

    /// Whether it holds more memory than it may, which macOS would let it.
    #[cfg(target_os = "macos")]
    pub fn over_memory(&self) -> bool {
        // SAFETY: plain data, filled in by the call below.
        let mut usage: libc::rusage_info_v0 = unsafe { std::mem::zeroed() };
        let buffer = (&mut usage as *mut libc::rusage_info_v0).cast();
        let pid = self.child.id() as libc::c_int;
        // SAFETY: `buffer` points at a live struct of the version asked for.
        let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, buffer) };
        rc == 0 && usage.ri_phys_footprint > self.memory
    }

    /// Whether the helper can be ended at any time. It has another account than a scanner that
    /// runs as root, which then needs the right to: CAP_KILL, in a container.
    pub fn can_end(&self) -> bool {
        // SAFETY: a plain call with integers; signal 0 only asks.
        unsafe { libc::kill(self.child.id() as libc::pid_t, 0) == 0 }
    }

    pub fn reader(&mut self) -> Box<dyn Read + Send> {
        match self.socket.try_clone() {
            Ok(socket) => Box::new(socket),
            // Seen as a helper that ended.
            Err(_) => Box::new(io::empty()),
        }
    }

    /// Send a message, with a file the helper may then read, or also write.
    pub fn send(&mut self, message: &[u8], file: Option<(&File, bool)>) -> io::Result<()> {
        let head = header(message.len(), file.map(|_| 0));
        match file {
            // The descriptor carries the access it was opened with, and nothing can widen it.
            Some((file, _writable)) => send_with(&self.socket, &head, file)?,
            None => self.socket.write_all(&head)?,
        }
        self.socket.write_all(message)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // One that may not be ended is not waited for: it goes when its connection does.
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        } else {
            let _ = self.socket.shutdown(std::net::Shutdown::Both);
            let _ = self.child.try_wait();
        }
    }
}

/// A way to pass bytes on: (read end, write end). A socket pair, because the standard library
/// opens it closed to programs started meanwhile, which `pipe` cannot do on macOS.
pub fn pipe() -> io::Result<(File, File)> {
    let (read, write) = UnixStream::pair()?;
    let file = |end| File::from(OwnedFd::from(end));
    Ok((file(read), file(write)))
}

/// Room for one descriptor and its header, aligned as the system wants it.
type Control = [u64; 4];

fn send_with(socket: &UnixStream, data: &[u8], file: &File) -> io::Result<()> {
    let mut control: Control = [0; 4];
    let mut part = libc::iovec {
        iov_base: data.as_ptr() as *mut _,
        iov_len: data.len(),
    };
    let size = std::mem::size_of::<libc::c_int>() as u32;
    // SAFETY: `msg` points at `part` and `control`, which outlive the call; the one control
    // message fits in `control`, as CMSG_SPACE of an int is at most 24 bytes.
    let sent = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut part;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(size) as _;
        let head = libc::CMSG_FIRSTHDR(&msg);
        (*head).cmsg_level = libc::SOL_SOCKET;
        (*head).cmsg_type = libc::SCM_RIGHTS;
        (*head).cmsg_len = libc::CMSG_LEN(size) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(head).cast(), file.as_raw_fd());
        libc::sendmsg(socket.as_raw_fd(), &msg, 0)
    };
    match sent {
        n if n < 0 => Err(io::Error::last_os_error()),
        // A header is far smaller than any socket buffer.
        n if n as usize != data.len() => Err(io::ErrorKind::WriteZero.into()),
        _ => Ok(()),
    }
}

/// The helper's end.
pub struct HelperLink {
    socket: UnixStream,
}

impl HelperLink {
    pub fn from_std() -> io::Result<Self> {
        // SAFETY: descriptor 0 is the socket the scanner put there, and nothing else uses it.
        let socket = unsafe { UnixStream::from_raw_fd(0) };
        Ok(HelperLink { socket })
    }

    pub fn send(&mut self, message: &[u8]) -> io::Result<()> {
        self.socket.write_all(&header(message.len(), None))?;
        self.socket.write_all(message)
    }

    pub fn recv(&mut self) -> io::Result<(Vec<u8>, Option<File>)> {
        let mut head = [0u8; HEADER];
        let (got, file) = recv_with(&self.socket, &mut head)?;
        self.socket.read_exact(&mut head[got..])?;
        let (len, wants_file) = parse(&head)?;
        if wants_file.is_some() != file.is_some() {
            return Err(io::Error::other("a file is missing"));
        }
        Ok((body(&mut self.socket, len)?, file))
    }
}

fn recv_with(socket: &UnixStream, data: &mut [u8]) -> io::Result<(usize, Option<File>)> {
    let mut control: Control = [0; 4];
    let mut part = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: as in `send_with`; a descriptor that arrives is ours to own.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut part;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of::<Control>() as _;
        let got = loop {
            let got = libc::recvmsg(socket.as_raw_fd(), &mut msg, 0);
            if got >= 0 {
                break got as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        if got == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let head = libc::CMSG_FIRSTHDR(&msg);
        let file = (!head.is_null() && (*head).cmsg_type == libc::SCM_RIGHTS).then(|| {
            let fd: libc::c_int = std::ptr::read_unaligned(libc::CMSG_DATA(head).cast());
            File::from_raw_fd(fd)
        });
        Ok((got, file))
    }
}

/// Give up everything but reading, writing and seeking what is open. Returns what this
/// system would not do, or why that is too much: then nothing may be read.
pub fn confine(memory: u64) -> Result<Vec<String>, String> {
    let mut missing = Vec::new();
    let mut limit = |what: &str, which, value: u64| {
        let value = libc::rlimit {
            rlim_cur: value as _,
            rlim_max: value as _,
        };
        // SAFETY: a plain call with a live struct.
        if unsafe { libc::setrlimit(which, &value) } != 0 {
            missing.push(what.to_string());
        }
    };
    limit("no core dumps", libc::RLIMIT_CORE, 0);
    limit("few open files", libc::RLIMIT_NOFILE, 64);
    // macOS does not enforce this one: there the scanner watches, `Link::over_memory`.
    if cfg!(not(target_os = "macos")) {
        limit("a memory limit", libc::RLIMIT_AS, memory);
    }
    lock_down(&mut missing).map_err(|e| e.to_string())?;
    Ok(missing)
}

#[cfg(target_os = "macos")]
fn lock_down(_missing: &mut Vec<String>) -> io::Result<()> {
    use std::ffi::c_char;
    extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> i32;
    }
    const SANDBOX_NAMED: u64 = 1;
    let mut error = std::ptr::null_mut();
    // SAFETY: a NUL-terminated profile name and a live out-parameter. Deprecated, still there.
    match unsafe { sandbox_init(c"pure-computation".as_ptr(), SANDBOX_NAMED, &mut error) } {
        0 => Ok(()),
        _ => Err(io::Error::other("sandbox_init was refused")),
    }
}

#[cfg(target_os = "linux")]
fn lock_down(missing: &mut Vec<String>) -> io::Result<()> {
    const NOBODY: libc::uid_t = 65534;
    let ok = |rc: libc::c_int| {
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    // All of its arguments are read as long, so all are passed as long.
    let set = |what: libc::c_int, value: libc::c_ulong| {
        const NONE: libc::c_ulong = 0;
        // SAFETY: a plain call with integers.
        unsafe { libc::prctl(what, value, NONE, NONE, NONE) }
    };
    let filtered = filter_known();
    // What takes the filter's place, and how it went.
    let mut instead: Vec<String> = Vec::new();
    // SAFETY: plain calls with integers or live local structs.
    unsafe {
        ok(set(libc::PR_SET_DUMPABLE, 0))?;
        if !filtered {
            if let Err(e) = jail() {
                instead.push(format!("an empty root folder ({e})"));
            }
            if libc::geteuid() != 0 {
                instead.push("an account of its own (it does not start as root)".into());
            }
        }
        if libc::geteuid() == 0 {
            let left = ok(libc::setgroups(0, std::ptr::null()))
                .and_then(|()| ok(libc::setresgid(NOBODY, NOBODY, NOBODY)))
                .and_then(|()| ok(libc::setresuid(NOBODY, NOBODY, NOBODY)));
            if let (Err(e), false) = (&left, filtered) {
                instead.push(format!("an account of its own ({e})"));
            }
            if left.is_err() {
                // As in a container without CAP_SETUID. The filter below still holds.
                missing
                    .push("an account of its own (it runs as root, without capabilities)".into());
            }
        }
        // After the change of account, which clears it. It ends us with the thread that started
        // us, not with the process: see `Link::start`.
        ok(set(libc::PR_SET_PDEATHSIG, libc::SIGKILL as _))?;
        // Version 3 of the capability calls, for this thread: none of any kind.
        let who: [u32; 2] = [0x2008_0522, 0];
        let none = [0u32; 6];
        if libc::syscall(libc::SYS_capset, who.as_ptr(), none.as_ptr()) != 0 {
            missing.push("dropping capabilities".into());
            instead.push("dropping capabilities".into());
        }
        ok(set(libc::PR_SET_NO_NEW_PRIVS, 1))?;
    }
    if filtered {
        return filter();
    }
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a plain call with a live struct.
    if let Err(e) = ok(unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &none) }) {
        instead.push(format!("no new processes ({e})"));
    }
    if !instead.is_empty() {
        return Err(io::Error::other(format!(
            "this kernel has no seccomp filter, and what takes its place is not to be had: {}",
            instead.join(", ")
        )));
    }
    missing.push(
        "a seccomp filter, which this kernel does not have (they were read in an empty root \
         folder, by an account without rights)"
            .into(),
    );
    Ok(())
}

/// Leave root for good, for a program that takes requests from the network on sockets it has
/// open already: an empty root folder, an account of its own, and no capabilities. Call it
/// before starting a thread. Unlike [`confine`] it leaves the network, and it is all or nothing.
#[cfg(target_os = "linux")]
pub fn shut_in(memory: u64) -> Result<(), String> {
    /// Not the helper's, so that neither can touch the other.
    const ACCOUNT: libc::uid_t = 65533;
    const NONE: libc::c_ulong = 0;
    let ok = |what: &str, rc: libc::c_int| match rc {
        0 => Ok(()),
        _ => Err(format!("{what}: {}", io::Error::last_os_error())),
    };
    jail().map_err(|e| format!("an empty root folder: {e}"))?;
    // SAFETY: plain calls with integers or live local structs.
    unsafe {
        ok("no groups", libc::setgroups(0, std::ptr::null()))?;
        ok(
            "a group of its own",
            libc::setresgid(ACCOUNT, ACCOUNT, ACCOUNT),
        )?;
        ok(
            "an account of its own",
            libc::setresuid(ACCOUNT, ACCOUNT, ACCOUNT),
        )?;
        let who: [u32; 2] = [0x2008_0522, 0];
        let none = [0u32; 6];
        let rc = libc::syscall(libc::SYS_capset, who.as_ptr(), none.as_ptr());
        ok("no capabilities", rc as libc::c_int)?;
        for (what, call, value) in [
            ("no new rights", libc::PR_SET_NO_NEW_PRIVS, 1),
            ("privacy", libc::PR_SET_DUMPABLE, 0),
            // After the change of account, which clears it.
            (
                "an end with its parent",
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as _,
            ),
        ] {
            ok(
                what,
                libc::prctl(call, value as libc::c_ulong, NONE, NONE, NONE),
            )?;
        }
        for (what, which, value) in [
            ("no core dumps", libc::RLIMIT_CORE, 0),
            ("a memory limit", libc::RLIMIT_AS, memory),
        ] {
            let value = libc::rlimit {
                rlim_cur: value as _,
                rlim_max: value as _,
            };
            ok(what, libc::setrlimit(which, &value))?;
        }
    }
    Ok(())
}

/// Whether the kernel can filter system calls. Synology's cannot. Asked with no filter at all:
/// a kernel that knows the call finds fault with the address, any other with the question.
#[cfg(target_os = "linux")]
fn filter_known() -> bool {
    const NONE: libc::c_ulong = 0;
    let mode = libc::SECCOMP_MODE_FILTER as libc::c_ulong;
    // SAFETY: a null filter is never read; the call fails either way.
    let rc = unsafe { libc::prctl(libc::PR_SET_SECCOMP, mode, NONE, NONE, NONE) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EFAULT)
}

/// The folder a helper is shut in where there is no filter. The container's image has it.
#[cfg(target_os = "linux")]
const JAIL: &std::ffi::CStr = c"/var/empty";

/// Make an empty folder nobody else can write to the whole file system of this process.
#[cfg(target_os = "linux")]
fn jail() -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let path = Path::new("/var/empty");
    let at = |e: io::Error| io::Error::other(format!("{}: {e}", path.display()));
    let found = std::fs::symlink_metadata(path).map_err(at)?;
    let empty = std::fs::read_dir(path).map_err(at)?.next().is_none();
    if !found.is_dir() || found.uid() != 0 || found.mode() & 0o022 != 0 || !empty {
        return Err(at(io::Error::other(
            "it must be an empty folder only root can write to",
        )));
    }
    // SAFETY: plain calls with NUL-terminated paths.
    if unsafe { libc::chroot(JAIL.as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 } {
        return Err(at(io::Error::last_os_error()));
    }
    Ok(())
}

/// The system calls a helper has a use for. All others fail with "not permitted": opening,
/// creating, executing, connecting and signalling among them.
#[cfg(target_os = "linux")]
const ALLOWED: &[libc::c_long] = &[
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_pwrite64,
    libc::SYS_lseek,
    libc::SYS_ftruncate,
    libc::SYS_fstat,
    libc::SYS_close,
    libc::SYS_recvmsg,
    libc::SYS_recvfrom,
    libc::SYS_sendto,
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_mprotect,
    libc::SYS_madvise,
    libc::SYS_brk,
    libc::SYS_futex,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_getrandom,
    libc::SYS_rt_sigreturn,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigaction,
    libc::SYS_sigaltstack,
    libc::SYS_restart_syscall,
    libc::SYS_exit,
    libc::SYS_exit_group,
];

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn filter() -> io::Result<()> {
    const ARCH: u32 = if cfg!(target_arch = "x86_64") {
        0xC000_003E
    } else {
        0xC000_00B7
    };
    // Classic BPF over `struct seccomp_data`: the call's number at 0, the architecture at 4.
    const LOAD: u16 = 0x20;
    const JUMP_IF_EQUAL: u16 = 0x15;
    const RETURN: u16 = 0x06;
    let op = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let refuse = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    let mut program = vec![
        op(LOAD, 0, 0, 4),
        op(JUMP_IF_EQUAL, 1, 0, ARCH),
        op(RETURN, 0, 0, libc::SECCOMP_RET_KILL_THREAD),
        op(LOAD, 0, 0, 0),
    ];
    for call in ALLOWED {
        program.push(op(JUMP_IF_EQUAL, 0, 1, *call as u32));
        program.push(op(RETURN, 0, 0, libc::SECCOMP_RET_ALLOW));
    }
    program.push(op(RETURN, 0, 0, refuse));
    let program = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: `program` and the instructions it points to are live; the kernel copies them.
    let rc = unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER as libc::c_ulong,
            &program as *const libc::sock_fprog,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
fn filter() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn lock_down(_missing: &mut Vec<String>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
