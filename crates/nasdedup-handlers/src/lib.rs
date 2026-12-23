//! Built-in content handlers, each behind a cargo feature so a target that
//! cannot build one C dependency still gets the rest.
//!
//! [`registry`] is every handler this build has, for archives, discs and disk
//! images. A handler sees an open reader and never a path; limits,
//! hashing and archives inside archives are `nasdedup-core`'s `contents` module.

// The write ban (clippy.toml): a handler is given a reader and opens nothing itself.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![forbid(unsafe_code)]

use std::sync::Arc;

#[cfg(any(feature = "sevenz", feature = "tar"))]
use nasdedup_core::handler::IndexCtx;
use nasdedup_core::handler::{Confidence, Handler};
use nasdedup_core::rules::ExternalDef;
use nasdedup_core::Registry;

#[cfg(feature = "sevenz")]
mod archive_7z;
#[cfg(feature = "cab")]
mod archive_cab;
#[cfg(feature = "lha")]
mod archive_lha;
mod archive_rar;
#[cfg(feature = "tar")]
mod archive_tar;
#[cfg(feature = "zip")]
mod archive_zip;
pub mod codec;
mod external;
#[cfg(feature = "chd")]
mod image_chd;
#[cfg(feature = "disc")]
mod image_disc;
#[cfg(feature = "rb-disk")]
mod image_disk;

/// Every archive handler in this build, then the outside programs the rules name.
pub fn registry(externals: &[ExternalDef]) -> Registry {
    let mut handlers: Vec<Arc<dyn Handler>> = vec![
        #[cfg(feature = "zip")]
        Arc::new(archive_zip::Zip),
        #[cfg(feature = "sevenz")]
        Arc::new(archive_7z::SevenZ),
        Arc::new(archive_rar::Rar),
        #[cfg(feature = "cab")]
        Arc::new(archive_cab::Cab),
        #[cfg(feature = "lha")]
        Arc::new(archive_lha::Lha),
        #[cfg(feature = "chd")]
        Arc::new(image_chd::Chd),
        #[cfg(feature = "disc")]
        Arc::new(image_disc::Iso),
        #[cfg(feature = "disc")]
        Arc::new(image_disc::RawSectors),
        // After the others: a tar is known by a checksum, not by a mark of its own.
        #[cfg(feature = "tar")]
        Arc::new(archive_tar::Compressed),
        #[cfg(feature = "tar")]
        Arc::new(archive_tar::Tar),
        // Last: a boot sector is little to go by.
        #[cfg(feature = "rb-disk")]
        Arc::new(image_disk::Disk),
    ];
    for def in externals {
        if let Some(program) = external::External::new(def) {
            handlers.push(Arc::new(program));
        }
    }
    Registry::new(handlers)
}

/// Keeps what became of a reader, of which the context only makes a note on the member.
#[cfg(any(feature = "lha", feature = "tar"))]
struct Remembers<R> {
    inner: R,
    bytes: u64,
    failed: Option<String>,
}

#[cfg(any(feature = "lha", feature = "tar"))]
impl<R> Remembers<R> {
    fn new(inner: R) -> Self {
        Remembers {
            inner,
            bytes: 0,
            failed: None,
        }
    }
}

#[cfg(any(feature = "lha", feature = "tar"))]
impl<R: std::io::Read> std::io::Read for Remembers<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf);
        match &read {
            Ok(n) => self.bytes += *n as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => self.failed = Some(e.to_string()),
        }
        read
    }
}

/// Read a member to its end without looking at it, where the next one starts behind it.
#[cfg(any(feature = "sevenz", feature = "tar"))]
fn skip(member: &mut dyn std::io::Read, ctx: &mut dyn IndexCtx) -> anyhow::Result<()> {
    let mut buf = vec![0; 64 << 10];
    loop {
        match member.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => ctx.skipped(n as u64)?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// `Maybe` when the name has one of these extensions.
fn by_extension(name: &str, extensions: &[&str]) -> Confidence {
    let ending = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    if ending.is_some_and(|e| extensions.contains(&e.as_str())) {
        Confidence::Maybe
    } else {
        Confidence::No
    }
}

/// A member's path as stored: `/` between folders, none at either end, no `./` in front.
fn clean_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./").trim_matches('/').to_string()
}

/// A Windows file time (100 ns since 1601) as Unix nanoseconds.
fn from_filetime(ticks: u64) -> i64 {
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
    let ticks = i64::try_from(ticks).unwrap_or(i64::MAX);
    ticks.saturating_sub(EPOCH_DIFF).saturating_mul(100)
}

/// The handler features compiled into this build, for `nasdedup --version`-style reports.
pub fn compiled_features() -> Vec<&'static str> {
    let all = [
        ("gzip", cfg!(feature = "gzip")),
        ("bzip2", cfg!(feature = "bzip2")),
        ("xz", cfg!(feature = "xz")),
        ("zstd", cfg!(feature = "zstd")),
        ("zip", cfg!(feature = "zip")),
        ("tar", cfg!(feature = "tar")),
        ("7z", cfg!(feature = "sevenz")),
        ("lha", cfg!(feature = "lha")),
        ("cab", cfg!(feature = "cab")),
        ("chd", cfg!(feature = "chd")),
        ("disc", cfg!(feature = "disc")),
        ("rar-list", true),
        ("rar", cfg!(feature = "rar")),
        ("rb-disk", cfg!(feature = "rb-disk")),
    ];
    all.iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| *name)
        .collect()
}
