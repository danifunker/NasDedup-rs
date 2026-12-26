//! This computer and its hub: pairing with it, and sending it what changed.
//!
//! What is remembered of the hub, this computer's key among it, is in `hub.json` beside the
//! database, for this user only.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use nasdedup_core::compare::{compare, CompareOptions};
use nasdedup_core::sync::{self, Findings, Hello, Others, Reply, Say, Sent, Welcome};
use nasdedup_core::{db, platform, whereabouts, Db, ScanMonitor};
use nasdedup_link::{connect, pair, write_private, Channel, DeviceKey, Secret, PORT};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::job::{Job, JobCtx, Notify};
use crate::{lock, share, Controller, Failure, FailureKind};

/// How long the hub may take to answer: it may be storing a large batch, or be asleep.
const PATIENCE: Duration = Duration::from_secs(300);
/// Between two questions to a hub that is still bringing its indexes together, and for how long.
const AGAIN: u64 = 30;
const BUSY: Duration = Duration::from_secs(3 * 60 * 60);

/// In the database: the hub was too busy to say which files to sample for it.
const OWED: &str = "hub_owes_sizes";

const REACH: Duration = Duration::from_secs(20);

/// What the agent keeps about its hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hub {
    address: String,
    public: Secret,
    key: DeviceKey,
}

/// What an agent says of itself inside the pairing connection, and what it is given.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub machine_id: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PairAnswer {
    /// Somebody has to say yes on the hub's web pages: at this address, or else at this port of
    /// the computer the agent reached.
    Waiting {
        url: Option<String>,
        port: u16,
    },
    Paired {
        public: Secret,
        key: DeviceKey,
    },
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// Ask the hub at an address to be let in, and wait until somebody there decides.
    Pair {
        address: String,
    },
    /// Send what changed, and sample the files the hub asks about.
    Sync {
        compare: bool,
        /// Entries whose copies the hub is to read in full too.
        confirm: Vec<i64>,
        /// Ask a busy hub again until it has an answer, instead of saying [`SyncReport::busy`].
        wait: bool,
    },
    /// The same after so many seconds, since the hub has more to say then.
    SyncSoon(u64),
    /// Wait until the hub has another index than this computer's copy of it, and fetch it. After
    /// so many seconds.
    Watch(u64),
    /// Which hub this computer has.
    Status,
    /// Forget the hub. It keeps what it has until it is told to forget too.
    Leave,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkStatus {
    /// `None` when this computer has no hub.
    pub address: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub address: String,
    pub folders: u64,
    pub entries: u64,
    pub listings: u64,
    /// Volumes the hub has from another computer, and which.
    pub refused: Vec<(String, String)>,
    /// Everything was sent, since the hub has a new index.
    pub anew: bool,
    /// Files that were sampled or read since the hub has some of the same size.
    pub sampled: u64,
    /// The hub still compares files of its own: asked again soon, it may know more.
    pub more_soon: bool,
    /// It has everything, and is not done with it yet.
    pub busy: bool,
}

/// The hub waits for somebody to let this computer in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approval {
    /// The page where that is done.
    pub page: String,
    /// The same there and here, if nobody is in between.
    pub number: String,
}

#[derive(Debug)]
pub enum LinkEffect {
    /// Tell the user. The answer comes later.
    Approve(Approval),
    Paired(LinkStatus),
    Synced(SyncReport),
    Status(LinkStatus),
    Left(LinkStatus),
    /// Of [`LinkAction::Watch`]: the copy of the hub's index is a new one, or it could not be had.
    Watched(Watched),
    Failed(Failure),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Watched {
    News,
    /// The hub's user keeps the other computers' files to themselves.
    NotForYou,
    /// It is off, or was updated and this computer was not. No reason to alarm anybody.
    NotNow(String),
}

pub struct LinkController {
    notify: Arc<dyn Notify>,
    db: PathBuf,
    version: String,
    jobs: Vec<Job<Option<Approval>, LinkEffect>>,
    /// The approval the shell knows of.
    told: Option<Approval>,
}

impl LinkController {
    pub fn new(notify: Arc<dyn Notify>, db: PathBuf, version: &str) -> Self {
        LinkController {
            notify,
            db,
            version: version.to_string(),
            jobs: Vec::new(),
            told: None,
        }
    }

