//! Opening containers (level 3): runs a handler over an open file, enforces the
//! limits, and hands what it lists to a [`Host`].
//!
//! The engine here knows no path, no database and no process. It runs in the
//! confined helper (`helper.rs`), whose host talks to the scanner, or inside
//! the scanner for outside programs and tests, whose host is the database
//! (`opener.rs`).
//!
//! What keeps a hostile or damaged archive from hurting a scan:
//!
//! - **Depth**: an archive inside an archive is opened down to `Limits::depth`.
//! - **Expanded bytes**, per container and per scan, and the **ratio** of
//!   expanded to stored bytes, stop an archive bomb. Only bytes really
//!   decompressed count, so a lying header gains nothing.
//! - **Members** per container bound the memory a listing takes.
//! - **Scratch**: an archive inside an archive is copied to a temporary file,
//!   because formats need seeking; all such files together stay inside a budget.
//!   They live in the agent's own folder and the system deletes them on close.
//! - A **panic** in a parser is caught and becomes a note, like any error.
//!
//! A container cut short is stored with what was listed, `complete = 0` and a
//! note, and is not tried again until its handler's version changes, unless it was
//! the scan's own limit that ran out: then the next scan opens it again. A file that
//! could not be read, or changed while being read, stores nothing.

use std::io::{BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::handler::{
    EntryId, EntryMeta, Handler, IndexCtx, Look, ReadSeek, Registry, ScratchFile,
};
use crate::hash::{self, SNIFF_LEN};
use crate::rules::Limits;

/// An archive inside an archive stays in memory up to this size; beyond it, in a file.
const SCRATCH_IN_MEMORY: usize = 1 << 20;

/// The ratio limit only applies past this: a small file of zeros is no bomb.
const RATIO_FLOOR: u64 = 64 << 20;

/// Notes kept per container and per member; a badly damaged archive could give thousands.
const NOTES_KEPT: usize = 5;

/// Bytes of a member's path that are kept. No system allows a path near this long.
const PATH_LIMIT: usize = 32 << 10;

pub(crate) const TOO_LARGE: &str = "not opened: larger than the scratch space allowed";
/// Says nothing about the archive itself: the next scan tries it again.
pub(crate) const SCAN_SPENT: &str = "stopped: more expanded bytes than one scan may have";
const NOT_WRITTEN: &str = "not opened: the scratch folder could not be written";

pub(crate) type Hash = [u8; 32];

/// A temporary file.
pub(crate) trait Spool: Read + Write + Seek {}
impl<T: Read + Write + Seek> Spool for T {}

/// What the engine asks of whoever runs it.
pub(crate) trait Host {
    /// Whether content still has to be opened, and by this caller.
    fn claim(&self, hash: &Hash) -> Result<bool>;
    /// Give a claim back unused.
    fn unclaim(&self, hash: &Hash);
    fn store(&self, hash: &Hash, listing: Listing) -> Result<()>;
    /// Whether to stop now. Asked often, so it is also a sign of life.
    fn stopped(&self) -> bool;
    /// Count decompressed bytes; returns the whole scan's total.
    fn spend(&self, bytes: u64) -> u64;
    /// Take scratch space from the budget; false when there is not that much left.
    fn reserve(&self, bytes: u64) -> bool;
    fn release(&self, bytes: u64);
    fn has_scratch(&self) -> bool;
    /// An empty temporary file. At most one is in use at each depth.
    fn spool(&self, depth: u32) -> std::io::Result<Box<dyn Spool + '_>>;
    fn scratch_copy(&self, src: &mut dyn ReadSeek, name: &str) -> Result<ScratchFile>;
}

pub(crate) struct Member {
    pub meta: EntryMeta,
    /// CRC32 as computed when the container stores none.
    pub crc32: Option<u32>,
    pub content: Option<Hash>,
    pub detected_type: Option<String>,
    pub note: Option<String>,
}

pub(crate) struct Listing {
    pub handler_id: String,
    pub version: u32,
    pub members: Vec<Member>,
    pub expanded: u64,
    pub complete: bool,
    pub notes: Vec<String>,
    /// What the file itself is like, for a song or document.
    pub look: Option<Look>,
}

/// What came of looking into one file.
pub(crate) enum Found {
    /// No handler claims it.
    Nothing,
    Listing(Listing),
    /// The file itself could not be read.
    Unreadable(String),
    Stopped,
}

/// The file being opened. Remembers a failed read, to tell a bad disk from a bad archive.
struct Source<'a> {
    file: std::fs::File,
    host: &'a dyn Host,
    failed: Option<String>,
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.host.stopped() {
            return Err(std::io::Error::other("cancelled"));
        }
        self.file.read(buf).inspect_err(|e| {
            if e.kind() != std::io::ErrorKind::Interrupted {
                self.failed = Some(e.to_string());
            }
        })
    }
}

