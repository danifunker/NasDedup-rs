//! Taking in the other computers' indexes (docs/PLAN.md, milestone 5).
//!
//! Each connection is encrypted from its first message (`nasdedup-link`). One without a key of
//! this hub's can only ask to be let in: it waits on the line until somebody who is signed in to
//! the web pages says yes or no. What comes in goes through `nasdedup_core::sync` into a database
//! of that computer's own, and from there into the combined one (`store`).
//!
//! This runs in the hub itself and not in the part that is shut in (`front`): only somebody with
//! a key gets past the handshake, whose code is small and in safe Rust.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use nasdedup_controller::link::{PairAnswer, PairRequest};
use nasdedup_core::sync::{self, Findings, Hello, Others, Reply, Say, Welcome};
use nasdedup_core::Db;
use nasdedup_link::{Caller, Channel, Knock};

use crate::computers::{Computer, Computers};
use crate::store::Store;

/// Connections at once; a home has fewer computers.
const MOST: usize = 16;

/// A stranger has this long to show it is none.
const HANDSHAKE: Duration = Duration::from_secs(15);

/// An agent that looks through a large index says nothing for a while.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// How long a computer may wait to be let in, and how often it is told that it still does.
const WAIT: Duration = Duration::from_secs(15 * 60);
const STILL: Duration = Duration::from_secs(3);

/// What every connection needs.
pub struct Hub {
    pub store: Store,
    pub computers: Computers,
    /// It may read a little of its own files to compare them with a computer's.
    pub compares: bool,
    /// Where one lets computers in: a whole address, or only the port of the web pages on this
    /// machine. `None` when it shows none, and then nobody can be let in.
    pub pages: Option<(Option<String>, u16)>,
}

/// Take connections from now on, on threads of its own.
pub fn start(listener: TcpListener, hub: Arc<Hub>) {
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) => {
                    log::warn!("a computer could not connect: {e}");
                    // Out of handles, say: it would fail again at once.
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };
            if open.load(Ordering::Relaxed) >= MOST {
                continue;
            }
            open.fetch_add(1, Ordering::Relaxed);
            let hub = Arc::clone(&hub);
            let done = Leave(Arc::clone(&open));
            std::thread::spawn(move || {
                let _done = done;
                let from = stream
                    .peer_addr()
                    .map_or("?".into(), |a| a.ip().to_string());
                if let Err(e) = answer(stream, &from, &hub) {
                    log::warn!("a connection from {from} ended: {e:#}");
                }
            });
        }
    });
}

/// Counts a connection out, however it ends.
struct Leave(Arc<AtomicUsize>);

impl Drop for Leave {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn answer(stream: TcpStream, from: &str, hub: &Hub) -> Result<()> {
    stream.set_read_timeout(Some(HANDSHAKE))?;
    stream.set_write_timeout(Some(HANDSHAKE))?;
    stream.set_nodelay(true)?;
    let knock = Knock::hear(stream)?;
    match knock.caller.clone() {
        Caller::Pairing => {
            let (channel, number) = knock.accept_pairing()?;
            let_in(channel, &number, from, hub)
        }
        Caller::Paired(id) => {
            let Some((identity, computer)) = hub.computers.find(&id)? else {
                bail!("its key is not known here");
            };
            let channel = knock.accept(&identity, &computer.key)?;
            let mut db = hub.store.open(&computer.machine_id)?;
            let result = converse(channel, &mut db, &computer, hub);
            if let Err(e) = &result {
                drop(db);
                hub.store.check(&computer.machine_id, e);
                return result;
            }
            sync::abandon(&db, &computer.machine_id)
        }
    }
}

fn refuse(channel: &mut Channel<TcpStream>, why: &str) -> Result<()> {
    channel.send(&PairAnswer::Refused(why.into()))?;
    bail!("{why}")
}

/// Hold the line until somebody decides on the web pages.
fn let_in(mut channel: Channel<TcpStream>, number: &str, from: &str, hub: &Hub) -> Result<()> {
    let asked: PairRequest = channel.receive()?;
    let Some((url, port)) = &hub.pages else {
        return refuse(
            &mut channel,
            "it shows no web pages, where one would let this computer in",
        );
    };
    if !hub.store.is_id(&asked.machine_id) {
        return refuse(&mut channel, "the ID of this computer is damaged");
    }
    let name = asked.hostname.as_str();
    let place = hub.computers.knock(&asked.machine_id, name, number, from);
    let Some(id) = place else {
        return refuse(
            &mut channel,
            "too many computers are waiting; try again later",
        );
    };
    log::info!("{name} at {from} asks to be let in; its number is {number}");
    let _gone = Gone(&hub.computers, id);
    let until = Instant::now() + WAIT;
    let still = PairAnswer::Waiting {
        url: url.clone(),
        port: *port,
    };
    let mut told: Option<Instant> = None;
    loop {
        match hub.computers.verdict(id) {
            Ok(Some(true)) => break,
            Ok(Some(false)) => {
                return refuse(&mut channel, "somebody declined it on the web pages")
            }
            Err(()) => return refuse(&mut channel, "this computer asked again"),
            Ok(None) if Instant::now() > until => return refuse(&mut channel, "nobody let it in"),
            Ok(None) => {}
        }
        // Also how we notice that it hung up.
        if told.is_none_or(|t| t.elapsed() > STILL) {
            channel.send(&still)?;
            told = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let (identity, key) = hub.computers.admit(&asked.machine_id, name)?;
    channel.send(&PairAnswer::Paired {
        public: identity.public(),
        key,
    })?;
    log::info!("{name} was let in");
    Ok(())
}

/// Takes a computer out of the line, however its connection ends.
struct Gone<'a>(&'a Computers, u64);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        self.0.leave(self.1);
    }
}

