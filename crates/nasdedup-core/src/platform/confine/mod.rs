//! Starting a confined process, and passing it open files.
//!
//! | | Files reach it by | It is confined by |
//! | --- | --- | --- |
//! | Windows | `DuplicateHandle`, read-only | a token that grants nothing (no files, no network), at low integrity, and a job: no child process, a memory limit, no desktop access |
//! | Linux | `SCM_RIGHTS` | a seccomp filter that lets it read, write and seek what is open and nothing else; no capabilities, no new privileges, not root where it can stop being root; a memory limit |
//! | macOS | `SCM_RIGHTS` | the `pure-computation` sandbox; the scanner watches its memory, which the system does not limit |
//!
//! On Windows the parent confines the process before it runs; a step that fails
//! means no process. On Unix the process confines itself before it reads its
//! first file and reports what it could not do. The one layer it insists on is
//! the filter or sandbox: without it [`confine`] fails and nothing is read.
//!
//! A Linux kernel without seccomp, such as Synology's, is the one exception, and only for a
//! helper that starts as root: it must then get all of an empty root folder
//! (`/var/empty`), an account of its own, no capabilities and no new processes.
//! That leaves it no file to open and nothing to run. It could still open a socket.
//!
//! `shut_in` does the same for the part of the hub that takes web requests.
//!
//! A frame is a length, a mark for an attached file, a handle (Windows), and the
//! message.

use std::io::{self, Read};

#[cfg(unix)]
mod unix;
#[cfg(target_os = "linux")]
pub use unix::shut_in;
#[cfg(unix)]
pub use unix::{confine, pipe, HelperLink, Link};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{confine, pipe, HelperLink, Link};

const HEADER: usize = 16;

/// Larger than any message the protocol has a use for.
const FRAME_LIMIT: usize = 64 << 20;

fn header(len: usize, file: Option<u64>) -> [u8; HEADER] {
    let mut out = [0; HEADER];
    out[..4].copy_from_slice(&(len as u32).to_le_bytes());
    out[4] = file.is_some() as u8;
    out[8..].copy_from_slice(&file.unwrap_or(0).to_le_bytes());
    out
}

/// The length and the handle in a header.
fn parse(header: &[u8; HEADER]) -> io::Result<(usize, Option<u64>)> {
    let mut len = [0; 4];
    len.copy_from_slice(&header[..4]);
    let len = u32::from_le_bytes(len) as usize;
    let mut handle = [0; 8];
    handle.copy_from_slice(&header[8..]);
    if len > FRAME_LIMIT {
        return Err(io::Error::other("a message is too long"));
    }
    Ok((len, (header[4] != 0).then(|| u64::from_le_bytes(handle))))
}

// Grows as data arrives, so a false length costs nothing.
fn body(from: &mut dyn Read, len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    from.take(len as u64).read_to_end(&mut out)?;
    if out.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(out)
}

/// One message from the helper, which never comes with a file.
pub fn read_frame(from: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut head = [0; HEADER];
    from.read_exact(&mut head)?;
    let (len, _) = parse(&head)?;
    body(from, len)
}