impl Seek for Source<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// A source that cannot go back: a pipe the scanner feeds. Its first bytes are kept, so that they
/// can be looked at before the handler starts.
struct Forward<R> {
    head: Vec<u8>,
    rest: R,
    /// Where `rest` is.
    reached: u64,
    /// Where the reader is: at `reached`, or before it inside `head`.
    pos: u64,
}

impl<R: Read> Forward<R> {
    fn new(mut rest: R) -> std::io::Result<Self> {
        let mut head = Vec::new();
        (&mut rest).take(SNIFF_LEN as u64).read_to_end(&mut head)?;
        Ok(Forward {
            reached: head.len() as u64,
            head,
            rest,
            pos: 0,
        })
    }
}

impl<R: Read> Read for Forward<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = if self.pos < self.reached {
            (&self.head[self.pos as usize..]).read(buf)?
        } else {
            let n = self.rest.read(buf)?;
            self.reached += n as u64;
            n
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R> Seek for Forward<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(_) => None,
        };
        let within_head = self.reached == self.head.len() as u64;
        match target {
            Some(n) if n == self.pos || (within_head && n <= self.reached) => {
                self.pos = n;
                Ok(n)
            }
            _ => Err(std::io::Error::other("this file is read front to back")),
        }
    }
}

/// One file to look into.
pub(crate) struct Input<'a> {
    pub file: std::fs::File,
    pub size: u64,
    pub name: &'a str,
    /// The file is a pipe that brings the bytes, for a handler that only reads forward.
    pub stream: bool,
}

pub(crate) struct Engine<'a> {
    pub registry: &'a Registry,
    pub limits: Limits,
    pub host: &'a dyn Host,
}

impl Engine<'_> {
    /// Find the handler for a file and list what is inside. `started` hears its ID first.
    pub fn open(&self, input: Input<'_>, started: &dyn Fn(&str)) -> Result<Found> {
        let Input {
            file, size, name, ..
        } = input;
        let source = Source {
            file,
            host: self.host,
            failed: None,
        };
        let mut src = BufReader::with_capacity(SNIFF_LEN, source);
        let found = if input.stream {
            match Forward::new(&mut src) {
                Err(e) => Found::Unreadable(e.to_string()),
                Ok(mut src) => {
                    let head = src.head.clone();
                    self.look(&head, &mut src, size, name, started)?
                }
            }
        } else {
            let mut head = Vec::new();
            let read = src
                .rewind()
                .and_then(|()| (&mut src).take(SNIFF_LEN as u64).read_to_end(&mut head))
                .and_then(|_| src.rewind());
            match read {
                Err(e) => Found::Unreadable(e.to_string()),
                Ok(()) => self.look(&head, &mut src, size, name, started)?,
            }
        };
        if self.host.stopped() {
            return Ok(Found::Stopped);
        }
        Ok(match src.get_mut().failed.take() {
            Some(e) => Found::Unreadable(e),
            None => found,
        })
    }

    fn look(
        &self,
        head: &[u8],
        src: &mut dyn ReadSeek,
        size: u64,
        name: &str,
        started: &dyn Fn(&str),
    ) -> Result<Found> {
        let Some(handler) = self.registry.claim(head, name) else {
            return Ok(Found::Nothing);
        };
        started(handler.id());
        let listing = self.list(handler.as_ref(), src, size, name, 0)?;
        Ok(Found::Listing(listing))
    }

    fn list(
        &self,
        handler: &dyn Handler,
        src: &mut dyn ReadSeek,
        stored_bytes: u64,
        name: &str,
        depth: u32,
    ) -> Result<Listing> {
        let mut ctx = Ctx {
            child: None,
            engine: self,
            depth,
            stored_bytes,
            members: Vec::new(),
            expanded: 0,
            notes: Vec::new(),
            look: None,
            stopped: false,
            broken: None,
        };
        let run = AssertUnwindSafe(|| handler.index(src, name, &mut ctx));
        let result = catch_unwind(run);
        if let Some(e) = ctx.broken.take() {
            return Err(e);
        }
        let complete = match result {
            _ if ctx.stopped => false,
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                ctx.emit_note(&format!("{e:#}"));
                false
            }
            Err(_) => {
                ctx.emit_note("the handler failed on this file");
                false
            }
        };
        Ok(Listing {
            handler_id: handler.id().to_string(),
            version: handler.version(),
            members: ctx.members,
            expanded: ctx.expanded,
            complete,
            notes: ctx.notes,
            look: ctx.look,
        })
    }
}

