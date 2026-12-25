//! Who opens the archives of a scan: hands each file to a confined helper
//! (`helper.rs`), falls back to the outside programs the user named, and keeps
//! the listings in the database.
//!
//! A file that still has to be hashed is read once where its handler allows it: the
//! read that hashes it also feeds the helper, through a pipe. Handlers that jump
//! around in a file (`Handler::streams` is false) get it in a second step.
//!
//! Without a [`Launch`] the handlers run right here, which only tests do.

use std::collections::HashSet;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::contents::{
    join_notes, Engine, Found, Hash, Host, Input, Listing, Spool, SCAN_SPENT, TOO_LARGE,
};
use crate::handler::{ReadSeek, Registry, Reserved, ScratchFile};
use crate::hash::{self, HashResult, SNIFF_LEN};
use crate::helper::{Helper, Helpers};
use crate::platform::{self, FileMeta};
use crate::rules::Limits;
use crate::scan::{hash_file, ScanMonitor};

/// The `handler_id` of content every handler declined.
const NOBODY: &str = "none";

/// One file to open, already hashed.
pub(crate) struct Candidate {
    pub path: PathBuf,
    pub slashed: String,
    pub name: String,
    pub meta: FileMeta,
    pub hash: Hash,
}

/// What opening one file came to.
pub(crate) enum Opened {
    /// Listed already, for this or another copy.
    Known,
    /// No handler claims it.
    Unclaimed,
    Listed {
        members: u64,
        complete: bool,
    },
    /// A song or document, which has no members.
    Looked,
    /// The file itself could not be read.
    Unreadable(String),
    /// There is no helper to read it in; `Helpers::trouble` says why.
    NoHelper,
    Cancelled,
}

/// Opens the containers of one folder. Shared by the scan's threads.
pub(crate) struct Opener<'a> {
    pub registry: &'a Registry,
    pub limits: Limits,
    /// Where archives inside archives are copied to; `None` leaves them closed.
    pub scratch: Option<&'a Path>,
    pub monitor: &'a dyn ScanMonitor,
    pub scan: i64,
    /// Bytes decompressed by the whole scan so far.
    pub expanded: &'a AtomicU64,
    /// Scratch bytes in use now.
    pub scratch_used: Arc<AtomicU64>,
    pub conn: Mutex<&'a mut Connection>,
    /// Content some thread is opening or has opened in this batch.
    pub claimed: Mutex<HashSet<Hash>>,
    /// The confined processes that do the reading; `None` reads right here.
    pub helpers: Option<&'a Helpers>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Registry {
    /// Whether a listing that handler made in that version need not be made again.
    pub(crate) fn still_good(&self, id: &str, version: u32) -> bool {
        if id == NOBODY {
            return version == self.signature();
        }
        // A handler this build does not have keeps its listing.
        let now = self.version_of(id);
        now.is_none_or(|now| now == version)
    }
}