    /// Whether something runs.
    pub fn working(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// What somebody has to approve now.
    pub fn approval(&self) -> Option<&Approval> {
        self.told.as_ref()
    }
}

impl Controller for LinkController {
    type Action = LinkAction;
    type Effect = LinkEffect;

    fn apply(&mut self, action: LinkAction) -> Vec<LinkEffect> {
        if action == LinkAction::Cancel {
            self.jobs.iter().for_each(Job::cancel);
            return Vec::new();
        }
        let (db, version) = (self.db.clone(), self.version.clone());
        self.jobs
            .push(Job::start("link", Arc::clone(&self.notify), move |ctx| {
                act(&db, &version, action, ctx)
            }));
        Vec::new()
    }

    fn tick(&mut self) -> Vec<LinkEffect> {
        let mut effects = Vec::new();
        let asked = self.jobs.iter().find_map(Job::progress);
        if asked != self.told {
            effects.extend(asked.clone().map(LinkEffect::Approve));
            self.told = asked;
        }
        self.jobs.retain(|job| match job.take_outcome() {
            None => true,
            Some(outcome) => {
                effects.push(outcome.unwrap_or_else(LinkEffect::Failed));
                self.told = None;
                false
            }
        });
        effects
    }
}

fn act(
    db: &Path,
    version: &str,
    action: LinkAction,
    ctx: &JobCtx<Option<Approval>, LinkEffect>,
) -> Result<LinkEffect, Failure> {
    let status = |hub: Option<Hub>| LinkStatus {
        address: hub.map(|h| h.address),
    };
    Ok(match action {
        LinkAction::Pair { address } => {
            LinkEffect::Paired(status(Some(join(db, version, &address, ctx)?)))
        }
        LinkAction::Sync {
            compare,
            confirm,
            wait,
        } => {
            let _alone = lock(db)?;
            let stopped = || ctx.cancelled();
            LinkEffect::Synced(sync_now(db, version, compare, &confirm, wait, &stopped)?)
        }
        LinkAction::SyncSoon(seconds) => {
            if !pause(seconds, &|| ctx.cancelled()) {
                return Ok(LinkEffect::Status(status(hub_of(db)?)));
            }
            let _alone = lock(db)?;
            LinkEffect::Synced(sync_now(db, version, false, &[], false, &|| {
                ctx.cancelled()
            })?)
        }
        LinkAction::Watch(seconds) => {
            if !pause(seconds, &|| ctx.cancelled()) {
                return Ok(LinkEffect::Watched(Watched::NotNow("stopped".into())));
            }
            let watched = watch(db, version, &|| ctx.cancelled());
            LinkEffect::Watched(watched.unwrap_or_else(|e| Watched::NotNow(format!("{e:#}"))))
        }
        LinkAction::Status | LinkAction::Cancel => LinkEffect::Status(status(hub_of(db)?)),
        LinkAction::Leave => {
            // The agent's own file, not one of the user's.
            #[allow(clippy::disallowed_methods)]
            match std::fs::remove_file(file(db)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(Failure::from_io(&e, "forgetting the hub"))
                }
                _ => {}
            }
            if db.exists() {
                sync::reset(&Db::open(db)?)?;
            }
            // What the others have is not for a computer that left.
            if let Err(e) = share::forget(db) {
                log::warn!("the copy of the hub's index could not be deleted: {e:#}");
            }
            LinkEffect::Left(status(None))
        }
    })
}

/// False when it was stopped.
fn pause(seconds: u64, stopped: &dyn Fn() -> bool) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(seconds);
    while std::time::Instant::now() < until {
        if stopped() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Hold a line to the hub until its index is another than the copy here, then fetch what differs.
pub(crate) fn watch(
    path: &Path,
    version: &str,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<Watched> {
    let hub = hub_of(path).map_err(|f| anyhow::anyhow!(f.message))?;
    let hub = hub.context("this computer has no hub")?;
    let mut channel = connect(reach(&hub.address)?, &hub.public, &hub.key)?;
    channel.send(&hello(&Db::open(path)?, version, true)?)?;
    if let Welcome::Refused(why) = channel.receive()? {
        bail!("the hub refused: {why}");
    }
    let have = share::current(path);
    channel.send(&Say::Wait(
        have.as_ref()
            .map_or(String::new(), |(_, c)| c.stamp.clone()),
    ))?;
    loop {
        match channel.receive()? {
            Reply::Still if stopped() => bail!("stopped"),
            Reply::Still => {}
            Reply::News(_) => break,
            Reply::NotForYou => {
                share::forget(path)?;
                return Ok(Watched::NotForYou);
            }
            _ => bail!("the hub answered something else"),
        }
    }
    let mine = match &have {
        Some((file, _)) => share::sums(file)?,
        None => Vec::new(),
    };
    channel.send(&Say::Fetch)?;
    channel.send_bytes(&share::packed(&mine))?;
    let (stamp, size, total) = match channel.receive()? {
        Reply::Share { stamp, size, total } => (stamp, size, total),
        Reply::NotForYou => return Ok(Watched::NotForYou),
        _ => bail!("the hub answered something else"),
    };
    let mut new = share::Assembly::begin(path, &stamp, size)?;
    loop {
        let message = channel.receive_bytes()?;
        if message.is_empty() {
            break;
        }
        let mut rest = &message[..];
        while let Some((len, after)) = rest.split_first_chunk::<4>() {
            let len = u32::from_le_bytes(*len) as usize;
            let block = after.get(..len).context("a block was cut short")?;
            new.add(block)?;
            rest = &after[len..];
        }
        if stopped() {
            bail!("stopped");
        }
    }
    new.finish(&total, &Db::open(path)?.machine_id(version)?)?;
    Ok(Watched::News)
}

fn hello(db: &Db, version: &str, watch: bool) -> anyhow::Result<Hello> {
    Ok(Hello {
        protocol: sync::PROTOCOL,
        schema: db::SCHEMA_VERSION,
        machine_id: db.machine_id(version)?,
        hostname: platform::hostname(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        version: version.into(),
        watch,
    })
}

fn file(db: &Path) -> PathBuf {
    db.with_file_name("hub.json")
}

fn hub_of(db: &Path) -> Result<Option<Hub>, Failure> {
    let path = file(db);
    // The agent's own file, not one of the user's.
    #[allow(clippy::disallowed_methods)]
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Failure::from_io(&e, &path.display().to_string())),
    };
    let hub = serde_json::from_slice(&text);
    Ok(Some(hub.with_context(|| {
        format!("{} is damaged; pair again", path.display())
    })?))
}

/// Whether this computer has a hub to send its index to.
pub fn has_hub(db: &Path) -> bool {
    file(db).exists()
}

/// `nas.local` and `nas.local:8425` alike.
fn with_port(address: &str) -> String {
    let address = address.trim();
    let has_port = match address.rsplit_once(':') {
        // More than one colon is an IPv6 address, which has its port after a bracket.
        Some((host, port)) => {
            port.bytes().all(|b| b.is_ascii_digit())
                && !port.is_empty()
                && (!host.contains(':') || host.ends_with(']'))
        }
        None => false,
    };
    match has_port {
        true => address.to_string(),
        false if address.contains(':') && !address.starts_with('[') => {
            format!("[{address}]:{PORT}")
        }
        false => format!("{address}:{PORT}"),
    }
}

fn reach(address: &str) -> anyhow::Result<TcpStream> {
    let places = address.to_socket_addrs();
    let places = places.with_context(|| format!("there is no computer named {address}"))?;
    let mut last = None;
    for place in places {
        match TcpStream::connect_timeout(&place, REACH) {
            Ok(stream) => {
                stream.set_read_timeout(Some(PATIENCE))?;
                stream.set_write_timeout(Some(PATIENCE))?;
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) => Err(e).with_context(|| format!("the hub at {address} cannot be reached")),
        None => bail!("there is no computer named {address}"),
    }
}

/// The page where the hub's user lets computers in. What the hub says of it may only be a web
/// address: the user will be asked to open it.
fn page_of(address: &str, url: Option<String>, port: u16) -> String {
    let host = address.rsplit_once(':').map_or(address, |(host, _)| host);
    let web = |u: &String| u.starts_with("http://") || u.starts_with("https://");
    let top = url.filter(web).filter(|u| !u.contains(char::is_whitespace));
    let top = top.unwrap_or_else(|| format!("http://{host}:{port}"));
    format!("{}/computers", top.trim_end_matches('/'))
}

fn join(
    db: &Path,
    version: &str,
    address: &str,
    ctx: &JobCtx<Option<Approval>, LinkEffect>,
) -> Result<Hub, Failure> {
    let bad = |text: String| Failure::new(FailureKind::BadRequest, text);
    if address.trim().is_empty() {
        return Err(bad("name the hub, such as nas.local".into()));
    }
    let address = with_port(address);
    let index = Db::open(db)?;
    let request = PairRequest {
        machine_id: index.machine_id(version)?,
        hostname: platform::hostname(),
    };
    let (mut channel, number) = pair(reach(&address)?)?;
    channel.send(&request)?;
    let (public, key) = loop {
        match heard(&mut channel)? {
            PairAnswer::Waiting { url, port } => ctx.tell(Some(Approval {
                page: page_of(&address, url, port),
                number: number.clone(),
            })),
            PairAnswer::Paired { public, key } => break (public, key),
            PairAnswer::Refused(why) => return Err(bad(format!("the hub refused: {why}"))),
        }
        // The hub is heard every few seconds, so this is soon enough.
        if ctx.cancelled() {
            return Err(bad("stopped waiting for the hub".into()));
        }
    };
    let hub = Hub {
        address,
        public,
        key,
    };
    let text = serde_json::to_vec_pretty(&hub).context("writing down the hub")?;
    write_private(&file(db), &text).map_err(|e| Failure::from_io(&e, "writing down the hub"))?;
    // Whatever another hub had is not what this one has.
    sync::reset(&index)?;
    Ok(hub)
}

/// Send what changed. The caller holds the database's lock.
pub(crate) fn sync_now(
    path: &Path,
    version: &str,
    and_compare: bool,
    confirm: &[i64],
    wait: bool,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<SyncReport, Failure> {
    let hub = hub_of(path)?.ok_or_else(|| {
        let text = "this computer has no hub; pair it with one first (nasdedup hub pair)";
        Failure::new(FailureKind::BadRequest, text.to_string())
    })?;
    let mut db = Db::open(path)?;
    let confirm = &whereabouts::samples_to_confirm(&db, confirm)?;
    let (first, mut found) = once(&mut db, &hub, version, confirm, stopped)?;
    if wait {
        found = until_ready(&mut db, &hub, version, found, stopped)?;
    }
    let and_compare = and_compare || (!found.busy && db.meta(OWED)?.as_deref() == Some("1"));
    db.set_meta(OWED, if found.busy { "1" } else { "0" })?;
    let mut report = SyncReport {
        address: hub.address.clone(),
        folders: first.folders,
        entries: first.entries,
        listings: first.listings,
        refused: first.refused,
        anew: first.anew,
        sampled: 0,
        more_soon: found.more_soon,
        busy: found.busy,
    };
    if and_compare && !found.sizes.is_empty() && !stopped() {
        let options = CompareOptions {
            low_priority: true,
            ..CompareOptions::default()
        };
        let done = compare(&mut db, &options, &Until(stopped))?;
        report.sampled = done.sampled + done.hashed;
        if report.sampled > 0 && !stopped() {
            let (more, mut found) = once(&mut db, &hub, version, &[], stopped)?;
            if wait {
                found = until_ready(&mut db, &hub, version, found, stopped)?;
            }
            report.folders += more.folders;
            report.entries += more.entries;
            (report.more_soon, report.busy) = (found.more_soon, found.busy);
        }
    }
    Ok(report)
}

/// Ask a hub that is busy again and again. What it says last may still be that it is.
fn until_ready(
    db: &mut Db,
    hub: &Hub,
    version: &str,
    mut found: Findings,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<Findings> {
    let since = std::time::Instant::now();
    while found.busy && since.elapsed() < BUSY && pause(AGAIN, stopped) {
        found = once(db, hub, version, &[], stopped)?.1;
    }
    Ok(found)
}

struct Until<'a>(&'a (dyn Fn() -> bool + Sync));

impl ScanMonitor for Until<'_> {
    fn cancelled(&self) -> bool {
        (self.0)()
    }
}

/// One connection: everything that changed, and the sizes the hub asks about.
fn once(
    db: &mut Db,
    hub: &Hub,
    version: &str,
    confirm: &[Vec<u8>],
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<(Sent, Findings)> {
    let mut channel = connect(reach(&hub.address)?, &hub.public, &hub.key)?;
    channel.send(&hello(db, version, false)?)?;
    let (index, received) = match channel.receive()? {
        Welcome::Ready { index, received } => (index, received),
        Welcome::Refused(why) => bail!("the hub refused: {why}"),
    };
    let mut deliver = |batch| match ask(&mut channel, &Say::Batch(batch))? {
        Reply::Done(done) => Ok(done),
        Reply::Failed(why) => bail!("the hub could not store it: {why}"),
        _ => bail!("the hub answered something else"),
    };
    let sent = sync::send(db, &index, received, &mut deliver, stopped)?;
    let finished = Say::Finished {
        others: sync::others_known(db)?,
        confirm: confirm
            .iter()
            .map(|s| nasdedup_core::hash::hex(s))
            .collect(),
    };
    let found = match ask(&mut channel, &finished)? {
        Reply::Finished(found) => *found,
        Reply::Failed(why) => bail!("the hub failed: {why}"),
        _ => bail!("the hub answered something else"),
    };
    if found.busy {
        return Ok((sent, found));
    }
    sync::want(db, &found.sizes)?;
    if found.others {
        let mut others = Others::default();
        loop {
            match heard(&mut channel)? {
                Reply::Others(more) if more.copies.is_empty() && more.sizes.is_empty() => break,
                Reply::Others(more) => {
                    others.copies.extend(more.copies);
                    others.sizes.extend(more.sizes);
                }
                _ => bail!("the hub answered something else"),
            }
        }
        sync::keep_others(db, &others)?;
        whereabouts::refresh(db, false, stopped)?;
    }
    Ok((sent, found))
}

fn ask(channel: &mut Channel<TcpStream>, say: &Say) -> anyhow::Result<Reply> {
    channel.send(say)?;
    heard(channel)
}

/// The hub's next message. When none comes in time that is another trouble than a line that broke.
fn heard<T: DeserializeOwned>(channel: &mut Channel<TcpStream>) -> anyhow::Result<T> {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    channel.receive().map_err(|e| {
        // Which of the two it is differs by system.
        let late = |io: &std::io::Error| matches!(io.kind(), TimedOut | WouldBlock);
        match e.chain().filter_map(|c| c.downcast_ref()).any(late) {
            true => anyhow::anyhow!(
                "it did not answer for {} minutes. It may be busy; the next check asks it again",
                PATIENCE.as_secs() / 60
            ),
            false => e.context("the hub hung up"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_to_open_is_a_web_page() {
        let page = |url: Option<&str>| page_of("nas.local:8425", url.map(String::from), 8420);
        assert_eq!(page(None), "http://nas.local:8420/computers");
        assert_eq!(
            page(Some("https://nas.example/")),
            "https://nas.example/computers"
        );
        for odd in ["file:///c:/x", "calc.exe", "http://a b"] {
            assert_eq!(page(Some(odd)), "http://nas.local:8420/computers");
        }
    }

    #[test]
    fn an_address_has_the_hubs_port_unless_it_names_one() {
        let cases = [
            ("nas.local", "nas.local:8425"),
            (" nas:9000 ", "nas:9000"),
            ("10.0.0.2", "10.0.0.2:8425"),
            ("fe80::1", "[fe80::1]:8425"),
            ("[fe80::1]", "[fe80::1]:8425"),
            ("[fe80::1]:9", "[fe80::1]:9"),
        ];
        for (given, expected) in cases {
            assert_eq!(with_port(given), expected);
        }
    }
}
