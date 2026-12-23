//! Another computer and the hub, over a real connection (docs/PLAN.md, milestone 5): "Hub and agent
//! run together on one development machine against localhost, with no container."

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nasdedup_controller::link::{LinkAction, LinkController, LinkEffect, SyncReport};
use nasdedup_controller::scan::{RulesChoice, ScanAction, ScanController, ScanEffect, ScanRequest};
use nasdedup_controller::{Controller, NoNotify, Verify};

fn command(tmp: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nasdedup-hub"));
    c.env("NASDEDUP_DB", tmp.join("data/nas-agent.db"));
    c.env_remove("NASDEDUP_NAS_NAME");
    c
}

fn printed(command: &mut Command) -> String {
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
    match link(db, LinkAction::Sync { compare: true }) {
        LinkEffect::Synced(report) => Ok(report),
        LinkEffect::Failed(f) => Err(f.message),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_computer_is_paired_sends_its_index_and_is_shut_out_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (files, db) = (tmp.path().join("pc"), tmp.path().join("agent/agent.db"));
    fs::create_dir_all(files.join("Photos")).unwrap();
    fs::write(files.join("Photos/holiday.jpg"), b"a photo").unwrap();
    scan(files.clone(), db.clone());
    let hub = Hub::start(tmp.path());

    assert!(sync(&db).unwrap_err().contains("no hub"));
    let pair = |code: &str| {
        let (address, code) = (hub.agents.clone(), code.to_string());
        link(&db, LinkAction::Pair { address, code })
    };
    let wrong = pair("AAAA-AAAA-AAAA-AAAA-AAAA");
    assert!(matches!(wrong, LinkEffect::Failed(_)), "{wrong:?}");

    // A code from the web pages, as one would get it.
    let form = "password=only+for+this+test&again=only+for+this+test";
    let answer = hub.page("POST /setup", "", form);
    let cookie = answer
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .unwrap();
    let cookie = cookie.split(';').next().unwrap();
    hub.page("POST /computers/invite", cookie, "");
    let page = hub.page("GET /computers", cookie, "");
    let code = page.split("--code ").nth(1).unwrap();
    let code = code.split('<').next().unwrap();
    let paired = pair(code);
    assert!(matches!(paired, LinkEffect::Paired(_)), "{paired:?}");
    assert!(matches!(pair(code), LinkEffect::Failed(_)), "used twice");

    let first = sync(&db).unwrap();
    assert!(first.entries >= 2, "{first:?}");
    let shown = printed(command(tmp.path()).args(["show", "computers"]));
    assert!(shown.contains("1 files"), "{shown}");
    let page = hub.page("GET /computers", cookie, "");
    assert!(page.contains("Remove"), "{page}");
    let again = sync(&db).unwrap();
    assert_eq!((again.folders, again.entries), (0, 0));

    // Its key is in a file that is nobody else's to read, and in no output.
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
    let refused = sync(&db).unwrap_err();
    assert!(refused.contains("pair it again"), "{refused}");
    let shown = printed(command(tmp.path()).args(["show", "computers"]));
    assert!(shown.contains("No other computer"), "{shown}");
}
