//! The confined helper: a second process of the same program that reads
//! archives, so that a parser fooled by a hostile file can do nothing
//! (docs/security.md, "Read-only by construction", layer 3).
//!
//! The scanner opens each file, read-only, and passes the **open handle**. The
//! helper needs no path and can open none: once it has said it is ready it can
//! read the files it is handed, use the temporary files it was given at the
//! start, and talk to the scanner, and nothing else. What that rests on differs
//! by system; see `platform::confine`.
//!
//! The scanner believes nothing it is told beyond what the archive itself could
//! claim: names of handlers and kinds must be known ones, listings are stored
//! only for content the helper asked about first, and all sizes are bounded. A
//! helper that breaks the rules, dies, or is silent for [`Launch::patience`] is
//! ended, and the file it had is noted and not tried again until its handler
//! changes. When no helper can be started, archives stay closed: they are never
//! read unconfined instead.
//!
//! Messages are JSON in the frames of `platform::confine`. The scanner asks
//! [`Ask`]; the helper answers with any number of [`Say`], of which
//! `Claim` and `Reserve` wait for an [`Ask::Answer`].

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::contents::{Engine, Found, Hash, Host, Input, Listing, Member, Spool};
use crate::handler::{EntryMeta, Look, ReadSeek, Registry, ScratchFile};
use crate::opener::Opener;
use crate::platform::{self, confine};
use crate::rules::Limits;

/// The argument that turns the program into a helper.
pub const HELPER_ARG: &str = "--nasdedup-helper";

/// Scratch is taken from the scanner's budget in steps of this size.
const RESERVE_STEP: u64 = 16 << 20;

/// Members sent in one message.
const BATCH: usize = 256;

/// A helper that is working says so at least this often.
const TICK: Duration = Duration::from_millis(500);

/// How often the scanner looks whether a helper holds too much memory, where it has to.
const LOOK: Duration = Duration::from_millis(50);

/// How long a helper may take to start.
const START_LIMIT: Duration = Duration::from_secs(30);

/// How to start a helper.
#[derive(Debug, Clone)]
pub struct Launch {
    /// A program that calls [`helper_main`] when its first argument is [`HELPER_ARG`].
    pub program: PathBuf,
    /// How long a helper may be silent before it counts as hung.
    pub patience: Duration,
}