impl Opener<'_> {
    /// Open one file unless its content is listed already.
    pub fn open(&self, c: &Candidate) -> Result<Opened> {
        if self.monitor.cancelled() {
            return Ok(Opened::Cancelled);
        }
        if !self.claim(&c.hash)? {
            return Ok(Opened::Known);
        }
        let opened = self.open_claimed(c)?;
        if matches!(
            opened,
            Opened::Unreadable(_) | Opened::Cancelled | Opened::NoHelper
        ) {
            // Another copy of the same content may still be readable.
            self.unclaim(&c.hash);
        }
        Ok(opened)
    }

    fn open_claimed(&self, c: &Candidate) -> Result<Opened> {
        let mut file = match platform::open_read(&c.path) {
            Ok(file) => file,
            Err(e) => return Ok(Opened::Unreadable(e.to_string())),
        };
        let input = |file| Input {
            file,
            size: c.meta.size,
            name: &c.name,
            stream: false,
        };
        let found = match self.helpers {
            None => self.look_here(self.registry, input(file))?,
            Some(helpers) => {
                let theirs = match file.try_clone() {
                    Ok(theirs) => theirs,
                    Err(e) => return Ok(Opened::Unreadable(e.to_string())),
                };
                let Some(helper) = helpers.take() else {
                    return Ok(Opened::NoHelper);
                };
                let found = helpers.open(helper, self, input(theirs))?;
                let outside = self.registry.outside();
                if matches!(found, Found::Nothing) && !outside.is_empty() {
                    file.rewind()?;
                    self.look_here(&outside, input(file))?
                } else {
                    found
                }
            }
        };
        let (listing, claimed) = match found {
            Found::Stopped => return Ok(Opened::Cancelled),
            Found::Unreadable(why) => return Ok(Opened::Unreadable(why)),
            Found::Listing(listing) => (listing, true),
            Found::Nothing => {
                let nothing = Listing {
                    handler_id: NOBODY.into(),
                    version: self.registry.signature(),
                    members: Vec::new(),
                    expanded: 0,
                    complete: true,
                    notes: Vec::new(),
                    look: None,
                };
                (nothing, false)
            }
        };
        // The hash was made in an earlier read: the file must still be the one that was hashed.
        let same = platform::stat(&c.path)
            .is_ok_and(|m| m.size == c.meta.size && m.mtime_ns == c.meta.mtime_ns);
        if !same {
            return Ok(Opened::Unreadable(
                "file changed while it was being opened".into(),
            ));
        }
        self.save(&c.hash, &listing)?;
        Ok(if claimed {
            self.outcome(&listing)
        } else {
            Opened::Unclaimed
        })
    }

    fn outcome(&self, listing: &Listing) -> Opened {
        if !self.registry.holds_files(&listing.handler_id) {
            return Opened::Looked;
        }
        Opened::Listed {
            members: listing.members.len() as u64,
            complete: listing.complete,
        }
    }

    /// Look into a file inside this process.
    fn look_here(&self, registry: &Registry, input: Input<'_>) -> Result<Found> {
        let engine = Engine {
            registry,
            limits: self.limits,
            host: &InProcess { opener: self },
        };
        engine.open(input, &|_| {})
    }

    /// Hash a file, and list what is inside from the same read if its handler only reads forward.
    /// Without a listing here, for whatever reason, [`Opener::open`] still does it.
    ///
    /// The hash is always made on this side: a fooled helper must not be able to pass one file
    /// off as another.
    pub fn hash_and_open(
        &self,
        path: &Path,
        name: &str,
        meta: &FileMeta,
        seen: &Mutex<HashSet<(u64, u32)>>,
    ) -> Result<(Result<HashResult, String>, Option<Opened>)> {
        let (hashed, found) = std::thread::scope(|threads| {
            let mut started = false;
            let mut feed = None;
            let mut listing = None;
            let hashed = hash_file(path, meta, self.monitor, &mut |block| {
                if !started {
                    started = true;
                    let head = &block[..block.len().min(SNIFF_LEN)];
                    let handler = self.registry.claim(head, name);
                    let streams = handler.is_some_and(|h| h.streams() && !h.runs_outside());
                    // Most likely a copy of one that is listed or being listed: hash it first.
                    let new = || lock(seen).insert((meta.size, crc32fast::hash(block)));
                    if streams && new() {
                        // Taken here and not on the new thread: see `Helpers::take`.
                        let helper = self.helpers.map(Helpers::take);
                        // `None` inside means there is no helper; never read it here instead.
                        let ready = !matches!(helper, Some(None));
                        if let (true, Ok((theirs, ours))) = (ready, platform::confine::pipe()) {
                            feed = Some(ours);
                            let input = Input {
                                file: theirs,
                                size: meta.size,
                                name,
                                stream: true,
                            };
                            let helper = helper.flatten();
                            listing = Some(threads.spawn(|| self.look_into(helper, input)));
                        }
                    }
                }
                if let Some(to) = &mut feed {
                    // Refused once the handler has seen enough, or is gone.
                    if to.write_all(block).is_err() {
                        feed = None;
                    }
                }
            });
            // The end of the file, for whoever still reads.
            drop(feed);
            (hashed, listing.and_then(|l| l.join().ok()))
        });
        let found = found.transpose()?;
        let (Ok(h), Some(Found::Listing(listing))) = (&hashed, found) else {
            return Ok((hashed, None));
        };
        if !self.claim(&h.sha256)? {
            return Ok((hashed, Some(Opened::Known)));
        }
        self.save(&h.sha256, &listing)?;
        Ok((hashed, Some(self.outcome(&listing))))
    }

    fn look_into(&self, helper: Option<Helper>, input: Input<'_>) -> Result<Found> {
        match (self.helpers, helper) {
            (Some(helpers), Some(helper)) => helpers.open(helper, self, input),
            (None, _) => self.look_here(self.registry, input),
            // Never unconfined because a helper is missing.
            (Some(_), None) => Ok(Found::Nothing),
        }
    }

    pub fn unclaim(&self, hash: &Hash) {
        lock(&self.claimed).remove(hash);
    }

    pub fn reserve(&self, bytes: u64) -> bool {
        self.scratch_used.fetch_add(bytes, Ordering::Relaxed) + bytes <= self.limits.scratch_bytes
    }

    pub fn release(&self, bytes: u64) {
        self.scratch_used.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Whether this content still has to be opened, and by this caller.
    pub fn claim(&self, hash: &Hash) -> Result<bool> {
        Ok(lock(&self.claimed).insert(*hash) && !self.is_listed(hash)?)
    }

    /// Whether what is stored for this content is still good.
    pub fn is_listed(&self, hash: &[u8]) -> Result<bool> {
        let stored: Option<(String, u32, Option<String>, i64)> = lock(&self.conn)
            .query_row(
                "SELECT handler_id, handler_version, note, indexed_scan FROM containers
                 WHERE content_hash = ?1",
                params![hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        // Cut short because an earlier scan had opened enough: this one may have room for it.
        let cut_short =
            |note: &Option<String>| note.as_ref().is_some_and(|n| n.contains(SCAN_SPENT));
        if let Some((_, _, note, scan)) = &stored {
            if *scan != self.scan && cut_short(note) {
                return Ok(false);
            }
        }
        Ok(match stored.map(|(id, version, _, _)| (id, version)) {
            None => false,
            Some((id, version)) => self.registry.still_good(&id, version),
        })
    }

    /// Store a listing, replacing one an older version of the handler made of the same bytes.
    pub fn save(&self, hash: &Hash, l: &Listing) -> Result<()> {
        let mut conn = lock(&self.conn);
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM members WHERE container_hash = ?1",
            params![hash],
        )?;
        crate::store::save_look(&tx, hash, l.look.as_ref())?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO members (container_hash, path, kind, size, mtime_ns, crc32,
                     content_hash, detected_type, note, created_ns, local_time)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for m in &l.members {
                insert.execute(params![
                    hash,
                    m.meta.path,
                    m.meta.kind,
                    m.meta.size.unwrap_or(0) as i64,
                    m.meta.mtime_ns,
                    m.meta.crc32.or(m.crc32),
                    m.content.as_ref().map(|h| &h[..]),
                    m.detected_type,
                    m.note,
                    m.meta.created_ns,
                    m.meta.local_time,
                ])?;
            }
        }
        tx.execute(
            "INSERT INTO containers (content_hash, handler_id, handler_version, members,
                 expanded_bytes, complete, note, indexed_scan)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (content_hash) DO UPDATE SET
                 handler_id = excluded.handler_id, handler_version = excluded.handler_version,
                 members = excluded.members, expanded_bytes = excluded.expanded_bytes,
                 complete = excluded.complete, note = excluded.note,
                 indexed_scan = excluded.indexed_scan",
            params![
                hash,
                l.handler_id,
                l.version,
                l.members.len() as i64,
                l.expanded as i64,
                l.complete,
                join_notes(&l.notes),
                self.scan,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

/// The host of an engine that runs in the scanner itself.
struct InProcess<'o, 'a> {
    opener: &'o Opener<'a>,
}

impl Host for InProcess<'_, '_> {
    fn claim(&self, hash: &Hash) -> Result<bool> {
        self.opener.claim(hash)
    }

    fn unclaim(&self, hash: &Hash) {
        self.opener.unclaim(hash);
    }

    fn store(&self, hash: &Hash, listing: Listing) -> Result<()> {
        self.opener.save(hash, &listing)
    }

    fn stopped(&self) -> bool {
        self.opener.monitor.cancelled()
    }

    fn spend(&self, bytes: u64) -> u64 {
        self.opener.expanded.fetch_add(bytes, Ordering::Relaxed) + bytes
    }

    fn reserve(&self, bytes: u64) -> bool {
        let fits = self.opener.reserve(bytes);
        if !fits {
            self.opener.release(bytes);
        }
        fits
    }

    fn release(&self, bytes: u64) {
        self.opener.release(bytes);
    }

    fn has_scratch(&self) -> bool {
        self.opener.scratch.is_some()
    }

    fn spool(&self, _depth: u32) -> std::io::Result<Box<dyn Spool + '_>> {
        let dir = self.opener.scratch.ok_or(std::io::ErrorKind::NotFound)?;
        Ok(Box::new(tempfile::tempfile_in(dir)?))
    }

    fn scratch_copy(&self, src: &mut dyn ReadSeek, name: &str) -> Result<ScratchFile> {
        let dir = self.opener.scratch.context("there is no scratch folder")?;
        // Some programs go by the extension, so the copy keeps it. The name itself is ours.
        let ending = name.rsplit_once('.').map_or("", |(_, e)| e);
        let plain = ending.len() <= 12 && ending.bytes().all(|b| b.is_ascii_alphanumeric());
        let suffix = if plain && !ending.is_empty() {
            format!(".{ending}")
        } else {
            String::new()
        };
        let mut file = tempfile::Builder::new()
            .prefix("nasdedup-")
            .suffix(&suffix)
            .tempfile_in(dir)?;
        let mut space = Reserved {
            bytes: 0,
            used: Arc::clone(&self.opener.scratch_used),
        };
        let mut buf = vec![0u8; SNIFF_LEN];
        src.rewind()?;
        loop {
            let n = hash::read_full(&mut *src, &mut buf)?;
            if self.opener.monitor.cancelled() {
                bail!("cancelled");
            }
            if !self.reserve(n as u64) {
                bail!("{TOO_LARGE}");
            }
            space.bytes += n as u64;
            file.write_all(&buf[..n])?;
            if n < buf.len() {
                break;
            }
        }
        // Closed, so that another program may open it whatever it asks for.
        Ok(ScratchFile {
            path: file.into_temp_path(),
            _space: space,
        })
    }
}
