//! Taking in the other computers' indexes (docs/PLAN.md, milestone 5).
//!
//! Each connection is encrypted from its first message (`nasdedup-link`). One without a key of
//! this hub's gets nothing but pairing, and that only while there is a code. What
//! comes in goes through `nasdedup_core::sync`, into the index the hub's own scans fill, which
//! is what makes copies on two machines show up on every page.
//!
//! This runs in the hub itself and not in the part that is shut in (`front`): only somebody with
//! a key gets past the handshake, whose code is small and in safe Rust.

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use nasdedup_controller::link::{PairAnswer, PairRequest};
use nasdedup_core::db::WorkLock;
use nasdedup_core::sync::{self, Hello, Reply, Say, Welcome};
use nasdedup_core::{siblings, Db};
use nasdedup_link::{Caller, Channel, Knock};

use crate::computers::{Computer, Computers};

/// Connections at once; a home has fewer computers.
const MOST: usize = 16;

/// A stranger has this long to show it is none.
const HANDSHAKE: Duration = Duration::from_secs(15);

/// An agent that looks through a large index says nothing for a while.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// Take connections from now on, on threads of its own.
pub fn start(listener: TcpListener, db: PathBuf, computers: Arc<Computers>) {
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
            let (db, computers) = (db.clone(), Arc::clone(&computers));
            let done = Leave(Arc::clone(&open));
            std::thread::spawn(move || {
                let _done = done;
                let from = stream
                    .peer_addr()
                    .map_or("?".into(), |a| a.ip().to_string());
                if let Err(e) = answer(stream, &db, &computers) {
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

fn answer(stream: TcpStream, db: &Path, computers: &Computers) -> Result<()> {
    stream.set_read_timeout(Some(HANDSHAKE))?;
    stream.set_write_timeout(Some(HANDSHAKE))?;
    stream.set_nodelay(true)?;
    let knock = Knock::hear(stream)?;
    match knock.caller.clone() {
        Caller::Pairing => {
            let Some((code, _)) = computers.code()? else {
                bail!("it wanted to pair, and there is no code");
            };
            let mut channel = knock.accept_pairing(&code)?;
            let asked: PairRequest = channel.receive()?;
            let Some((identity, key)) =
                computers.admit(&code, &asked.machine_id, &asked.hostname)?
            else {
                return channel.send(&PairAnswer::Refused("the code was used already".into()));
            };
            channel.send(&PairAnswer::Paired {
                public: identity.public(),
                key,
            })?;
            log::info!("{} was paired", asked.hostname);
            Ok(())
        }
        Caller::Paired(id) => {
            let Some((identity, computer)) = computers.find(&id)? else {
                bail!("its key is not known here");
            };
            let channel = knock.accept(&identity, &computer.key)?;
            let mut db = Db::open(db)?;
            let result = converse(channel, &mut db, &computer, computers);
            sync::abandon(&db, &computer.machine_id)?;
            result
        }
    }
}

fn converse(
    mut channel: Channel<TcpStream>,
    db: &mut Db,
    computer: &Computer,
    computers: &Computers,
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
                if computers.find(&computer.key.id)?.is_none() {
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
            Say::Finished => {
                let sizes = sync::wanted(db, &computer.machine_id)?;
                channel.send(&Reply::Wanted(sizes))?;
                break;
            }
        }
    }
    log::info!("{} synced, {batches} batches", hello.hostname);
    drop(channel);
    // While a scan runs, its end does this.
    if let (true, Some(path)) = (batches > 0, db.conn.path().map(PathBuf::from)) {
        if let Some(_alone) = WorkLock::take(&path)? {
            siblings::refresh(db, false, &|| false)?;
        }
    }
    Ok(())
}
