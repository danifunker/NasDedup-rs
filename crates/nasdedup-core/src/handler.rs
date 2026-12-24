//! The trait every content handler implements (docs/BRIEF.md § Content handlers).
//!
//! A handler is given an open, read-only, seekable source and never a path. It
//! describes what is inside through [`IndexCtx`], which does everything else:
//! hashing, limits, opening archives inside archives, and storage
//! (`crate::contents`). Listing a member costs nothing; handing over its bytes
//! makes the context read all of them, so a handler asks
//! [`IndexCtx::wants_stream`] first where the format stores a checksum.
//!
//! An `Err` from [`Handler::index`] means the container is damaged or not
//! supported. What was listed before it is kept, with the error as a note.

use std::collections::BTreeMap;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// A seekable source. Handlers that can stream should only read forward.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// How sure a handler is that a file is its own, from the head and the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    No,
    /// The extension matches but the content does not confirm it.
    Maybe,
    /// The content carries this format's signature.
    Yes,
}

/// One thing found inside a container: an archive member, a partition, a file in a filesystem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryMeta {
    /// Its path inside the container, `/`-separated.
    pub path: String,
    /// `file`, `dir`, `symlink` or `hardlink`; in a disk image also `fork`, a Mac file's resource
    /// fork, and `partition`, one that no driver could read.
    pub kind: &'static str,
    /// `None` when the container does not say, as for a plain compressed file.
    pub size: Option<u64>,
    pub mtime_ns: Option<i64>,
    pub created_ns: Option<i64>,
    /// These times are by a clock whose time zone the container does not state.
    pub local_time: bool,
    /// The checksum the container stores for it, if any.
    pub crc32: Option<u32>,
}

/// What a file is that holds no others but can be compared with its like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LookKind {
    Music,
    Document,
    Video,
    Photo,
}

impl LookKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LookKind::Music => "music",
            LookKind::Document => "document",
            LookKind::Video => "video",
            LookKind::Photo => "photo",
        }
    }
}

/// What is known of a song, document or video beyond its bytes; of a disc, what films are on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub kind: LookKind,
    /// JSON: the `Facts` of [`crate::songs`], [`crate::documents`], [`crate::videos`] or
    /// [`crate::photos`].
    pub facts: String,
    /// What it is recognised by; empty when it could not be made.
    pub print: Vec<u32>,
}

impl Look {
    /// Whether it can be what a handler made. One in a helper may have been fooled.
    pub(crate) fn is_sound(&self) -> bool {
        let facts = match self.kind {
            LookKind::Music => serde_json::from_str::<crate::songs::Facts>(&self.facts).is_ok(),
            LookKind::Video => serde_json::from_str::<crate::videos::Facts>(&self.facts).is_ok(),
            LookKind::Photo => serde_json::from_str::<crate::photos::Facts>(&self.facts).is_ok(),
            LookKind::Document => {
                serde_json::from_str::<crate::documents::Facts>(&self.facts).is_ok()
            }
        };
        facts && self.facts.len() <= 16 << 10 && self.print.len() <= 16 << 10
    }

    pub(crate) fn print_bytes(&self) -> Vec<u8> {
        self.print.iter().flat_map(|n| n.to_le_bytes()).collect()
    }
}