impl Launch {
    pub fn new(program: PathBuf) -> Self {
        Launch {
            program,
            patience: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Ask {
    /// Followed by that many frames, each with a temporary file.
    Setup {
        scratch: u32,
        memory: u64,
    },
    /// Comes with the file.
    Open {
        size: u64,
        name: String,
        /// The file is a pipe.
        stream: bool,
        limits: Limits,
        /// What the whole scan may still decompress.
        left: u64,
    },
    Answer(bool),
    /// Try to break out, for the tests.
    Probe(Probe),
    /// Take and use this much memory and keep it, for the tests.
    Grab(u64),
}

#[derive(Debug, Serialize, Deserialize)]
enum Say {
    /// The layers of confinement this system would not give.
    Ready {
        missing: Vec<String>,
    },
    /// It could not be confined, so it reads nothing, and why.
    Refused(String),
    /// Bytes decompressed for this file so far.
    Tick(u64),
    Started(String),
    Claim(Hash),
    Unclaim(Hash),
    Reserve(u64),
    Members(Vec<WireMember>),
    /// Ends a listing whose members came before. Without a hash it is the file's own, and the
    /// last word on it.
    Listing {
        of: Option<Hash>,
        handler: String,
        expanded: u64,
        complete: bool,
        notes: Vec<String>,
        look: Option<Look>,
    },
    Nothing,
    Unreadable(String),
    Probed(Escapes),
    Grabbed(bool),
}

/// Things a confined process must not manage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    /// Files the user can read.
    pub read: Vec<String>,
    /// A path the user can create.
    pub write: String,
    /// A program the user can run.
    pub run: String,
    /// An address on this machine that accepts connections.
    pub connect: String,
}

/// What it managed all the same.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escapes {
    pub read: bool,
    pub write: bool,
    pub run: bool,
    pub connect: bool,
    /// Taking more memory than it was allowed.
    pub memory: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireMember {
    path: String,
    kind: String,
    size: Option<u64>,
    mtime_ns: Option<i64>,
    created_ns: Option<i64>,
    local_time: bool,
    stored_crc: Option<u32>,
    crc: Option<u32>,
    content: Option<Hash>,
    detected_type: Option<String>,
    note: Option<String>,
}

impl WireMember {
    fn new(m: Member) -> Self {
        WireMember {
            path: m.meta.path,
            kind: m.meta.kind.to_string(),
            size: m.meta.size,
            mtime_ns: m.meta.mtime_ns,
            created_ns: m.meta.created_ns,
            local_time: m.meta.local_time,
            stored_crc: m.meta.crc32,
            crc: m.crc32,
            content: m.content,
            detected_type: m.detected_type,
            note: m.note,
        }
    }

    fn check(self) -> Result<Member> {
        let kinds = ["file", "dir", "symlink", "hardlink", "fork", "partition"];
        let kind = kinds.into_iter().find(|k| *k == self.kind);
        Ok(Member {
            meta: EntryMeta {
                path: self.path,
                kind: kind.context("an unknown kind of member")?,
                size: self.size,
                mtime_ns: self.mtime_ns,
                created_ns: self.created_ns,
                local_time: self.local_time,
                crc32: self.stored_crc,
            },
            crc32: self.crc,
            content: self.content,
            detected_type: self.detected_type,
            note: self.note,
        })
    }
}

// --- the scanner's side -----------------------------------------------------

/// One running helper.
pub(crate) struct Helper {
    link: confine::Link,
    /// What it says, read on a thread of its own so that waiting can be cut short.
    heard: Receiver<std::io::Result<Say>>,
}

/// The helpers of one scan. Each serves one thread at a time; idle ones are kept.
pub(crate) struct Helpers {
    launch: Launch,
    limits: Limits,
    scratch: Option<PathBuf>,
    idle: Mutex<Vec<Helper>>,
    /// Why none can be started, once that is known.
    trouble: Mutex<Option<String>>,
    /// Confinement this system does not give, as the first helper reported it.
    missing: Mutex<Vec<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Helper {
    fn start(
        launch: &Launch,
        limits: &Limits,
        scratch: Option<&Path>,
    ) -> Result<(Self, Vec<String>)> {
        let mut link = confine::Link::start(&launch.program, HELPER_ARG, limits.memory_bytes)
            .with_context(|| format!("starting {}", launch.program.display()))?;
        let mut from = link.reader();
        let (send, heard) = sync_channel(64);
        std::thread::spawn(move || loop {
            let said = confine::read_frame(&mut from)
                .and_then(|frame| Ok(serde_json::from_slice(&frame)?));
            let last = said.is_err();
            if send.send(said).is_err() || last {
                return;
            }
        });
        let mut helper = Helper { link, heard };
        let files: Vec<File> = match scratch {
            // One for each depth that can hold an archive inside another.
            Some(dir) => (1..limits.depth.min(16))
                .map(|_| tempfile::tempfile_in(dir))
                .collect::<std::io::Result<_>>()
                .context("making temporary files")?,
            None => Vec::new(),
        };
        helper.ask(&Ask::Setup {
            scratch: files.len() as u32,
            memory: limits.memory_bytes,
        })?;
        for file in &files {
            helper.link.send(b"", Some((file, true)))?;
        }
        match helper.heard.recv_timeout(START_LIMIT) {
            Ok(Ok(Say::Ready { missing })) => {
                // Else one that hangs would hold up the scan for good.
                if !helper.link.can_end() {
                    bail!("the helper has an account of its own and could not be ended (CAP_KILL)");
                }
                Ok((helper, missing))
            }
            Ok(Ok(Say::Refused(why))) => bail!("the helper cannot be confined: {why}"),
            Ok(Ok(_)) => bail!("the helper did not follow the protocol"),
            Ok(Err(e)) => Err(e).context("the helper ended at once"),
            Err(_) => bail!("the helper did not get ready"),
        }
    }

    fn ask(&mut self, ask: &Ask) -> Result<()> {
        Ok(self.link.send(&serde_json::to_vec(ask)?, None)?)
    }
}

/// How a conversation ended.
enum End {
    Found(Found),
    /// The helper is of no more use; the file gets this note.
    Lost(String),
}

impl Helpers {
    pub fn new(launch: Launch, limits: Limits, scratch: Option<PathBuf>) -> Self {
        Helpers {
            launch,
            limits,
            scratch,
            idle: Mutex::new(Vec::new()),
            trouble: Mutex::new(None),
            missing: Mutex::new(Vec::new()),
        }
    }

    /// Why archives could not be read, if no helper could be started.
    pub fn trouble(&self) -> Option<String> {
        lock(&self.trouble).clone()
    }

    pub fn missing(&self) -> Vec<String> {
        lock(&self.missing).clone()
    }

    /// What the user should know: why archives stayed closed, or what was read without.
    pub fn notes(&self) -> Vec<String> {
        let shut = self.trouble();
        let shut = shut.map(|why| format!("archives were not opened: {why}"));
        let without = |layer| format!("archives were read without {layer}");
        shut.into_iter()
            .chain(self.missing().into_iter().map(without))
            .collect()
    }

    /// An idle helper or a new one; `None` when there can be none. Only the scan's own threads may
    /// call this: on Linux a helper ends with the thread that started it.
    pub fn take(&self) -> Option<Helper> {
        if let Some(helper) = lock(&self.idle).pop() {
            return Some(helper);
        }
        if lock(&self.trouble).is_some() {
            return None;
        }
        match Helper::start(&self.launch, &self.limits, self.scratch.as_deref()) {
            Ok((helper, missing)) => {
                *lock(&self.missing) = missing;
                Some(helper)
            }
            Err(e) => {
                log::warn!("no helper to read archives in: {e:#}");
                *lock(&self.trouble) = Some(format!("{e:#}"));
                None
            }
        }
    }

    /// Have a helper look into one file. `Err` only when the database fails.
    pub fn open(&self, mut helper: Helper, opener: &Opener<'_>, input: Input<'_>) -> Result<Found> {
        let mut talk = Conversation {
            opener,
            claims: HashSet::new(),
            members: Vec::new(),
            text: 0,
            reserved: 0,
            spent: 0,
            handler: None,
        };
        let name = input.name;
        let end = talk.run(&mut helper, input, self.launch.patience);
        // Whatever was promised to it and not used is free again.
        opener.release(talk.reserved);
        for hash in &talk.claims {
            opener.unclaim(hash);
        }
        match end? {
            End::Found(found) => {
                if !matches!(found, Found::Stopped) {
                    lock(&self.idle).push(helper);
                }
                Ok(found)
            }
            // Ended along with us, not by the file.
            End::Lost(_) if opener.monitor.cancelled() => Ok(Found::Stopped),
            End::Lost(why) => {
                // Dropping the helper ends it.
                log::warn!("{name}: {why}");
                let Some((handler_id, version)) = talk.handler else {
                    // Lost before any handler had it: nothing to hold the note against.
                    return Ok(Found::Unreadable(why));
                };
                Ok(Found::Listing(Listing {
                    handler_id,
                    version,
                    members: Vec::new(),
                    expanded: talk.spent,
                    complete: false,
                    notes: vec![why],
                    look: None,
                }))
            }
        }
    }
}

/// What the scanner keeps track of while a helper works on one file.
struct Conversation<'o, 'a> {
    opener: &'o Opener<'a>,
    /// Content the helper asked about and was told to list.
    claims: HashSet<Hash>,
    /// Members of the listing that is coming in.
    members: Vec<Member>,
    /// Bytes of names and notes in all listings of this file.
    text: u64,
    reserved: u64,
    spent: u64,
    handler: Option<(String, u32)>,
}

impl Conversation<'_, '_> {
    fn run(&mut self, helper: &mut Helper, input: Input<'_>, patience: Duration) -> Result<End> {
        let lost = |why: &str| Ok(End::Lost(why.to_string()));
        let limits = self.opener.limits;
        let done = self.opener.expanded.load(Ordering::Relaxed);
        let ask = Ask::Open {
            size: input.size,
            name: input.name.to_string(),
            stream: input.stream,
            limits,
            left: limits.scan_bytes.saturating_sub(done),
        };
        let sent = helper
            .link
            .send(&serde_json::to_vec(&ask)?, Some((&input.file, false)));
        // The helper has its own now. While we held on to a pipe, its writer could not notice
        // that the helper is gone.
        drop(input);
        if sent.is_err() {
            return lost("the helper was gone");
        }
        let mut heard_at = Instant::now();
        let mut looked_at = Instant::now();
        loop {
            if self.opener.monitor.cancelled() {
                return Ok(End::Found(Found::Stopped));
            }
            if looked_at.elapsed() >= LOOK {
                looked_at = Instant::now();
                if helper.link.over_memory() {
                    return lost("the handler took more memory than it may on this file");
                }
            }
            let said = match helper.heard.recv_timeout(LOOK) {
                Ok(Ok(said)) => said,
                Err(RecvTimeoutError::Timeout) if heard_at.elapsed() < patience => continue,
                Err(RecvTimeoutError::Timeout) => return lost("the handler hung on this file"),
                // Its end of the pipe closed, or what came was not a message.
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                    return lost("the handler crashed on this file, or ran out of memory");
                }
            };
            heard_at = Instant::now();
            match self.hear(said)? {
                Ok(Next::Listen) => {}
                Ok(Next::Answer(yes)) => {
                    if helper.ask(&Ask::Answer(yes)).is_err() {
                        return lost("the helper was gone");
                    }
                }
                Ok(Next::End(found)) => return Ok(End::Found(found)),
                Err(e) => return lost(&format!("the helper broke its protocol: {e:#}")),
            }
        }
    }

    /// Outer error: the database failed. Inner: the helper said something it may not.
    fn hear(&mut self, said: Say) -> Result<Result<Next>> {
        let known = |id: &str| {
            let version = self.opener.registry.version_of(id);
            version.context("an unknown handler")
        };
        Ok(Ok(match said {
            Say::Tick(spent) => {
                self.spend(spent);
                Next::Listen
            }
            Say::Started(id) => match known(&id) {
                Ok(version) => {
                    self.handler = Some((id, version));
                    Next::Listen
                }
                Err(e) => return Ok(Err(e)),
            },
            Say::Claim(hash) => {
                let mine = self.opener.claim(&hash)?;
                if mine {
                    self.claims.insert(hash);
                }
                Next::Answer(mine)
            }
            Say::Unclaim(hash) => {
                if self.claims.remove(&hash) {
                    self.opener.unclaim(&hash);
                }
                Next::Listen
            }
            Say::Reserve(bytes) => {
                let bytes = bytes.min(RESERVE_STEP);
                let fits = self.opener.reserve(bytes);
                if fits {
                    self.reserved += bytes;
                } else {
                    self.opener.release(bytes);
                }
                Next::Answer(fits)
            }
            Say::Members(batch) => {
                let text = |m: &WireMember| m.path.len() + m.note.as_ref().map_or(0, String::len);
                self.text += batch.iter().map(text).sum::<usize>() as u64;
                let limits = &self.opener.limits;
                let many = self.members.len() + batch.len() > limits.members;
                if many || self.text > limits.memory_bytes {
                    return Ok(Err(anyhow::anyhow!("more members than allowed")));
                }
                for m in batch {
                    match m.check() {
                        Ok(m) => self.members.push(m),
                        Err(e) => return Ok(Err(e)),
                    }
                }
                Next::Listen
            }
            Say::Listing {
                of,
                handler,
                expanded,
                complete,
                notes,
                look,
            } => {
                if look.as_ref().is_some_and(|l| !l.is_sound()) {
                    return Ok(Err(anyhow::anyhow!("a look that cannot be")));
                }
                let version = match known(&handler) {
                    Ok(version) => version,
                    Err(e) => return Ok(Err(e)),
                };
                let listing = Listing {
                    handler_id: handler,
                    version,
                    members: std::mem::take(&mut self.members),
                    expanded,
                    complete,
                    notes,
                    look,
                };
                match of {
                    None => Next::End(Found::Listing(listing)),
                    Some(hash) if self.claims.remove(&hash) => {
                        self.opener.save(&hash, &listing)?;
                        Next::Listen
                    }
                    Some(_) => return Ok(Err(anyhow::anyhow!("a listing nobody asked for"))),
                }
            }
            Say::Nothing => Next::End(Found::Nothing),
            Say::Unreadable(why) => Next::End(Found::Unreadable(why)),
            Say::Ready { .. } | Say::Refused(_) | Say::Probed(_) | Say::Grabbed(_) => {
                return Ok(Err(anyhow::anyhow!("an answer to no question")))
            }
        }))
    }

    fn spend(&mut self, spent: u64) {
        let more = spent.saturating_sub(self.spent);
        self.spent += more;
        self.opener.expanded.fetch_add(more, Ordering::Relaxed);
    }
}

enum Next {
    Listen,
    Answer(bool),
    End(Found),
}

/// Start a helper, have it try to break out, and say what it managed and which layers of
/// confinement it reported missing.
#[doc(hidden)]
pub fn probe(launch: &Launch, limits: &Limits, probe: Probe) -> Result<(Escapes, Vec<String>)> {
    let (mut helper, missing) = Helper::start(launch, limits, None)?;
    helper.ask(&Ask::Probe(probe))?;
    let mut escapes = match helper.heard.recv_timeout(START_LIMIT) {
        Ok(Ok(Say::Probed(escapes))) => escapes,
        other => bail!("the helper did not answer: {other:?}"),
    };
    // Last, since it may cost the helper its life. It still holds what it got when it answers.
    helper.ask(&Ask::Grab(limits.memory_bytes))?;
    escapes.memory = match helper.heard.recv_timeout(START_LIMIT) {
        Ok(Ok(Say::Grabbed(got))) => got && !helper.link.over_memory(),
        Ok(Err(_)) => false,
        other => bail!("the helper did not answer: {other:?}"),
    };
    Ok((escapes, missing))
}

// --- the helper's side ------------------------------------------------------

/// Serve a scanner until it closes the connection. The program must do nothing before this.
pub fn helper_main(registry: Registry) -> ! {
    // A panic is a note on the file; there is nobody to print it to.
    std::panic::set_hook(Box::new(|_| {}));
    let code = match serve(&registry) {
        Ok(()) => 0,
        Err(_) => 1,
    };
    std::process::exit(code)
}

fn serve(registry: &Registry) -> Result<()> {
    let mut link = confine::HelperLink::from_std()?;
    let hear = |link: &mut confine::HelperLink| -> Result<(Ask, Option<File>)> {
        let (frame, file) = link.recv()?;
        Ok((serde_json::from_slice(&frame)?, file))
    };
    let Ask::Setup { scratch, memory } = hear(&mut link)?.0 else {
        bail!("the first message sets up");
    };
    let mut files = Vec::new();
    for _ in 0..scratch {
        files.push(link.recv()?.1.context("a temporary file")?);
    }
    // Things that look at the system once, while they still can.
    let _ = platform::lower_thread_priority();
    let _ = std::collections::HashMap::<u8, u8>::new();
    let _ = crate::hash::hash_reader(&b"warm up"[..]);
    match confine::confine(memory) {
        Ok(missing) => say(&mut link, &Say::Ready { missing })?,
        Err(why) => return say(&mut link, &Say::Refused(why)),
    }

    let host = Remote {
        link: RefCell::new(link),
        files,
        spent: Cell::new(0),
        before: Cell::new(0),
        granted: Cell::new(0),
        used: Cell::new(0),
        ticked: Cell::new(Instant::now()),
    };
    loop {
        let heard = hear(&mut host.link.borrow_mut());
        // The scanner is done with us, or gone.
        let Ok((ask, file)) = heard else {
            return Ok(());
        };
        match ask {
            Ask::Open {
                size,
                name,
                stream,
                limits,
                left,
            } => {
                let file = file.context("a file to open")?;
                host.spent.set(0);
                host.granted.set(0);
                host.used.set(0);
                host.before.set(limits.scan_bytes.saturating_sub(left));
                let engine = Engine {
                    registry,
                    limits,
                    host: &host,
                };
                let started = |id: &str| host.say(Say::Started(id.to_string()));
                let found = engine.open(
                    Input {
                        file,
                        size,
                        name: &name,
                        stream,
                    },
                    &started,
                )?;
                host.say(Say::Tick(host.spent.get()));
                match found {
                    Found::Listing(listing) => host.send_listing(None, listing),
                    Found::Nothing => host.say(Say::Nothing),
                    Found::Unreadable(why) => host.say(Say::Unreadable(why)),
                    Found::Stopped => return Ok(()),
                }
            }
            Ask::Probe(p) => host.say(Say::Probed(try_to_escape(&p))),
            Ask::Grab(bytes) => {
                let mut taken = Vec::<u8>::new();
                let bytes = usize::try_from(bytes).unwrap_or(usize::MAX / 2);
                let got = taken.try_reserve_exact(bytes).is_ok();
                if got {
                    // Used, not only promised.
                    taken.resize(bytes, 1);
                }
                std::hint::black_box(&taken);
                host.say(Say::Grabbed(got));
                std::mem::forget(taken);
            }
            Ask::Setup { .. } | Ask::Answer(_) => bail!("an answer to no question"),
        }
    }
}

fn say(link: &mut confine::HelperLink, said: &Say) -> Result<()> {
    Ok(link.send(&serde_json::to_vec(said)?)?)
}

/// The engine's host inside a helper: the scanner, at the other end of the link.
struct Remote {
    link: RefCell<confine::HelperLink>,
    /// One temporary file per depth.
    files: Vec<File>,
    spent: Cell<u64>,
    /// What the scan had decompressed before this file.
    before: Cell<u64>,
    /// Scratch the scanner granted for this file, and how much of it is taken.
    granted: Cell<u64>,
    used: Cell<u64>,
    ticked: Cell<Instant>,
}

impl Remote {
    /// Without the scanner there is nothing left to do, so a broken link ends the process.
    fn say(&self, said: Say) {
        if say(&mut self.link.borrow_mut(), &said).is_err() {
            std::process::exit(1);
        }
    }

    fn answer_to(&self, said: Say) -> bool {
        self.say(said);
        let heard = self.link.borrow_mut().recv();
        let answer = heard.map(|(frame, _)| serde_json::from_slice(&frame));
        match answer {
            Ok(Ok(Ask::Answer(yes))) => yes,
            _ => std::process::exit(1),
        }
    }

    fn send_listing(&self, of: Option<Hash>, listing: Listing) {
        let mut members = listing.members.into_iter().map(WireMember::new).peekable();
        while members.peek().is_some() {
            self.say(Say::Members(members.by_ref().take(BATCH).collect()));
        }
        self.say(Say::Listing {
            of,
            handler: listing.handler_id,
            expanded: listing.expanded,
            complete: listing.complete,
            notes: listing.notes,
            look: listing.look,
        });
    }
}

impl Host for Remote {
    fn claim(&self, hash: &Hash) -> Result<bool> {
        Ok(self.answer_to(Say::Claim(*hash)))
    }

    fn unclaim(&self, hash: &Hash) {
        self.say(Say::Unclaim(*hash));
    }

    fn store(&self, hash: &Hash, listing: Listing) -> Result<()> {
        self.send_listing(Some(*hash), listing);
        Ok(())
    }

    // The scanner ends the process when it wants to stop. This only shows that we are alive.
    fn stopped(&self) -> bool {
        if self.ticked.get().elapsed() >= TICK {
            self.ticked.set(Instant::now());
            self.say(Say::Tick(self.spent.get()));
        }
        false
    }

    fn spend(&self, bytes: u64) -> u64 {
        self.spent.set(self.spent.get() + bytes);
        self.before.get() + self.spent.get()
    }

    fn reserve(&self, bytes: u64) -> bool {
        let used = self.used.get() + bytes;
        while used > self.granted.get() {
            if !self.answer_to(Say::Reserve(RESERVE_STEP)) {
                return false;
            }
            self.granted.set(self.granted.get() + RESERVE_STEP);
        }
        self.used.set(used);
        true
    }

    fn release(&self, bytes: u64) {
        self.used.set(self.used.get().saturating_sub(bytes));
    }

    fn has_scratch(&self) -> bool {
        !self.files.is_empty()
    }

    // Empties a temporary file the scanner made; a scanned file is never among them.
    #[allow(clippy::disallowed_methods)]
    fn spool(&self, depth: u32) -> std::io::Result<Box<dyn Spool + '_>> {
        let file = self.files.get(depth as usize);
        let mut file = Borrowed(file.ok_or(std::io::ErrorKind::NotFound)?);
        file.0.set_len(0)?;
        file.rewind()?;
        Ok(Box::new(file))
    }

    fn scratch_copy(&self, _: &mut dyn ReadSeek, _: &str) -> Result<ScratchFile> {
        bail!("a confined handler has no files of its own")
    }
}

/// A temporary file that stays the host's.
struct Borrowed<'a>(&'a File);

impl Read for Borrowed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Borrowed<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Seek for Borrowed<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

// Every way out a fooled parser would try. Run only on request, in a helper that is confined.
#[allow(clippy::disallowed_methods)]
fn try_to_escape(p: &Probe) -> Escapes {
    // On Windows the socket library cannot even start, which the standard library panics over.
    let works = |attempt: &dyn Fn() -> bool| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(attempt)).unwrap_or(false)
    };
    Escapes {
        read: works(&|| p.read.iter().any(|f| File::open(f).is_ok())),
        write: works(&|| File::create(&p.write).is_ok()),
        run: works(&|| std::process::Command::new(&p.run).spawn().is_ok()),
        connect: works(&|| std::net::TcpStream::connect(&p.connect).is_ok()),
        memory: false,
    }
}
