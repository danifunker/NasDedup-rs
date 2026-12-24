//! The half of the web console that is on the network, in a process that can do nothing else.
//!
//! The hub reads every file of the NAS, so the code that takes bytes from strangers is kept
//! apart from it. On Linux, as root, that is a second process of this same program: it
//! is handed the listening socket and a few channels to the hub, then shuts itself
//! in an empty folder under an account of its own without any rights
//! (`platform::confine::shut_in`), and only then takes its first request. It turns HTTP into
//! questions and answers into HTTP. It has no file, no index and no password list;
//! someone who took it over could see what people who are signed in send and get,
//! and ask the hub what any browser can ask.
//!
//! Anywhere else, and for a user who is not root, both halves run in one process,
//! which then holds nothing its user does not.

use std::net::TcpListener;
use std::sync::Arc;

use anyhow::Result;

use crate::web::{http, Web};

/// Answer on `listener` from now on, on threads of its own.
pub fn start(listener: TcpListener, web: Arc<Web>) -> Result<()> {
    #[cfg(target_os = "linux")]
    if apart::wanted() {
        return apart::start(listener, web);
    }
    let workers = (0..http::WORKERS).map(|_| {
        let web = Arc::clone(&web);
        move |ask| Some(web.answer(&ask))
    });
    let workers: Vec<_> = workers.collect();
    std::thread::spawn(move || {
        if let Err(e) = http::run(listener, workers) {
            log::error!("the web pages ended: {e:#}");
        }
    });
    Ok(())
}

/// Be the front, if this process was started as one. The program must do nothing before this.
pub fn run_if_front() {
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some(apart::ARG) {
        std::process::exit(match apart::be_it() {
            Ok(()) => 0,
            Err(_) => 1,
        });
    }
}

#[cfg(target_os = "linux")]
mod apart {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::sync_channel;
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{bail, Context, Result};
    use nasdedup_core::platform::confine::{read_frame, shut_in, HelperLink, Link};
    use serde::de::DeserializeOwned;
    use serde::Serialize;

    use crate::web::http::{self, Answer, Ask};
    use crate::web::Web;

    /// The argument that turns the program into a front.
    pub const ARG: &str = "--nasdedup-front";

    const MEMORY: u64 = 1 << 30;

    /// Longer than any question: headers are limited by the server, forms by `http`.
    const ASK_LIMIT: usize = 1 << 20;
    /// Longer than any page.
    const ANSWER_LIMIT: usize = 256 << 20;

    const READY: &[u8] = b"ready";

    pub fn wanted() -> bool {
        // Only root has rights to give up, and may give them up.
        nasdedup_core::platform::is_root()
    }

    fn put(to: &mut UnixStream, what: &impl Serialize) -> Result<()> {
        let text = serde_json::to_vec(what)?;
        to.write_all(&u32::try_from(text.len())?.to_le_bytes())?;
        Ok(to.write_all(&text)?)
    }

    /// An answer's bytes follow its text.
    fn put_answer(to: &mut UnixStream, answer: &Answer) -> Result<()> {
        put(to, answer)?;
        to.write_all(&u32::try_from(answer.raw.len())?.to_le_bytes())?;
        Ok(to.write_all(&answer.raw)?)
    }

    fn get_answer(from: &mut UnixStream) -> Result<Answer> {
        let mut answer: Answer = get(from, ANSWER_LIMIT)?;
        answer.raw = get_bytes(from, ANSWER_LIMIT)?;
        Ok(answer)
    }

    fn get<T: DeserializeOwned>(from: &mut UnixStream, limit: usize) -> Result<T> {
        Ok(serde_json::from_slice(&get_bytes(from, limit)?)?)
    }

    fn get_bytes(from: &mut UnixStream, limit: usize) -> Result<Vec<u8>> {
        let mut len = [0; 4];
        from.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len > limit {
            bail!("a message is too long");
        }
        let mut text = Vec::new();
        from.take(len as u64).read_to_end(&mut text)?;
        Ok(text)
    }

    // --- the hub's side -----------------------------------------------------

    /// A front that is ready, and our ends of its channels.
    fn launch(listener: &File) -> Result<(Link, Vec<UnixStream>)> {
        let program = std::env::current_exe()?;
        let mut link = Link::start(&program, ARG, MEMORY).context("starting it")?;
        link.send(b"", Some((listener, true)))?;
        let mut ours = Vec::new();
        for _ in 0..http::WORKERS {
            let (here, there) = UnixStream::pair()?;
            link.send(b"", Some((&File::from(OwnedFd::from(there)), true)))?;
            ours.push(here);
        }
        let said = read_frame(&mut link.reader()).context("it ended at once")?;
        if said != READY {
            bail!("it cannot be shut in: {}", String::from_utf8_lossy(&said));
        }
        Ok((link, ours))
    }

    /// Answer until the front is gone.
    fn converse(ours: Vec<UnixStream>, web: &Web) {
        std::thread::scope(|s| {
            for mut channel in ours {
                s.spawn(move || {
                    while let Ok(ask) = get::<Ask>(&mut channel, ASK_LIMIT) {
                        if put_answer(&mut channel, &web.answer(&ask)).is_err() {
                            return;
                        }
                    }
                });
            }
        });
    }

    pub fn start(listener: TcpListener, web: Arc<Web>) -> Result<()> {
        let listener = File::from(OwnedFd::from(listener));
        let (tell, told) = sync_channel(1);
        // The front ends with the thread that starts it, so that one stays.
        std::thread::spawn(move || {
            let mut first = Some(tell);
            loop {
                let launched = launch(&listener);
                match (launched, first.take()) {
                    (Ok((link, ours)), tell) => {
                        if let Some(tell) = tell {
                            let _ = tell.send(Ok(()));
                        }
                        converse(ours, &web);
                        drop(link);
                        log::warn!("the web pages stopped; they are started again");
                    }
                    (Err(e), Some(tell)) => {
                        let _ = tell.send(Err(e));
                        return;
                    }
                    (Err(e), None) => log::error!("the web pages could not be started: {e:#}"),
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        told.recv()?
            .context("the part of the web pages that is on the network")
    }

    // --- the front's side ---------------------------------------------------

    pub fn be_it() -> Result<()> {
        // A panic is seen as an end; there is nobody to print it to.
        std::panic::set_hook(Box::new(|_| {}));
        let mut link = HelperLink::from_std()?;
        let mut handed = || -> Result<OwnedFd> {
            let (_, file) = link.recv()?;
            Ok(file.context("a socket")?.into())
        };
        let listener = TcpListener::from(handed()?);
        let mut channels = Vec::new();
        for _ in 0..http::WORKERS {
            channels.push(UnixStream::from(handed()?));
        }
        if let Err(why) = shut_in(MEMORY) {
            link.send(why.as_bytes())?;
            bail!(why);
        }
        link.send(READY)?;
        let workers = channels.into_iter().map(|mut channel| {
            move |ask: Ask| {
                let asked = put(&mut channel, &ask);
                let answer: Result<Answer> = asked.and_then(|()| get_answer(&mut channel));
                // Without the hub there is nothing to say, and a new front takes over.
                Some(answer.unwrap_or_else(|_| std::process::exit(0)))
            }
        });
        http::run(listener, workers.collect())
    }
}