pub(crate) fn join_notes(notes: &[String]) -> Option<String> {
    (!notes.is_empty()).then(|| notes.join("; "))
}

struct Ctx<'o, 'a> {
    child: Option<Child<'a>>,
    engine: &'o Engine<'a>,
    depth: u32,
    /// The container's own size, which the ratio limit compares with.
    stored_bytes: u64,
    members: Vec<Member>,
    expanded: u64,
    notes: Vec<String>,
    look: Option<Look>,
    /// A limit was spent or the scan cancelled; the note says which.
    stopped: bool,
    /// The database failed: nothing to do with the container, and the scan must hear of it.
    broken: Option<anyhow::Error>,
}

/// A copy of a member on its way to be opened, in memory while it is small.
struct Spill<'a> {
    host: &'a dyn Host,
    depth: u32,
    memory: Vec<u8>,
    file: Option<Box<dyn Spool + 'a>>,
    bytes: u64,
}

impl Drop for Spill<'_> {
    fn drop(&mut self) {
        self.host.release(self.bytes);
    }
}

impl Spill<'_> {
    fn write(&mut self, data: &[u8]) -> Result<(), &'static str> {
        if !self.host.reserve(data.len() as u64) {
            return Err(TOO_LARGE);
        }
        self.bytes += data.len() as u64;
        if self.file.is_none() {
            if self.memory.len() + data.len() <= SCRATCH_IN_MEMORY {
                self.memory.extend_from_slice(data);
                return Ok(());
            }
            let mut file = self.host.spool(self.depth).map_err(|_| NOT_WRITTEN)?;
            file.write_all(&self.memory).map_err(|_| NOT_WRITTEN)?;
            self.memory = Vec::new();
            self.file = Some(file);
        }
        let file = self.file.as_mut().expect("made above");
        file.write_all(data).map_err(|_| NOT_WRITTEN)
    }

    fn reader(&mut self) -> std::io::Result<Box<dyn ReadSeek + '_>> {
        Ok(match &mut self.file {
            Some(file) => {
                file.rewind()?;
                Box::new(file)
            }
            None => Box::new(Cursor::new(&self.memory[..])),
        })
    }
}

/// A member's bytes on their way through: hashed, and copied if a handler claims them.
struct Intake<'a> {
    sha: Sha256,
    crc: crc32fast::Hasher,
    total: u64,
    nested: Option<(Spill<'a>, &'a dyn Handler)>,
}

impl Intake<'_> {
    fn new() -> Self {
        Intake {
            sha: Sha256::new(),
            crc: crc32fast::Hasher::new(),
            total: 0,
            nested: None,
        }
    }
}

/// A member that is being handed over. Its bytes are passed on in pieces of [`SNIFF_LEN`], the
/// first of which is what handlers know their files by.
struct Child<'a> {
    entry: EntryId,
    intake: Intake<'a>,
    buf: Vec<u8>,
}

/// Where a source writes a member to.
struct Sink<'c> {
    ctx: &'c mut dyn IndexCtx,
    /// Why nothing more is taken.
    stop: Option<anyhow::Error>,
}