/// Numbers of 32 bits, lowest byte first.
pub(crate) fn print_from(bytes: &[u8]) -> Vec<u32> {
    let numbers = bytes.chunks_exact(4);
    numbers
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// The ID the context gives an emitted entry, used to hand over its bytes or a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub usize);

/// What a handler writes its findings to. An `Err` from any of these means stop: a limit is
/// spent or the scan was cancelled. Return it with `?`.
pub trait IndexCtx {
    fn emit_entry(&mut self, meta: EntryMeta) -> Result<EntryId>;
    /// Whether the context needs this member's bytes: it has no stored checksum, or its name
    /// says it is a container itself.
    fn wants_stream(&self, meta: &EntryMeta) -> bool;
    /// Hand over a member's bytes, to be hashed and opened if a handler claims them. A read
    /// error becomes a note on the member and is not returned.
    fn emit_child_stream(&mut self, entry: EntryId, stream: &mut dyn Read) -> Result<()>;
    /// The same for a source that writes a member out itself, as file system drivers do. `write`
    /// is called once; an error of its own becomes a note on the member.
    fn emit_child_written(
        &mut self,
        entry: EntryId,
        write: &mut dyn FnMut(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<()>;
    /// The same in pieces, for a source that writes many members in one go: start one, hand over
    /// its bytes, end it, with what went wrong if something did. One at a time.
    fn child_starts(&mut self, entry: EntryId);
    fn child_bytes(&mut self, data: &[u8]) -> Result<()>;
    fn child_ends(&mut self, failed: Option<&std::io::Error>) -> Result<()>;
    /// Whether the scan was cancelled; for a handler that waits on something else.
    fn cancelled(&self) -> bool;
    /// A temporary copy of the container under a path of its own, for a program or library that
    /// needs one. It counts against the scratch budget and is deleted when dropped.
    fn scratch_copy(&mut self, src: &mut dyn ReadSeek, name: &str) -> Result<ScratchFile>;
    /// Count bytes that were decompressed only to get past them.
    fn skipped(&mut self, bytes: u64) -> Result<()>;
    /// What the file itself is like, for a handler that holds no files, or for a disc of films.
    fn emit_look(&mut self, look: Look);
    /// A warning about one member.
    fn note_entry(&mut self, entry: EntryId, note: &str);
    /// A warning about the container itself.
    fn emit_note(&mut self, note: &str);
}

/// A file of the agent's own, gone when this is dropped.
pub struct ScratchFile {
    pub(crate) path: tempfile::TempPath,
    pub(crate) _space: Reserved,
}

impl ScratchFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Scratch bytes in use, given back on drop.
pub(crate) struct Reserved {
    pub bytes: u64,
    pub used: Arc<AtomicU64>,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub trait Handler: Send + Sync {
    /// Stable ID stored with every container this handler indexed, e.g. `zip`.
    fn id(&self) -> &str;
    /// Bump to make the next scan re-index what this handler covers.
    fn version(&self) -> u32;
    /// Whether it hands the file to an outside program, and so cannot run in the confined helper.
    fn runs_outside(&self) -> bool {
        false
    }
    /// False for one that says what a file is like and lists no members. A member of an archive
    /// is not unpacked for it.
    fn holds_files(&self) -> bool {
        true
    }
    /// Whether `index` only reads forward, apart from going back over the first 64 KiB before it
    /// has read further. It is then fed from the read that hashes the file, and any other seek fails.
    fn streams(&self) -> bool {
        false
    }
    /// `head` is up to the first 64 KiB, or empty when only the name is known yet.
    fn sniff(&self, head: &[u8], name: &str) -> Confidence;
    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()>;
}

/// The handlers a scan may use.
#[derive(Clone, Default)]
pub struct Registry(Vec<Arc<dyn Handler>>);

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|h| h.id()))
            .finish()
    }
}

impl Registry {
    pub fn new(handlers: Vec<Arc<dyn Handler>>) -> Self {
        Registry(handlers)
    }

    /// These handlers, then those of `other`; for tests.
    #[doc(hidden)]
    pub fn joined(mut self, other: Registry) -> Self {
        self.0.extend(other.0);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Only the handlers that run an outside program.
    pub(crate) fn outside(&self) -> Registry {
        let outside = self.0.iter().filter(|h| h.runs_outside());
        Registry(outside.cloned().collect())
    }

    /// The handler whose signature `head` carries. The name alone never opens a file.
    pub fn claim(&self, head: &[u8], name: &str) -> Option<&Arc<dyn Handler>> {
        let mut all = self.0.iter();
        all.find(|h| h.sniff(head, name) == Confidence::Yes)
    }

    /// Whether a name looks like something a handler opens.
    pub fn may_open(&self, name: &str) -> bool {
        let mut all = self.0.iter().filter(|h| h.holds_files());
        all.any(|h| h.sniff(&[], name) != Confidence::No)
    }

    /// Whether the handler of this ID lists members. One this build does not have does.
    pub(crate) fn holds_files(&self, id: &str) -> bool {
        let handler = self.0.iter().find(|h| h.id() == id);
        handler.is_none_or(|h| h.holds_files())
    }

    pub fn version_of(&self, id: &str) -> Option<u32> {
        self.0.iter().find(|h| h.id() == id).map(|h| h.version())
    }

    /// Changes when a handler is added, removed or bumped, so files nobody claimed are
    /// looked at again.
    pub fn signature(&self) -> u32 {
        let all: BTreeMap<_, _> = self.0.iter().map(|h| (h.id(), h.version())).collect();
        crc32fast::hash(format!("{all:?}").as_bytes())
    }
}
