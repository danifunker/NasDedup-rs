//! The web console: the desktop app's pages in a browser (docs/PLAN.md, milestone 7).
//!
//! A shell like the others: everything on a page comes from
//! `nasdedup_controller::app`, in its form without commands. It reads the index
//! and nothing else, so it needs no access to a scanned disk and gets none: in
//! the container setup it is a container of its own.
//!
//! - Every page but the sign-in needs a session (`accounts`), and there is no
//!   script anywhere: file names come from the disks and are only ever text.
//! - It speaks plain HTTP, for the user's reverse proxy or a network they trust
//!   (docs/security.md, "The console").
//! - One controller serves everybody. It is read again when a page is asked for
//!   and what it has is old; a page shows what is there meanwhile.

use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use nasdedup_controller::app::{AppController, AppEffect, Page};
use nasdedup_controller::table::Sort;
use nasdedup_controller::{Controller, NoNotify, PathNaming, PathStyle};
use tiny_http::{Header, Method, Request, Response, Server};

pub mod accounts;
mod page;

use accounts::{Accounts, Sessions, SignIn};

/// Requests answered at the same time.
const WORKERS: usize = 4;

/// A sign-in form is far smaller.
const BODY_LIMIT: u64 = 4096;

/// How old the figures may be before they are read again.
const FRESH: Duration = Duration::from_secs(15);

/// How long the first page waits for them.
const FIRST_READ: Duration = Duration::from_secs(3);

const COOKIE: &str = "nasdedup";

/// Holds how this browser wants paths written.
const PATHS_COOKIE: &str = "nasdedup-paths";

pub struct Options {
    pub listen: SocketAddr,
    pub db: PathBuf,
    pub accounts: PathBuf,
    /// People reach it over HTTPS, so their browsers may send the cookie no other way.
    pub https: bool,
    /// What the NAS is called on the network; else the name the browser reached us by.
    pub nas_name: Option<String>,
    pub version: &'static str,
}

struct Console {
    app: AppController,
    /// When the last read was asked for, and how long it took once it ended.
    asked: Instant,
    took: Option<Duration>,
    trouble: Option<String>,
}

impl Console {
    fn tick(&mut self) {
        for effect in self.app.tick() {
            if let AppEffect::Alert { title, text } = effect {
                self.trouble = Some(format!("{title}: {text}"));
            }
        }
        if !self.app.loading() && self.took.is_none() {
            self.took = Some(self.asked.elapsed());
        }
    }

    /// Read again what is old. An index that takes long to read is read less often.
    fn freshen(&mut self) {
        self.tick();
        let old = |took: Duration| self.asked.elapsed() > FRESH.max(took * 5);
        if self.took.is_some_and(old) {
            self.trouble = None;
            self.asked = Instant::now();
            self.took = None;
            self.app.refresh();
        }
    }
}

struct Web {
    options: Options,
    console: Mutex<Console>,
    accounts: Accounts,
    sessions: Sessions,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serve until the process ends. `ready` is told the address, which may have been asked for as
/// port 0.
pub fn serve(options: Options, ready: impl FnOnce(SocketAddr)) -> Result<()> {
    let server = Server::http(options.listen)
        .map_err(|e| anyhow!("listening on {}: {e}", options.listen))?;
    let app = AppController::viewer(Arc::new(NoNotify), options.db.clone(), options.version);
    let web = Web {
        console: Mutex::new(Console {
            app,
            asked: Instant::now(),
            took: None,
            trouble: None,
        }),
        accounts: Accounts::new(options.accounts.clone()),
        sessions: Sessions::default(),
        options,
    };
    if let Some(at) = server.server_addr().to_ip() {
        ready(at);
    }
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| loop {
                match server.recv() {
                    Ok(request) => web.handle(request),
                    Err(e) => log::warn!("a request could not be taken: {e}"),
                }
            });
        }
    });
    Ok(())
}

/// What goes back: a status, a kind, a body, and headers of its own.
struct Answer {
    status: u16,
    kind: &'static str,
    body: String,
    headers: Vec<(&'static str, String)>,
}

impl Answer {
    fn page(status: u16, body: String) -> Self {
        Answer {
            status,
            kind: "text/html; charset=utf-8",
            body,
            headers: Vec::new(),
        }
    }