impl Write for Sink<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.ctx.child_bytes(data).map_err(|e| {
            self.stop = Some(e);
            std::io::Error::other("stopped")
        })?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> Ctx<'_, 'a> {
    /// A member whose bytes did not all come.
    fn unread(&mut self, entry: EntryId, e: &std::io::Error) -> Result<()> {
        // Cancelled reads fail too, and are not the member's fault.
        self.spend(0)?;
        self.note_entry(entry, &format!("could not be read: {e}"));
        Ok(())
    }

    fn take_in(&mut self, entry: EntryId, intake: &mut Intake<'a>, data: &[u8]) -> Result<()> {
        let EntryId(i) = entry;
        let (engine, host) = (self.engine, self.engine.host);
        if intake.total == 0 {
            self.members[i].detected_type = hash::sniff(data);
            let path = self.members[i].meta.path.clone();
            let handler = engine.registry.claim(data, &path);
            if let Some(handler) = handler.filter(|h| h.holds_files()) {
                if self.depth + 1 >= engine.limits.depth {
                    self.note_entry(entry, "not opened: nested too deeply");
                } else if !host.has_scratch() {
                    self.note_entry(entry, "not opened: there is no scratch folder");
                } else {
                    let spill = Spill {
                        host,
                        depth: self.depth,
                        memory: Vec::new(),
                        file: None,
                        bytes: 0,
                    };
                    intake.nested = Some((spill, handler.as_ref()));
                }
            }
        }
        self.spend(data.len() as u64)?;
        intake.sha.update(data);
        intake.crc.update(data);
        intake.total += data.len() as u64;
        if let Some((spill, _)) = &mut intake.nested {
            if let Err(why) = spill.write(data) {
                intake.nested = None;
                self.note_entry(entry, why);
            }
        }
        Ok(())
    }

    fn all_in(&mut self, entry: EntryId, intake: Intake<'a>) -> Result<()> {
        let EntryId(i) = entry;
        let total = intake.total;
        if let Some(stated) = self.members[i].meta.size.filter(|stated| total < *stated) {
            // What came is part of a file: its hash would be that of nothing on any disk.
            let note = format!("cut short: {total} of {stated} bytes are there");
            self.note_entry(entry, &note);
            return Ok(());
        }
        let hash: Hash = intake.sha.finalize().into();
        let crc = intake.crc.finalize();
        let member = &mut self.members[i];
        member.content = Some(hash);
        member.crc32 = Some(crc);
        if member.meta.crc32.is_some_and(|stored| stored != crc) {
            self.note_entry(entry, "its checksum does not match");
        }
        // When the header lied, what came out is what counts.
        let stated = self.members[i].meta.size.replace(total);
        if stated.is_some_and(|stated| stated != total) {
            self.note_entry(entry, "its size was not the one stated");
        }
        if let Some((spill, handler)) = intake.nested {
            self.open_nested(i, &hash, spill, handler);
            if self.broken.is_some() {
                return self.stop("the index could not be written");
            }
        }
        Ok(())
    }

    fn stop<T>(&mut self, why: &str) -> Result<T> {
        if !self.stopped {
            self.stopped = true;
            self.emit_note(why);
        }
        bail!("{why}")
    }

    /// Count decompressed bytes against every limit.
    fn spend(&mut self, bytes: u64) -> Result<()> {
        let limits = &self.engine.limits;
        self.expanded += bytes;
        let in_scan = self.engine.host.spend(bytes);
        if self.engine.host.stopped() {
            return self.stop("cancelled");
        }
        if self.expanded > limits.container_bytes {
            return self.stop("stopped: more expanded bytes than one container may have");
        }
        if in_scan > limits.scan_bytes {
            return self.stop(SCAN_SPENT);
        }
        let allowed = self.stored_bytes.saturating_mul(limits.ratio);
        if self.expanded > allowed.max(RATIO_FLOOR) {
            return self.stop("stopped: it expands more than an honest archive does");
        }
        Ok(())
    }

    /// Open a member that is a container, from its copy in scratch.
    fn open_nested(&mut self, i: usize, hash: &Hash, mut spill: Spill<'_>, handler: &dyn Handler) {
        let host = self.engine.host;
        let outcome = host.claim(hash).and_then(|mine| {
            if !mine {
                return Ok(());
            }
            let name = self.members[i].meta.path.clone();
            let name = name.rsplit('/').next().unwrap_or(&name);
            let size = spill.bytes;
            let mut src = BufReader::with_capacity(SNIFF_LEN, spill.reader()?);
            let listing = self
                .engine
                .list(handler, &mut src, size, name, self.depth + 1)?;
            if host.stopped() {
                host.unclaim(hash);
                return Ok(());
            }
            host.store(hash, listing)
        });
        if let Err(e) = outcome {
            self.broken = Some(e);
        }
    }
}

impl IndexCtx for Ctx<'_, '_> {
    fn emit_entry(&mut self, mut meta: EntryMeta) -> Result<EntryId> {
        if self.members.len() >= self.engine.limits.members {
            return self.stop("stopped: more members than one container may have");
        }
        // Checked now and then: a listing alone can be long, and reads nothing from disk.
        if self.members.len().is_multiple_of(1024) && self.engine.host.stopped() {
            return self.stop("cancelled");
        }
        let mut end = PATH_LIMIT.min(meta.path.len());
        while !meta.path.is_char_boundary(end) {
            end -= 1;
        }
        meta.path.truncate(end);
        self.members.push(Member {
            meta,
            crc32: None,
            content: None,
            detected_type: None,
            note: None,
        });
        Ok(EntryId(self.members.len() - 1))
    }

