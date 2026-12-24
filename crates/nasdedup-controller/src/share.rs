//! The combined index of the hub on another computer: the file as it is, in blocks of which only
//! those that differ are sent. The hub remembers nothing of who has what.
//!
//! - The hub makes a **snapshot** of its combined index and tells it apart by a **stamp**, which
//!   changes when anything in the index did. SQLite keeps what did not change where it was, so
//!   most blocks of the next snapshot are the same.
//! - The other computer sends the digests of the blocks it has, whatever file they are from, and
//!   gets the others. It puts the new file together beside the old one, checks it, and
//!   only then names it as the one to read ([`current`]). Whoever reads the old one goes on.
//!
//! There is no network here; `link` and the hub carry it. Only files of our own, in the folder of
//! the database, are written here.

#![allow(clippy::disallowed_methods)]

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use nasdedup_core::hash::hex;
use nasdedup_core::sync::share as copy;
use nasdedup_core::Db;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use nasdedup_core::sync::share::{snapshot, stamp};

pub const BLOCK: usize = 64 << 10;
pub type BlockSum = [u8; 32];

/// Fill `buf` as far as the file goes.
fn fill(file: &mut File, buf: &mut Vec<u8>) -> Result<()> {
    buf.clear();
    Read::by_ref(file).take(BLOCK as u64).read_to_end(buf)?;
    Ok(())
}

/// The digest of every block of a file; none when there is no such file.
pub fn sums(path: &Path) -> Result<Vec<BlockSum>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let (mut out, mut buf) = (Vec::new(), Vec::new());
    loop {
        fill(&mut file, &mut buf)?;
        if buf.is_empty() {
            return Ok(out);
        }
        out.push(Sha256::digest(&buf).into());
    }
}

/// One digest of all, by which the other side knows that it has the same file.
pub fn total(sums: &[BlockSum]) -> String {
    let mut sha = Sha256::new();
    sums.iter().for_each(|s| sha.update(s));
    hex(&sha.finalize())
}

/// Digests as they travel, and back.
pub fn packed(sums: &[BlockSum]) -> Vec<u8> {
    sums.concat()
}

pub fn unpacked(bytes: &[u8]) -> Result<Vec<BlockSum>> {
    let (all, rest) = bytes.as_chunks::<32>();
    match rest.is_empty() {
        true => Ok(all.to_vec()),
        false => bail!("not a list of digests"),
    }
}

/// Which blocks of the new file the other side does not have at the same place.
pub fn differing(new: &[BlockSum], theirs: &[BlockSum]) -> Vec<u32> {
    let differs = |(i, sum): (usize, &BlockSum)| (theirs.get(i) != Some(sum)).then_some(i as u32);
    new.iter().enumerate().filter_map(differs).collect()
}

/// One block as it travels: its number, then its bytes.
pub fn block(file: &mut File, number: u32) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(number as u64 * BLOCK as u64))?;
    let mut buf = Vec::new();
    fill(file, &mut buf)?;
    let mut out = number.to_le_bytes().to_vec();
    out.append(&mut buf);
    Ok(out)
}

/// What the other computer reads now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Current {
    pub file: String,
    pub stamp: String,
    /// Unix seconds.
    pub at: i64,
}

fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

fn folder(own: &Path) -> PathBuf {
    own.with_file_name("shared")
}

/// The hub's index as this computer has it, beside its own at `own`.
pub fn current(own: &Path) -> Option<(PathBuf, Current)> {
    let folder = folder(own);
    let text = fs::read(folder.join("current.json")).ok()?;
    let now: Current = serde_json::from_slice(&text).ok()?;
    // Only a name of ours.
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.';
    let path = folder.join(&now.file);
    (now.file.chars().all(plain) && path.exists()).then_some((path, now))
}

/// Forget it, such as when this computer has no hub any more.
pub fn forget(own: &Path) -> Result<()> {
    let folder = folder(own);
    match fs::read_dir(&folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(files) => {
            for f in files {
                fs::remove_file(f?.path())?;
            }
        }
    }
    Ok(fs::remove_dir(folder)?)
}

/// A new file that is put together from the old one and the blocks that come in.
pub struct Assembly {
    own: PathBuf,
    path: PathBuf,
    file: File,
    stamp: String,
    size: u64,
}

