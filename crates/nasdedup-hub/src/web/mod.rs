//! The web console: the desktop app's pages in a browser (docs/PLAN.md, milestone 7), and the
//! scans of the hub it is part of.
//!
//! A shell like the others: everything on a page comes from
//! `nasdedup_controller::app`, in its form without commands, and from the
//! `control` of the service beside it. It changes no scanned file.
//!
//! - Every page but the sign-in needs a session (`accounts`), and there is no
//!   script anywhere: file names come from the disks and are only ever text.
//! - It speaks plain HTTP, for the user's reverse proxy or a network they trust
//!   (docs/security.md, "The console"). Taking requests off the wire is a part of its own
//!   (`http`), which on a NAS runs shut in (`crate::front`).
//! - One controller serves everybody. It is read again when a page is asked for
//!   and what it has is old; a page shows what is there meanwhile.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nasdedup_controller::app::finding::HITS;
use nasdedup_controller::app::{AppController, AppEffect, Page};
use nasdedup_controller::control::{Control, Overnight};
use nasdedup_controller::lists::Lists;
use nasdedup_controller::service::TimeOfDay;
use nasdedup_controller::table::Sort;
use nasdedup_controller::{Controller, Failure, FailureKind, NoNotify, PathNaming, PathStyle};

pub mod accounts;
mod clean;
pub mod http;
mod media;
mod page;

use crate::agents::Hub;
use accounts::{Accounts, Sessions, SignIn};
use http::{Answer, Ask};

/// How old the figures may be before they are read again.
const FRESH: Duration = Duration::from_secs(15);

/// Rows of a spreadsheet; no program opens many more.
const CSV_ROWS: usize = 500_000;

/// How long the first page waits for them.
const FIRST_READ: Duration = Duration::from_secs(3);

const COOKIE: &str = "nasdedup";

/// Holds how this browser wants paths written.
const PATHS_COOKIE: &str = "nasdedup-paths";

pub struct Options {
    pub accounts: Accounts,
    pub sessions: Sessions,
    /// People reach it over HTTPS, so their browsers may send the cookie no other way.
    pub https: bool,
    /// What the NAS is called on the network; else the name the browser reached us by.
    pub nas_name: Option<String>,
    pub version: &'static str,
    /// The scans of this same program, and the time the command line gave for them.
    pub scans: Option<(Arc<Control>, TimeOfDay)>,
    /// The indexes, and the computers that send theirs.
    pub hub: Arc<Hub>,
    /// The port they do it at, if this program takes them in.
    pub agents: Option<u16>,
}

struct Console {
    app: AppController,
    /// The index it reads: another one once there are other computers.
    db: PathBuf,
    /// When the last read was asked for, and how long it took once it ended.
    asked: Instant,
    took: Option<Duration>,
    trouble: Option<String>,
    /// Rounds that had ended when the last read began.
    rounds: u64,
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

    /// Read again what is old: at once when a round has ended since, else after a while. An
    /// index that takes long to read is read less often.
    fn freshen(&mut self, rounds: u64, db: &Path, version: &str) {
        if self.db != db {
            self.db = db.to_path_buf();
            self.app = AppController::viewer(Arc::new(NoNotify), self.db.clone(), version);
            (self.asked, self.took) = (Instant::now(), None);
        }
        self.tick();
        let news = rounds != self.rounds;
        let old = |took: Duration| news || self.asked.elapsed() > FRESH.max(took * 5);
        if self.took.is_some_and(old) {
            self.rounds = rounds;
            self.trouble = None;
            self.asked = Instant::now();
            self.took = None;
            self.app.refresh();
        }
    }
}