    fn wants_stream(&self, meta: &EntryMeta) -> bool {
        meta.kind == "file" && (meta.crc32.is_none() || self.engine.registry.may_open(&meta.path))
    }

    fn emit_child_stream(&mut self, entry: EntryId, stream: &mut dyn Read) -> Result<()> {
        let mut intake = Intake::new();
        let mut buf = vec![0u8; SNIFF_LEN];
        loop {
            let n = match hash::read_full(&mut *stream, &mut buf) {
                Ok(n) => n,
                Err(e) => return self.unread(entry, &e),
            };
            self.take_in(entry, &mut intake, &buf[..n])?;
            if n < buf.len() {
                break;
            }
        }
        self.all_in(entry, intake)
    }

    fn emit_child_written(
        &mut self,
        entry: EntryId,
        write: &mut dyn FnMut(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<()> {
        self.child_starts(entry);
        let mut sink = Sink {
            ctx: self,
            stop: None,
        };
        let written = write(&mut sink);
        match sink.stop.take() {
            Some(stop) => Err(stop),
            None => self.child_ends(written.err().as_ref()),
        }
    }

    fn child_starts(&mut self, entry: EntryId) {
        self.child = Some(Child {
            entry,
            intake: Intake::new(),
            buf: Vec::with_capacity(SNIFF_LEN),
        });
    }

    fn child_bytes(&mut self, mut data: &[u8]) -> Result<()> {
        let mut child = self.child.take().context("no member was started")?;
        while !data.is_empty() {
            let (now, rest) = data.split_at(data.len().min(SNIFF_LEN - child.buf.len()));
            child.buf.extend_from_slice(now);
            data = rest;
            if child.buf.len() == SNIFF_LEN {
                self.take_in(child.entry, &mut child.intake, &child.buf)?;
                child.buf.clear();
            }
        }
        self.child = Some(child);
        Ok(())
    }

    fn child_ends(&mut self, failed: Option<&std::io::Error>) -> Result<()> {
        let mut child = self.child.take().context("no member was started")?;
        if let Some(e) = failed {
            return self.unread(child.entry, e);
        }
        self.take_in(child.entry, &mut child.intake, &child.buf)?;
        self.all_in(child.entry, child.intake)
    }

    fn cancelled(&self) -> bool {
        self.engine.host.stopped()
    }

    fn scratch_copy(&mut self, src: &mut dyn ReadSeek, name: &str) -> Result<ScratchFile> {
        self.engine.host.scratch_copy(src, name)
    }

    fn skipped(&mut self, bytes: u64) -> Result<()> {
        self.spend(bytes)
    }

    fn emit_look(&mut self, look: Look) {
        self.look = Some(look);
    }

    fn note_entry(&mut self, entry: EntryId, note: &str) {
        let slot = &mut self.members[entry.0].note;
        match slot {
            Some(old) if old.matches("; ").count() + 1 < NOTES_KEPT => {
                old.push_str("; ");
                old.push_str(note);
            }
            Some(_) => {}
            None => *slot = Some(note.to_string()),
        }
    }

    fn emit_note(&mut self, note: &str) {
        if self.notes.len() < NOTES_KEPT {
            self.notes.push(note.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forward_source_goes_back_only_over_its_head() {
        let data: Vec<u8> = (0..SNIFF_LEN * 2).map(|i| (i % 251) as u8).collect();
        let mut src = Forward::new(&data[..]).unwrap();
        let mut some = [0; 100];
        src.read_exact(&mut some).unwrap();
        src.rewind().unwrap();
        assert_eq!(src.stream_position().unwrap(), 0);
        assert!(src.seek(SeekFrom::End(0)).is_err());
        assert!(src.seek(SeekFrom::Start(SNIFF_LEN as u64 + 1)).is_err());
        let mut all = Vec::new();
        src.read_to_end(&mut all).unwrap();
        assert!(all == data);
        assert_eq!(src.stream_position().unwrap(), data.len() as u64);
        assert!(src.rewind().is_err(), "the bytes after the head are gone");
    }
}