impl Assembly {
    pub fn begin(own: &Path, stamp: &str, size: u64) -> Result<Self> {
        let plain = stamp.bytes().all(|b| b.is_ascii_hexdigit());
        if !plain || stamp.len() != 32 {
            bail!("not the stamp of an index");
        }
        let folder = folder(own);
        fs::create_dir_all(&folder)?;
        let path = folder.join("coming");
        match current(own) {
            Some((old, _)) => drop(fs::copy(old, &path)?),
            None => drop(File::create(&path)?),
        }
        let file = File::options().read(true).write(true).open(&path)?;
        file.set_len(size)?;
        Ok(Assembly {
            own: own.to_path_buf(),
            path,
            file,
            stamp: stamp.to_string(),
            size,
        })
    }

    pub fn add(&mut self, block: &[u8]) -> Result<()> {
        let Some((number, bytes)) = block.split_first_chunk::<4>() else {
            bail!("a block without a number");
        };
        let at = u32::from_le_bytes(*number) as u64 * BLOCK as u64;
        if bytes.len() > BLOCK || at + bytes.len() as u64 > self.size {
            bail!("a block that is not part of the index");
        }
        self.file.seek(SeekFrom::Start(at))?;
        Ok(self.file.write_all(bytes)?)
    }

    /// Check it against the hub's digest, and have it read from now on, by the computer with
    /// this ID.
    pub fn finish(self, expected: &str, me: &str) -> Result<PathBuf> {
        self.file.sync_all()?;
        drop(self.file);
        if total(&sums(&self.path)?) != expected {
            fs::remove_file(&self.path)?;
            bail!("the index that came in is not whole; it is fetched again");
        }
        let folder = folder(&self.own);
        let name = format!("{}.db", self.stamp);
        let path = folder.join(&name);
        // Left by one that did not get to the end.
        for ending in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(folder.join(format!("{name}{ending}")));
        }
        fs::rename(&self.path, &path).context("putting the new index in place")?;
        copy::belongs_to(&Db::open(&path)?, me)?;
        let now = Current {
            file: name.clone(),
            stamp: self.stamp,
            at: now(),
        };
        let new = folder.join("current.new");
        fs::write(&new, serde_json::to_vec(&now)?)?;
        fs::rename(&new, folder.join("current.json"))?;
        // Those before it, unless somebody still reads one; then the next time.
        for f in fs::read_dir(&folder)?.flatten() {
            let old = f.file_name().to_string_lossy().into_owned();
            if old != "current.json" && !old.starts_with(&name) {
                let _ = fs::remove_file(f.path());
            }
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_travels_and_the_copy_is_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = Db::open(&tmp.path().join("hub.db")).unwrap();
        let own = tmp.path().join("agent.db");
        let shot = tmp.path().join("shot.db");
        let write = |from: usize, to: usize| {
            for i in from..to {
                hub.set_meta(&format!("k{i:06}"), &"x".repeat(200)).unwrap();
            }
        };
        let fetch = |stamp: &str| {
            let _ = fs::remove_file(&shot);
            snapshot(&hub, &shot).unwrap();
            let new = sums(&shot).unwrap();
            let have = current(&own).map_or(Vec::new(), |(path, _)| sums(&path).unwrap());
            let have = unpacked(&packed(&have)).unwrap();
            let size = fs::metadata(&shot).unwrap().len();
            let mut put = Assembly::begin(&own, stamp, size).unwrap();
            let wanted = differing(&new, &have);
            let mut file = File::open(&shot).unwrap();
            for n in &wanted {
                put.add(&block(&mut file, *n).unwrap()).unwrap();
            }
            put.finish(&total(&new), "me").unwrap();
            (wanted.len(), new.len())
        };
        write(0, 10_000);
        let (sent, all) = fetch(&"a".repeat(32));
        assert_eq!(sent, all);
        write(10_000, 10_010);
        let (sent, all) = fetch(&"b".repeat(32));
        // Two of them are for what this computer wrote into its copy.
        assert!(all > 30 && sent <= 8, "{sent} of {all}");
        let (path, now) = current(&own).unwrap();
        assert_eq!(now.stamp, "b".repeat(32));
        let copy = Db::open(&path).unwrap();
        assert!(copy.meta("k010009").unwrap().is_some());
        drop(copy);
        // A copy that is not whole is never read.
        let put = Assembly::begin(&own, &"c".repeat(32), 100).unwrap();
        assert!(put.finish(&"0".repeat(64), "me").is_err());
        assert_eq!(current(&own).unwrap().1.stamp, "b".repeat(32));
        assert!(Assembly::begin(&own, "../../x", 1).is_err());
        forget(&own).unwrap();
        assert!(current(&own).is_none());
    }
}