    fn go_to(place: &str) -> Self {
        let mut answer = Self::page(303, String::new());
        answer.headers.push(("Location", place.to_string()));
        answer
    }

    fn with(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    let mut all = request.headers().iter();
    all.find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

/// The value of one of our cookies.
fn cookie<'a>(request: &'a Request, wanted: &str) -> Option<&'a str> {
    header(request, "Cookie")?.split(';').find_map(|c| {
        let (name, value) = c.trim().split_once('=')?;
        (name == wanted).then_some(value)
    })
}

/// The host in a `Host` header, without the port.
fn host_name(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

fn style_named(id: &str) -> Option<PathStyle> {
    PathStyle::ALL.into_iter().find(|s| s.id() == id)
}

/// Whether a form was sent from our own page. Browsers say so; what says nothing is no browser,
/// and carries nobody's cookie.
fn from_here(request: &Request) -> bool {
    // The clearest answer, which browsers give over HTTPS and to this machine itself.
    if let Some(site) = header(request, "Sec-Fetch-Site") {
        return site == "same-origin";
    }
    let Some(origin) = header(request, "Origin") else {
        return true;
    };
    // A proxy may ask by another name; no form can set these headers.
    let mut names = ["Host", "X-Forwarded-Host"].into_iter();
    names.any(|n| {
        let from = origin.split_once("://").map(|(_, o)| o);
        from.is_some() && header(request, n) == from
    })
}

fn form(request: &mut Request) -> Option<String> {
    let mut body = String::new();
    let mut from = request.as_reader().take(BODY_LIMIT);
    from.read_to_string(&mut body).ok()?;
    Some(body)
}

impl Web {
    fn handle(&self, mut request: Request) {
        let answer = self.answer(&mut request);
        let mut response = Response::from_string(answer.body).with_status_code(answer.status);
        let fixed = [
            ("Content-Type", answer.kind.to_string()),
            // File names are nobody else's business: not a cache's, a frame's or a linked site's.
            ("Cache-Control", "no-store".into()),
            // Not "no-referrer": with that a browser hides from us where a form comes from.
            ("Referrer-Policy", "same-origin".into()),
            ("X-Content-Type-Options", "nosniff".into()),
            (
                "Content-Security-Policy",
                "default-src 'none'; style-src 'self'; form-action 'self'; \
                 base-uri 'none'; frame-ancestors 'none'"
                    .into(),
            ),
        ];
        for (name, value) in fixed.into_iter().chain(answer.headers) {
            match Header::from_bytes(name, value) {
                Ok(h) => response.add_header(h),
                Err(()) => log::warn!("the header {name} could not be sent"),
            }
        }
        // The browser may have left.
        let _ = request.respond(response);
    }

    fn answer(&self, request: &mut Request) -> Answer {
        let url = request.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        let post = *request.method() == Method::Post;
        if !post && *request.method() != Method::Get {
            return Answer::page(405, page::message("That cannot be done here."));
        }
        if post && !from_here(request) {
            return Answer::page(403, page::message("This form came from another site."));
        }
        if path == "/style.css" {
            let mut answer = Answer::page(200, page::STYLE.to_string());
            answer.kind = "text/css; charset=utf-8";
            return answer;
        }
        let user = cookie(request, COOKIE).and_then(|c| self.sessions.user(c, &self.accounts));
        match (post, path, user) {
            (true, "/login", _) => self.sign_in(request),
            (true, "/logout", _) => {
                if let Some(c) = cookie(request, COOKIE) {
                    self.sessions.end(c);
                }
                Answer::go_to("/login").with("Set-Cookie", self.cookie_of("", 0))
            }
            (true, "/paths", Some(_)) => self.choose_paths(request),
            (true, _, _) => Answer::page(404, page::message("There is no such page.")),
            (false, "/login", None) => Answer::page(200, page::sign_in(self.accounts.any(), None)),
            (false, "/login", Some(_)) => Answer::go_to("/"),
            (false, _, None) => Answer::go_to("/login"),
            (false, _, Some(user)) => {
                let naming = self.naming(request);
                self.show(&url, path, query, &user, naming)
            }
        }
    }

    fn cookie_of(&self, value: &str, seconds: u64) -> String {
        let secure = if self.options.https { "; Secure" } else { "" };
        format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}")
    }

    fn naming(&self, request: &Request) -> PathNaming {
        let chosen = cookie(request, PATHS_COOKIE).and_then(style_named);
        let reached = header(request, "Host").map_or("nas", host_name);
        PathNaming {
            style: chosen.unwrap_or_default(),
            server: self
                .options
                .nas_name
                .clone()
                .unwrap_or_else(|| reached.to_string()),
        }
    }

    /// Remember the choice in the browser, and go back to where it was made.
    fn choose_paths(&self, request: &mut Request) -> Answer {
        let Some(body) = form(request) else {
            return Answer::page(400, page::message("The form could not be read."));
        };
        let style = page::query_value(&body, "style").and_then(|s| style_named(&s));
        let back = page::query_value(&body, "back").unwrap_or_default();
        // A place of ours only: two slashes would begin another site's address.
        let plain = back.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
        let ours = back.starts_with('/') && !back.starts_with("//") && plain;
        let answer = Answer::go_to(if ours { &back } else { "/" });
        match style {
            Some(style) => {
                let value = format!(
                    "{PATHS_COOKIE}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
                    style.id()
                );
                answer.with("Set-Cookie", value)
            }
            None => answer,
        }
    }

    fn sign_in(&self, request: &mut Request) -> Answer {
        let from: Option<IpAddr> = request.remote_addr().map(|a| a.ip());
        let Some(body) = form(request) else {
            return Answer::page(400, page::message("The form could not be read."));
        };
        let field = |name| page::query_value(&body, name).unwrap_or_default();
        let (user, password) = (field("user"), field("password"));
        match self
            .sessions
            .sign_in(&self.accounts, &user, &password, from)
        {
            SignIn::Welcome(token) => {
                log::info!("{user} signed in");
                let seconds = accounts::LONGEST.as_secs();
                Answer::go_to("/").with("Set-Cookie", self.cookie_of(&token, seconds))
            }
            SignIn::Wrong => {
                log::warn!("a sign-in failed");
                let why = "That name and password do not go together.";
                Answer::page(401, page::sign_in(self.accounts.any(), Some(why)))
            }
            SignIn::Wait(seconds) => {
                let why = format!("Too many attempts. Try again in {seconds} seconds.");
                Answer::page(429, page::sign_in(self.accounts.any(), Some(&why)))
                    .with("Retry-After", seconds.to_string())
            }
        }
    }

    fn show(&self, url: &str, path: &str, query: &str, user: &str, naming: PathNaming) -> Answer {
        let mut console = lock(&self.console);
        console.freshen();
        let patience = Instant::now() + FIRST_READ;
        while console.app.loading() && Instant::now() < patience {
            // Others get their turn meanwhile.
            drop(console);
            std::thread::sleep(Duration::from_millis(20));
            console = lock(&self.console);
            console.tick();
        }
        // Others may want them otherwise; the lock is held until the page has its table.
        let style = naming.style;
        console.app.name_paths(naming);
        let frame = page::Frame {
            url,
            style,
            user,
            version: self.options.version,
            trouble: console.trouble.clone(),
            scanning: console.app.scanning(),
            loading: console.app.loading(),
        };
        if path == "/" {
            return Answer::page(200, page::overview(&frame, &console.app.overview()));
        }
        if path == "/duplicates/places" {
            let key = page::query_value(query, "of").unwrap_or_default();
            let places = console.app.places(&key);
            let status = if places.is_empty() { 404 } else { 200 };
            return Answer::page(status, page::places(&frame, &places));
        }
        let mut all = Page::ALL.into_iter();
        let Some(which) = all.find(|p| path.strip_prefix('/') == Some(page::name(*p))) else {
            return Answer::page(404, page::message("There is no such page."));
        };
        let number = page::query_value(query, "sort").and_then(|v| v.parse().ok());
        let sort = number.map(|column| Sort {
            column,
            descending: page::query_value(query, "down").is_some(),
        });
        let view = console.app.view_of(which, sort);
        // Drawing a long table is slow enough to let others go first.
        drop(console);
        Answer::page(200, page::table(&frame, &view))
    }
}
