//! Where an image's bytes come from. A source hands out independent readers,
//! because every filesystem driver takes its reader by value.

use std::fs::File;
use std::io::{self, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, ThreadId};

/// A seekable, sendable byte stream over the decoded image.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

pub trait ImageSource: Send + Sync {
    /// A fresh reader positioned at the start of the image.
    fn open(&self) -> io::Result<Box<dyn ReadSeek>>;
    /// The decoded image's size in bytes.
    fn size(&self) -> io::Result<u64>;
}

/// A raw image file on disk, opened read-only.
#[derive(Debug, Clone)]
pub struct FileSource {
    path: PathBuf,
}

impl FileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        FileSource { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ImageSource for FileSource {
    fn open(&self) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(File::open(&self.path)?))
    }

    fn size(&self) -> io::Result<u64> {
        Ok(std::fs::metadata(&self.path)?.len())
    }
}

/// An image held in memory: small images, tests, and members already extracted from an archive.
#[derive(Debug, Clone)]
pub struct MemSource {
    bytes: Arc<[u8]>,
}

impl MemSource {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        MemSource {
            bytes: bytes.into(),
        }
    }
}

impl ImageSource for MemSource {
    fn open(&self) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(Cursor::new(self.bytes.clone())))
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.bytes.len() as u64)
    }
}

/// A reader that is lent, for as long as the drivers need it.
///
/// They ask for one that may be sent to another thread, which a lent one may not be. None of
/// them starts a thread; should one ever do so, the reader refuses there, so that
/// saying it can be sent stays true.
struct Lent<'a, R: ?Sized> {
    reader: &'a mut R,
    home: ThreadId,
}

// SAFETY: the reader is only ever touched on the thread it was lent on, which every access
// checks. Dropping a `&mut` does nothing.
unsafe impl<R: ?Sized> Send for Lent<'_, R> {}

impl<R: ?Sized> Lent<'_, R> {
    fn at_home(&mut self) -> io::Result<&mut R> {
        if thread::current().id() != self.home {
            return Err(io::Error::other("read on another thread"));
        }
        Ok(self.reader)
    }
}

impl<R: Read + ?Sized> Read for Lent<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.at_home()?.read(buf)
    }
}

impl<R: Seek + ?Sized> Seek for Lent<'_, R> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.at_home()?.seek(to)
    }
}

/// Lend a reader to this crate.
pub fn borrow<'a, R: Read + Seek + ?Sized>(reader: &'a mut R) -> Box<dyn ReadSeek + 'a> {
    Box::new(Lent {
        reader,
        home: thread::current().id(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lent_reader_is_read_at_home_only() {
        let mut bytes = Cursor::new(vec![1, 2, 3]);
        let mut lent = borrow(&mut bytes);
        assert_eq!(lent.read(&mut [0; 2]).unwrap(), 2);
        std::thread::scope(|s| {
            let away = s.spawn(|| lent.read(&mut [0; 1]).is_err());
            assert!(away.join().unwrap());
        });
        assert_eq!(lent.stream_position().unwrap(), 2);
    }
}
