//! Looking at one file of the index before deciding about it, for a shell that shows it itself.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use nasdedup_core::{peek, Db};

use crate::Failure;

/// A file this computer has, open for reading.
pub struct Peek {
    file: File,
    pub size: u64,
}

impl Peek {
    /// `None` when it is not in the index, not here, or cannot be read.
    pub fn open(index: &Path, volume: &str, path: &str) -> Result<Option<Self>, Failure> {
        let found = peek::open(&Db::open(index)?, volume, path)?;
        Ok(found.map(|(file, size)| Peek { file, size }))
    }

    pub fn read(&mut self, from: u64, most: u64) -> Result<Vec<u8>, Failure> {
        let mut out = Vec::new();
        let read = self.file.seek(SeekFrom::Start(from)).and_then(|_| {
            let mut part = Read::by_ref(&mut self.file).take(most);
            part.read_to_end(&mut out)
        });
        read.map_err(|e| Failure::from_io(&e, "reading a file"))?;
        Ok(out)
    }
}

/// Whether this computer has a file of the index now.
pub fn is_here(index: &Path, volume: &str, path: &str) -> bool {
    let found = Db::open(index).and_then(|db| peek::find(&db, volume, path));
    found.is_ok_and(|at| at.is_some())
}

/// The very small copy that is kept of a picture, as a BMP.
pub fn tiny(index: &Path, volume: &str, path: &str) -> Result<Option<Vec<u8>>, Failure> {
    Ok(peek::tiny(&Db::open(index)?, volume, path)?)
}
