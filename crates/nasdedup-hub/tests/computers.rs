//! Another computer and the hub, over a real connection (docs/PLAN.md, milestone 5): "Hub and agent
//! run together on one development machine against localhost, with no container."

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Program, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nasdedup_controller::app::{AppAction, AppController, Command, Page};
use nasdedup_controller::link::{
    Approval, LinkAction, LinkController, LinkEffect, SyncReport, Watched,
};
use nasdedup_controller::scan::{RulesChoice, ScanAction, ScanController, ScanEffect, ScanRequest};
use nasdedup_controller::{Controller, NoNotify, SyncMarks, Verify};

fn command(tmp: &Path) -> Program {
    let mut c = Program::new(env!("CARGO_BIN_EXE_nasdedup-hub"));
    c.env("NASDEDUP_DB", tmp.join("data/nas-agent.db"));
    c.env_remove("NASDEDUP_NAS_NAME");
    c.env("NASDEDUP_ANSWER_MS", "2000");
    c
}

fn printed(command: &mut Program) -> String {
    let out = command.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

struct Hub {
    child: Child,
    agents: String,
    web: String,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Hub {
    fn start(tmp: &Path) -> Hub {
        let mut child = command(tmp)
            .args(["serve", "--agents", "127.0.0.1:0", "--web", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut next = |mark: char| {
            let line = lines.next().unwrap().unwrap();
            line.rsplit(mark).next().unwrap().to_string()
        };
        let agents = format!("127.0.0.1:{}", next(' '));
        let web = next('/');
        Hub { child, agents, web }
    }

    fn page(&self, what: &str, cookie: &str, body: &str) -> String {
        let mut s = TcpStream::connect(&self.web).unwrap();
        let host = &self.web;
        let len = body.len();
        write!(
            s,
            "{what} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {len}\r\n\
             Cookie: {cookie}\r\n\r\n{body}"
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }
}

fn wait<C: Controller>(controller: &mut C, action: C::Action) -> C::Effect {
    let mut effects = controller.apply(action);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(effect) = effects.pop() {
            return effect;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        effects = controller.tick();
    }
}

fn scan(folder: PathBuf, db: PathBuf) {
    let request = ScanRequest {
        path: folder,
        db,
        rules: RulesChoice::Level(2),
        exclude: Vec::new(),
        own_folders: Vec::new(),
        marks: SyncMarks::Label,
        verify: Verify::None,
        threads: 1,
        full_speed: true,
        quick: false,
        // Each stands for a disk of its own.
        volume_id: Some("test:pc".into()),
        agent_version: "test".into(),
    };
    let mut scans = ScanController::new(Arc::new(NoNotify));
    let done = wait(&mut scans, ScanAction::Start(Box::new(request)));
    assert!(matches!(done, ScanEffect::Finished(_)), "{done:?}");
}

fn link(db: &Path, action: LinkAction) -> LinkEffect {
    let mut link = LinkController::new(Arc::new(NoNotify), db.to_path_buf(), "test");
    wait(&mut link, action)
}

fn sync(db: &Path) -> Result<SyncReport, String> {
    match link(
        db,
        LinkAction::Sync {
            compare: true,
            confirm: Vec::new(),
            wait: false,
        },
    ) {
        LinkEffect::Synced(report) => Ok(report),
        LinkEffect::Failed(f) => Err(f.message),
        other => panic!("{other:?}"),
    }
}

/// Ask to be let in, and do `then` with what the user is told, before the answer comes.
fn pair(db: &Path, address: &str, then: impl FnOnce(&Approval)) -> LinkEffect {
    let mut link = LinkController::new(Arc::new(NoNotify), db.to_path_buf(), "test");
    let address = address.to_string();
    let mut then = Some(then);
    let mut effects = link.apply(LinkAction::Pair { address });
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        for effect in effects {
            match effect {
                LinkEffect::Approve(a) => then.take().expect("told once")(&a),
                last => return last,
            }
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        effects = link.tick();
    }
}

#[test]
fn a_computer_is_let_in_sends_its_index_and_is_cleared_out_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (files, db) = (tmp.path().join("pc"), tmp.path().join("agent/agent.db"));
    fs::create_dir_all(files.join("Photos")).unwrap();
    fs::write(files.join("Photos/holiday.jpg"), b"a photo").unwrap();
    scan(files.clone(), db.clone());
    let hub = Hub::start(tmp.path());
    assert!(sync(&db).unwrap_err().contains("no hub"));

    let form = "password=only+for+this+test&again=only+for+this+test";
    let answer = hub.page("POST /setup", "", form);
    assert!(answer.contains("Location: /setup/computers"), "{answer}");
    let set = answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: "));
    let cookie = set.unwrap().split(';').next().unwrap();
    // What the page says of the computer that waits, and the answer to it.
    let decide = |verdict: &str, a: &Approval| {
        assert_eq!(a.page, format!("http://{}/computers", hub.web));
        let page = hub.page("GET /computers", cookie, "");
        assert!(page.contains(&a.number), "{} in {page}", a.number);
        assert!(hub.page("GET /", cookie, "").contains("wants to connect"));
        let of = page.split("name=\"of\" value=\"").nth(1).unwrap();
        let of = format!("of={}", of.split('"').next().unwrap());
        // Nobody who is not signed in decides.
        let what = format!("POST /computers/{verdict}");
        let stranger = hub.page(&what, "", &of);
        assert!(!stranger.contains("Location: /computers"), "{stranger}");
        let done = hub.page(&what, cookie, &of);
        assert!(done.contains("Location: /computers"), "{done}");
    };
    let no = pair(&db, &hub.agents, |a| decide("decline", a));
    assert!(
        matches!(&no, LinkEffect::Failed(f) if f.message.contains("declined")),
        "{no:?}"
    );
    assert!(sync(&db).is_err());
    let yes = pair(&db, &hub.agents, |a| decide("approve", a));
    assert!(matches!(yes, LinkEffect::Paired(_)), "{yes:?}");

    // While it is at its indexes it says so at once, and has what was sent.
    let at_it = nasdedup_core::db::WorkLock::take(&tmp.path().join("data/hub.db"));
    let at_it = at_it.unwrap().expect("nobody else is at it");
    let first = sync(&db).unwrap();
    assert!(first.busy && first.more_soon, "{first:?}");
    drop(at_it);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let later = sync(&db).unwrap();
        assert_eq!(later.entries, 0);
        if !later.busy {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(first.entries >= 2, "{first:?}");
    let shown = printed(command(tmp.path()).args(["show", "computers"]));
    assert!(shown.contains("1 files"), "{shown}");
    let page = hub.page("GET /computers", cookie, "");
    assert!(page.contains("Fingerprint"), "{page}");
    let again = sync(&db).unwrap();
    assert_eq!((again.folders, again.entries), (0, 0));
    // It hears of what the hub knows, gets a copy of it, and then only what changed.
    let watch = || match link(&db, LinkAction::Watch(0)) {
        LinkEffect::Watched(w) => w,
        other => panic!("{other:?}"),
    };
    assert_eq!(watch(), Watched::News);
    let copy = || {
        let folder = tmp.path().join("agent/shared");
        let files = fs::read_dir(folder).unwrap().map(|f| f.unwrap().path());
        let dbs: Vec<PathBuf> = files
            .filter(|f| f.extension().is_some_and(|e| e == "db"))
            .collect();
        assert_eq!(dbs.len(), 1);
        dbs[0].clone()
    };
    let there = |word: &str| {
        let found = nasdedup_controller::search(&copy(), word, false, 10).unwrap();
        found.hits.len()
    };
    assert_eq!((there("holiday"), there("new")), (1, 0));
    // With nothing new it waits, until there is.
    let mut waiting = LinkController::new(Arc::new(NoNotify), db.clone(), "test");
    waiting.apply(LinkAction::Watch(0));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(waiting.tick().is_empty());
    fs::write(files.join("Photos/new.jpg"), b"another").unwrap();
    scan(files.clone(), db.clone());
    sync(&db).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let news = loop {
        if let Some(effect) = waiting.tick().pop() {
            break effect;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        matches!(news, LinkEffect::Watched(Watched::News)),
        "{news:?}"
    );
    assert_eq!(there("new"), 1);
    drop(waiting);

    // The app shows the files of all from that copy, and of its own as before.
    let mut app = AppController::new(Arc::new(NoNotify), db.clone(), "test");
    let settle = |app: &mut AppController| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            std::thread::sleep(Duration::from_millis(10));
            app.tick();
            if !app.loading()
                && app
                    .view()
                    .buttons
                    .iter()
                    .any(|b| b.command == Command::Everywhere)
            {
                return;
            }
            assert!(Instant::now() < deadline);
        }
    };
    settle(&mut app);
    app.apply(AppAction::Open(Page::Volumes));
    let shown = |app: &AppController| {
        let button = |b: &nasdedup_controller::app::Button| b.command == Command::Everywhere;
        app.view().buttons.into_iter().find(button).unwrap().ticked
    };
    assert_eq!(shown(&app), Some(false));
    app.apply(AppAction::Command(Command::Everywhere));
    settle(&mut app);
    assert_eq!(shown(&app), Some(true));
    // This computer's own drive is told as its own there too.
    let rows = app.view().table.rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        !format!("{:?}", rows[0].cells[0]).contains(" on "),
        "{rows:?}"
    );
    drop(app);
    // The hub's user may keep it from a computer, which then has none any more.
    let id = page.split("name=\"of\" value=\"").nth(1).unwrap();
    let of = format!("of={}", id.split('"').next().unwrap());
    let done = hub.page("POST /computers/hide", cookie, &of);
    assert!(done.contains("Location: /computers"), "{done}");
    assert_eq!(watch(), Watched::NotForYou);
    assert!(!tmp.path().join("agent/shared").exists());
    hub.page("POST /computers/see", cookie, &of);
    assert_eq!(watch(), Watched::News);

    // A database of its own.
    let own = || fs::read_dir(tmp.path().join("data/computers")).unwrap();
    let is_db = |e: std::io::Result<fs::DirEntry>| {
        let name = e.unwrap().file_name();
        name.to_string_lossy().ends_with(".db")
    };
    assert!(own().any(is_db));

    // Its key is in a file that is nobody else's to read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["agent/hub.json", "data/computers.json"] {
            let mode = fs::metadata(tmp.path().join(file)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600, "{file}");
        }
    }
    let stored = fs::read_to_string(tmp.path().join("data/computers.json")).unwrap();
    let id = stored.split("\"machine_id\": \"").nth(1).unwrap();
    let id = id.split('"').next().unwrap();
    hub.page("POST /computers/remove", cookie, &format!("of={id}"));
    assert_eq!(own().count(), 0, "nothing of it is kept");
    let refused = sync(&db).unwrap_err();
    assert!(refused.contains("pair it again"), "{refused}");
    // Let in again, it sends everything anew.
    let yes = pair(&db, &hub.agents, |a| decide("approve", a));
    assert!(matches!(yes, LinkEffect::Paired(_)), "{yes:?}");
    // And the picture that came since.
    assert_eq!(sync(&db).unwrap().entries, first.entries + 1);
}