/// Small enough for a message each, and an empty one last.
fn in_parts(all: Others) -> Vec<Others> {
    const MANY: usize = 2000;
    let copies = all.copies.chunks(MANY).map(|c| Others {
        copies: c.to_vec(),
        sizes: Vec::new(),
    });
    let sizes = all.sizes.chunks(MANY).map(|s| Others {
        copies: Vec::new(),
        sizes: s.to_vec(),
    });
    copies.chain(sizes).chain([Others::default()]).collect()
}

fn converse(
    mut channel: Channel<TcpStream>,
    db: &mut Db,
    computer: &Computer,
    hub: &Hub,
) -> Result<()> {
    channel.stream().set_read_timeout(Some(PATIENCE))?;
    channel.stream().set_write_timeout(Some(PATIENCE))?;
    let hello: Hello = channel.receive()?;
    let welcome = if hello.machine_id == computer.machine_id {
        sync::welcome(db, &hello)?
    } else {
        // Its database was made anew, or its key was copied to another computer.
        Welcome::Refused(
            "this computer has another index than when it was paired; pair again".into(),
        )
    };
    channel.send(&welcome)?;
    if let Welcome::Refused(why) = welcome {
        bail!("{} was refused: {why}", hello.hostname);
    }
    let mut batches = 0;
    loop {
        match channel.receive()? {
            Say::Batch(batch) => {
                // Shut out while it was talking.
                if hub.computers.find(&computer.key.id)?.is_none() {
                    channel.send(&Reply::Failed("this computer was removed".into()))?;
                    bail!("{} was removed", hello.hostname);
                }
                match sync::take(db, &computer.machine_id, &batch) {
                    Ok(done) => channel.send(&Reply::Done(done))?,
                    Err(e) => {
                        channel.send(&Reply::Failed(format!("{e:#}")))?;
                        return Err(e);
                    }
                }
                batches += 1;
            }
            Say::Finished { others, confirm } => {
                // Before the answer, which depends on what the others have.
                hub.store.combine()?;
                hub.store.ask_for(&computer.machine_id, &confirm)?;
                let known = hub.store.others(&computer.machine_id)?;
                let news = known.digest()? != others;
                let found = Findings {
                    sizes: hub.store.wanted(&computer.machine_id)?,
                    others: news,
                    more_soon: hub.compares && hub.store.look_closer(),
                };
                channel.send(&Reply::Finished(Box::new(found)))?;
                if news {
                    for part in in_parts(known) {
                        channel.send(&Reply::Others(Box::new(part)))?;
                    }
                }
                break;
            }
        }
    }
    log::info!("{} synced, {batches} batches", hello.hostname);
    Ok(())
}