pub struct Web {
    options: Options,
    console: Mutex<Console>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a form was sent from our own page. Browsers say so; what says nothing is no browser,
/// and carries nobody's cookie.
fn from_here(ask: &Ask) -> bool {
    // The clearest answer, which browsers give over HTTPS and to this machine itself.
    if let Some(site) = ask.header("Sec-Fetch-Site") {
        return site == "same-origin";
    }
    let Some(origin) = ask.header("Origin") else {
        return true;
    };
    // A proxy may ask by another name; no form can set these headers.
    let from = origin.split_once("://").map(|(_, o)| o);
    from.is_some()
        && ["Host", "X-Forwarded-Host"]
            .map(|n| ask.header(n))
            .contains(&from)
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

fn message(status: u16, text: &str) -> Answer {
    Answer::page(status, page::message(text))
}

impl Web {
    pub fn new(options: Options) -> Self {
        let db = options.hub.store.shown().to_path_buf();
        let app = AppController::viewer(Arc::new(NoNotify), db.clone(), options.version);
        Web {
            console: Mutex::new(Console {
                app,
                db,
                asked: Instant::now(),
                took: None,
                trouble: None,
                rounds: 0,
            }),
            options,
        }
    }

    pub fn answer(&self, ask: &Ask) -> Answer {
        self.find(ask)
            // File names are nobody else's business: not a cache's, a frame's or a linked site's.
            .with("Cache-Control", "no-store".into())
            // Not "no-referrer": with that a browser hides from us where a form comes from.
            .with("Referrer-Policy", "same-origin".into())
            .with("X-Content-Type-Options", "nosniff".into())
            .with(
                "Content-Security-Policy",
                "default-src 'none'; style-src 'self'; img-src 'self'; media-src 'self'; form-action 'self'; \
                 base-uri 'none'; frame-ancestors 'none'"
                    .into(),
            )
    }

    fn find(&self, ask: &Ask) -> Answer {
        let (path, query) = ask.url.split_once('?').unwrap_or((&ask.url, ""));
        let post = match ask.method.as_str() {
            "GET" => false,
            "POST" if from_here(ask) => true,
            "POST" => return message(403, "This form came from another site."),
            _ => return message(405, "That cannot be done here."),
        };
        if path == "/style.css" {
            return Answer::new(200, "text/css; charset=utf-8", page::STYLE.to_string());
        }
        let (accounts, sessions) = (&self.options.accounts, &self.options.sessions);
        let open = ask
            .cookie(COOKIE)
            .is_some_and(|c| sessions.is_open(c, accounts));
        match (post, path, open) {
            (true, "/login", _) => self.sign_in(ask),
            (true, "/setup", _) => self.set_up(ask),
            (true, "/logout", _) => {
                if let Some(c) = ask.cookie(COOKIE) {
                    sessions.end(c);
                }
                Answer::go_to("/login").with("Set-Cookie", self.cookie_of("", 0))
            }
            (true, "/paths", true) => choose_paths(ask),
            (true, _, true) if path.starts_with("/scan/") => self.order(ask, path),
            (true, "/setup/folders" | "/settings/folders", true) => self.choose(ask, path),
            (true, _, true) if path.starts_with("/computers/") => self.computers(ask, path),
            (true, _, true) if path.starts_with("/lists/") => self.change_lists(ask, path),
            (true, "/songs/answer", true) => self.answer_songs(ask, "/song-versions"),
            (true, "/photos/answer", true) => self.answer_songs(ask, "/photo-versions"),
            (true, "/videos/answer", true) => self.answer_songs(ask, "/video-versions"),
            (true, _, _) => message(404, "There is no such page."),
            // Before anything else, whoever comes first chooses the password.
            (false, "/setup", _) if !accounts.any() => Answer::page(200, page::set_up(None)),
            (false, _, _) if !accounts.any() => Answer::go_to("/setup"),
            (false, "/login", false) => Answer::page(200, page::sign_in(None)),
            (false, "/login" | "/setup", true) => Answer::go_to("/"),
            (false, _, false) => Answer::go_to("/login"),
            (false, _, true) => self.show(ask, path, query),
        }
    }

    fn cookie_of(&self, value: &str, seconds: i64) -> String {
        let secure = if self.options.https { "; Secure" } else { "" };
        format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}")
    }

    fn welcome(&self, token: &str, next: &str) -> Answer {
        Answer::go_to(next).with("Set-Cookie", self.cookie_of(token, accounts::LONGEST))
    }

    fn set_up(&self, ask: &Ask) -> Answer {
        let field = |name| page::query_value(&ask.body, name).unwrap_or_default();
        let password = field("password");
        let accounts = &self.options.accounts;
        if accounts.any() {
            return message(403, "The password was set already.");
        }
        let again = |why: &str| Answer::page(400, page::set_up(Some(why)));
        if password != field("again") {
            return again("The two passwords are not the same.");
        }
        if password.chars().count() < accounts::SHORTEST {
            let least = accounts::SHORTEST;
            return again(&format!("It needs at least {least} characters."));
        }
        match self.options.sessions.set_up(accounts, &password) {
            Ok(Some(token)) => {
                log::info!("the password was set");
                let scans = self.options.scans.as_ref();
                let next = match scans.is_some_and(|(c, _)| !c.is_set_up()) {
                    true => "/setup/folders",
                    false if self.options.agents.is_some() => "/setup/computers",
                    false => "/",
                };
                self.welcome(&token, next)
            }
            Ok(None) => message(403, "The password was set already."),
            Err(e) => {
                log::error!("the password could not be stored: {e:#}");
                message(500, "The password could not be stored. The log says why.")
            }
        }
    }

    fn sign_in(&self, ask: &Ask) -> Answer {
        let accounts = &self.options.accounts;
        let password = page::query_value(&ask.body, "password").unwrap_or_default();
        let sessions = &self.options.sessions;
        match sessions.sign_in(accounts, &password, ask.from) {
            SignIn::Welcome(token) => {
                log::info!("a browser signed in");
                self.welcome(&token, "/")
            }
            SignIn::Wrong => {
                log::warn!("a sign-in failed");
                Answer::page(401, page::sign_in(Some("That is not the password.")))
            }
            SignIn::Wait(seconds) => {
                let why = format!("Too many attempts. Try again in {seconds} seconds.");
                Answer::page(429, page::sign_in(Some(&why)))
                    .with("Retry-After", seconds.to_string())
            }
        }
    }

    fn naming(&self, ask: &Ask) -> PathNaming {
        let chosen = ask.cookie(PATHS_COOKIE).and_then(style_named);
        let reached = ask.header("Host").map_or("nas", host_name);
        let own = self.options.nas_name.clone();
        PathNaming {
            style: chosen.unwrap_or_default(),
            server: own.unwrap_or_else(|| reached.to_string()),
        }
    }

    /// Start, stop or plan a scan.
    fn order(&self, ask: &Ask, path: &str) -> Answer {
        let Some((control, _)) = &self.options.scans else {
            return message(404, "This program does no scans.");
        };
        match path {
            "/scan/start" => control.scan_now(),
            "/scan/full" => control.full_check_now(),
            "/scan/overnight" => {
                let field = |name| page::query_value(&ask.body, name).unwrap_or_default();
                let what = match field("read").as_str() {
                    "nothing" => Overnight::Nothing,
                    "likely" => Overnight::Likely,
                    "everything" => Overnight::Everything,
                    _ => return message(400, "Choose what to read."),
                };
                let Ok(until) = field("until").parse() else {
                    return message(400, "A time looks like 07:00.");
                };
                if let Err(f) = control.set_overnight(what, until) {
                    log::error!("the choice could not be stored: {}", f.message);
                    return message(500, "Your choice could not be stored. The log says why.");
                }
            }
            "/scan/recheck" => {
                let days = page::query_value(&ask.body, "days").and_then(|d| d.parse().ok());
                let Some(days) = days.filter(|d| page::RECHECK_CHOICES.iter().any(|c| c.0 == *d))
                else {
                    return message(400, "Choose how often.");
                };
                if let Err(f) = control.set_recheck(days) {
                    log::error!("the choice could not be stored: {}", f.message);
                    return message(500, "Your choice could not be stored. The log says why.");
                }
            }
            "/scan/stop" => control.stop(),
            "/scan/schedule" => {
                let field = |name| page::query_value(&ask.body, name).unwrap_or_default();
                let at = match (field("when").as_str(), field("at").parse()) {
                    ("daily", Ok(at)) => Some(at),
                    ("asked", _) => None,
                    _ => return message(400, "A time looks like 02:30."),
                };
                if let Err(f) = control.set_schedule(at) {
                    let why = format!("The schedule could not be stored: {}", f.message);
                    return message(500, &why);
                }
            }
            _ => return message(404, "There is no such page."),
        }
        Answer::go_to("/settings")
    }

    /// Which folders are scanned from now on, and when.
    fn choose(&self, ask: &Ask, path: &str) -> Answer {
        let Some((control, _)) = &self.options.scans else {
            return message(404, "This program does no scans.");
        };
        let wanted = page::query_values(&ask.body, "folder");
        if wanted.is_empty() {
            return message(400, "Choose at least one folder.");
        }
        let first = !control.is_set_up();
        let chosen = match page::query_value(&ask.body, "at").map(|at| at.parse()) {
            Some(Ok(at)) => control.set_schedule(Some(at)),
            Some(Err(_)) => return message(400, "A time looks like 02:30."),
            None => Ok(()),
        };
        if let Err(f) = chosen.and_then(|()| control.choose_folders(&wanted)) {
            log::error!("the folders could not be stored: {}", f.message);
            return message(500, "Your choice could not be stored. The log says why.");
        }
        if !first {
            // What was left out leaves the reports with a round, and what is new comes in.
            control.scan_now();
        }
        match (path, self.options.agents) {
            ("/setup/folders", Some(_)) => Answer::go_to("/setup/computers"),
            _ => Answer::go_to("/"),
        }
    }

    /// What the user says about two songs, videos or pictures. It is stored with the hub's own index, which is not
    /// made again, and in the one that is shown.
    fn answer_songs(&self, ask: &Ask, back: &str) -> Answer {
        let of = page::query_value(&ask.body, "of").unwrap_or_default();
        let same = page::query_value(&ask.body, "same").as_deref() == Some("yes");
        let Some((one, other)) = of.split_once('|') else {
            return message(400, "There are no such songs.");
        };
        let store = &self.options.hub.store;
        let mut places = vec![store.own()];
        places.extend(Some(store.shown()).filter(|shown| *shown != store.own()));
        for db in places {
            if let Err(f) = nasdedup_controller::answer_songs(db, one, other, same) {
                log::error!("an answer could not be stored: {}", f.message);
                return message(500, "Your answer could not be stored. The log says why.");
            }
        }
        lock(&self.console).app.refresh();
        Answer::go_to(back)
    }

    /// Let a computer in, or clear one out.
    fn computers(&self, ask: &Ask, path: &str) -> Answer {
        if self.options.agents.is_none() {
            return message(404, "This program takes in no other computers.");
        }
        let hub = &self.options.hub;
        let of = page::query_value(&ask.body, "of").unwrap_or_default();
        let during_setup = page::query_value(&ask.body, "setup").is_some();
        let decide = |yes| {
            let there = of.parse().is_ok_and(|id| hub.computers.decide(id, yes));
            match there {
                true if during_setup => Answer::go_to("/setup/computers"),
                true => Answer::go_to("/computers"),
                false => message(404, "That computer is not waiting any more."),
            }
        };
        match path {
            "/computers/approve" => return decide(true),
            "/computers/decline" => return decide(false),
            "/computers/see" | "/computers/hide" => {
                let all = path == "/computers/see";
                return match hub.computers.let_see(&of, all) {
                    Ok(true) => Answer::go_to("/computers"),
                    Ok(false) => message(404, "There is no such computer."),
                    Err(e) => {
                        log::error!("the choice could not be stored: {e:#}");
                        message(500, "Your choice could not be stored. The log says why.")
                    }
                };
            }
            "/computers/remove" => {}
            _ => return message(404, "There is no such page."),
        }
        let cleared = hub.computers.remove(&of).and_then(|there| match there {
            true => hub.store.clear(&of),
            false => Ok(()),
        });
        if let Err(e) = cleared {
            log::error!("clearing a computer out failed: {e:#}");
            return message(500, "That did not work. The log says why.");
        }
        lock(&self.console).app.refresh();
        Answer::go_to("/computers")
    }

    fn lists(&self, ask: &Ask) -> Lists {
        let store = &self.options.hub.store;
        Lists::new(store.own(), store.shown(), &self.naming(ask).server)
    }

    /// Put files on a cleanup list or take them off, or make a script of one.
    fn change_lists(&self, ask: &Ask, path: &str) -> Answer {
        let field = |name| page::query_value(&ask.body, name).unwrap_or_default();
        let lists = self.lists(ask);
        let list: i64 = field("of").parse().unwrap_or(0);
        let to = |id: i64| Answer::go_to(&format!("/list?of={id}"));
        let done = match path {
            "/lists/new" => lists.create().map(to),
            "/lists/add" => {
                let console = lock(&self.console);
                let Some(which) = page::named(&field("page")) else {
                    return message(404, "There is no such page.");
                };
                let keys = console.app.offered_on(which);
                let ticked = clean::ticked(&ask.body, keys.keys());
                let all = field("all") == "1";
                let wanted = console.app.wanted(which, (!all).then_some(&ticked[..]));
                drop(console);
                if wanted.is_empty() {
                    return message(
                        400,
                        "Tick something first. If you did, the page is old by now.",
                    );
                }
                clean::add(&lists, wanted).map(to)
            }
            "/lists/copies" => {
                let ticks = page::query_values(&ask.body, "n");
                let which: Vec<usize> = ticks.iter().filter_map(|n| n.parse().ok()).collect();
                let wanted = lock(&self.console).app.wanted_copies(&field("of"), &which);
                if wanted.is_empty() {
                    return message(
                        400,
                        "Tick something first. If you did, the page is old by now.",
                    );
                }
                clean::add(&lists, wanted).map(to)
            }
            "/lists/change" => match field("do").as_str() {
                "rename" if field("name").trim().is_empty() => Ok(to(list)),
                "rename" => lists.rename(list, field("name").trim()).map(|()| to(list)),
                "delete" => lists.remove(list).map(|()| Answer::go_to("/lists")),
                "off" => lists.one(list).and_then(|(_, items)| {
                    let key = |i: &nasdedup_controller::CleanupItem| {
                        format!("{}|{}", i.volume_id, i.path)
                    };
                    let keys: Vec<String> = items.iter().map(key).collect();
                    let ticked = clean::ticked(&ask.body, keys.iter());
                    let place = |k: &String| {
                        let (volume, path) = k.split_once('|')?;
                        Some((volume.to_string(), path.to_string()))
                    };
                    let places: Vec<_> = ticked.iter().filter_map(place).collect();
                    lists.take_off(list, &places).map(|()| to(list))
                }),
                _ => return message(404, "There is no such page."),
            },
            "/lists/script" => {
                let run = field("run");
                let show = || format!("/list?of={list}&run={}", page::encode(&run));
                // The names are of the place that was shown, not of one just chosen.
                let keep = match field("do").as_str() {
                    "make" => lists.call(&run, &clean::names(&ask.body)),
                    _ => return Answer::go_to(&show()),
                };
                keep.and_then(|()| lists.script(list, &run, field("good") == "1"))
                    .map(|s| {
                        Answer::new(200, "application/octet-stream", s.text.clone())
                            .with("Content-Disposition", clean::attachment(&s))
                    })
            }
            _ => return message(404, "There is no such page."),
        };
        done.unwrap_or_else(refused)
    }

    fn show(&self, ask: &Ask, path: &str, query: &str) -> Answer {
        if let Some((control, given)) = &self.options.scans {
            // The setup goes on where it was left.
            if !control.is_set_up() && path != "/setup/folders" {
                return Answer::go_to("/setup/folders");
            }
            if let "/setup/folders" | "/settings/folders" = path {
                return match control.folders() {
                    Ok(all) => {
                        let at = control.schedule(*given).unwrap_or(*given);
                        Answer::page(200, page::folders(&all, at, path))
                    }
                    Err(f) => message(500, &format!("The folders: {}", f.message)),
                };
            }
        }
        let index = self.options.hub.store.shown();
        match path {
            "/file" => return media::file(index, ask, query),
            "/tiny" => return media::tiny(index, query),
            _ => {}
        }
        let mut console = lock(&self.console);
        let scans = self.options.scans.as_ref();
        let rounds = scans.map_or(0, |(c, _)| c.ended());
        console.freshen(rounds, self.options.hub.store.shown(), self.options.version);
        let chosen = page::query_values(query, "m");
        if path == "/sort-out" && !chosen.is_empty() {
            console
                .app
                .sort_out(&chosen, &page::query_values(query, "t"));
        }
        let patience = Instant::now() + FIRST_READ;
        while console.app.loading() && Instant::now() < patience {
            // Others get their turn meanwhile.
            drop(console);
            std::thread::sleep(Duration::from_millis(20));
            console = lock(&self.console);
            console.tick();
        }
        // Others may want them otherwise; the lock is held until the page has its table.
        let naming = self.naming(ask);
        let style = naming.style;
        console.app.name_paths(naming);
        let doing = self.options.scans.as_ref().and_then(|(c, _)| {
            let waiting = || c.waiting().then(|| "about to begin".to_string());
            c.running().map(|r| r.doing).or_else(waiting)
        });
        let frame = page::Frame {
            url: &ask.url,
            style,
            version: self.options.version,
            trouble: console.trouble.clone(),
            scanning: doing.or_else(|| console.app.scanning().map(|f| format!("scanning {f}"))),
            loading: console.app.loading(),
            scans: self.options.scans.is_some(),
            agents: self.options.agents.is_some(),
            waiting: self.options.hub.computers.waiting().len(),
        };
        if path == "/" {
            return Answer::page(200, page::home(&frame, &console.app.hub_overview()));
        }
        if path == "/figures" {
            return Answer::page(200, page::overview(&frame, &console.app.overview()));
        }
        if path == "/search" {
            let asked = page::query_value(query, "q").unwrap_or_default();
            let inside = page::query_value(query, "inside").is_some();
            // Reading every name takes a while: others go first meanwhile.
            drop(console);
            let found = match asked.trim() {
                "" => Ok(None),
                text => nasdedup_controller::search(index, text, inside, HITS).map(Some),
            };
            return match found {
                Ok(found) => {
                    let console = lock(&self.console);
                    let said = found.as_ref().map(|f| console.app.found_words(f));
                    let table = console.app.search_table(&found.unwrap_or_default());
                    drop(console);
                    let page = page::search(&frame, &asked, inside, said.as_deref(), &table);
                    Answer::page(200, page)
                }
                Err(f) => refused(f),
            };
        }
        if path == "/one-disk.csv" {
            return match console.app.only_csv(CSV_ROWS) {
                Ok(text) => Answer::new(200, "text/csv; charset=utf-8", text).with(
                    "Content-Disposition",
                    "attachment; filename=\"on-one-disk-only.csv\"".into(),
                ),
                Err(f) => refused(f),
            };
        }
        if path == "/lists" {
            drop(console);
            return match self.lists(ask).all() {
                Ok(all) => Answer::page(200, clean::lists(&frame, &all)),
                Err(f) => refused(f),
            };
        }
        if path == "/list" {
            let of = page::query_value(query, "of").and_then(|v| v.parse().ok());
            let run = page::query_value(query, "run").unwrap_or_default();
            let lists = self.lists(ask);
            let found = lists.one(of.unwrap_or(0)).and_then(|(list, items)| {
                let script = lists.outlook(&items, &run)?;
                let table = console.app.cleanup_table(&items);
                Ok(clean::list(&frame, &list, &items, &table, &script))
            });
            return found.map_or_else(refused, |page| Answer::page(200, page));
        }
        if path == "/beside" || path == "/play" {
            let key = page::query_value(query, "of").unwrap_or_default();
            let which = page::query_value(query, "page").and_then(|p| page::named(&p));
            let found = which.and_then(|w| Some((w, console.app.beside(w, &key)?)));
            drop(console);
            let Some((which, b)) = found else {
                return message(404, "This is not in the index any more.");
            };
            if path == "/play" {
                let (v, p) = ["v", "p"].map(|n| page::query_value(query, n)).into();
                let mut all = b.files.iter();
                let file =
                    all.find(|f| Some(&f.volume_id) == v.as_ref() && Some(&f.path) == p.as_ref());
                return match file {
                    Some(f) => media::playlist(&f.shown),
                    None => message(404, "This is not in the index any more."),
                };
            }
            return Answer::page(200, media::beside(&frame, index, which, &key, &b));
        }
        if path == "/between" {
            let table = console.app.hub_between();
            let about = "Each of these is on two computers or more, and not on the NAS.";
            let title = "On two computers, but not on the NAS";
            return Answer::page(200, page::review(&frame, title, about, &table));
        }
        if path == "/review" {
            let of = page::query_value(query, "of").unwrap_or_default();
            let group = page::query_value(query, "group").and_then(|g| page::group_named(&g));
            let found = group.and_then(|g| console.app.hub_review(&of, g));
            return match found {
                Some((title, about, table)) => {
                    Answer::page(200, page::review(&frame, &title, &about, &table))
                }
                None => message(404, "There is no such page."),
            };
        }
        if let (Some((control, given)), true) = (&self.options.scans, path == "/settings") {
            drop(console);
            return Answer::page(200, page::settings(&frame, control, *given));
        }
        if let (Some(port), true) = (
            self.options.agents,
            path == "/computers" || path == "/setup/computers",
        ) {
            let known = console.app.computers().to_vec();
            drop(console);
            let computers = &self.options.hub.computers;
            let reached = ask.header("Host").map_or("nas", host_name);
            let name = self.options.nas_name.as_deref().unwrap_or(reached);
            let address = match port {
                nasdedup_link::PORT => name.to_string(),
                port => format!("{name}:{port}"),
            };
            return match computers.all() {
                Ok(all) => {
                    let waiting = computers.waiting();
                    Answer::page(
                        200,
                        if path == "/computers" {
                            page::computers(&frame, &all, &known, &waiting, &address)
                        } else {
                            page::first_computers(&all, &waiting, &address)
                        },
                    )
                }
                Err(e) => {
                    log::error!("the computers could not be read: {e:#}");
                    message(
                        500,
                        "The list of computers could not be read. The log says why.",
                    )
                }
            };
        }
        if path == "/duplicates/places" {
            let key = page::query_value(query, "of").unwrap_or_default();
            let places = console.app.places(&key);
            let status = if places.is_empty() { 404 } else { 200 };
            return Answer::page(status, page::places(&frame, &key, &places));
        }
        let Some(which) = path.strip_prefix('/').and_then(page::named) else {
            return message(404, "There is no such page.");
        };
        let number = page::query_value(query, "sort").and_then(|v| v.parse().ok());
        let sort = number.map(|column| Sort {
            column,
            descending: page::query_value(query, "down").is_some(),
        });
        let view = console.app.view_of(which, sort);
        let offered = console.app.offered();
        // Drawing a long table is slow enough to let others go first.
        drop(console);
        Answer::page(200, page::table(&frame, &view, &offered))
    }
}

/// What went wrong, in the user's words when it is theirs to mend.
fn refused(f: Failure) -> Answer {
    match f.kind {
        FailureKind::NotFound => message(404, &f.message),
        FailureKind::BadRequest => message(400, &f.message),
        _ => {
            log::error!("a cleanup list: {}", f.message);
            message(500, "That did not work. The log says why.")
        }
    }
}

/// Remember the choice in the browser, and go back to where it was made.
fn choose_paths(ask: &Ask) -> Answer {
    let style = page::query_value(&ask.body, "style").and_then(|s| style_named(&s));
    let back = page::query_value(&ask.body, "back").unwrap_or_default();
    // A place of ours only: two slashes would begin another site's address.
    let plain = back.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    let ours = back.starts_with('/') && !back.starts_with("//") && plain;
    let answer = Answer::go_to(if ours { &back } else { "/" });
    let Some(style) = style else {
        return answer;
    };
    let value = format!(
        "{PATHS_COOKIE}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
        style.id()
    );
    answer.with("Set-Cookie", value)
}
