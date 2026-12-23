//! The web console from outside, over a socket (docs/PLAN.md, milestone 7): served by the hub,
//! login required, read-only.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

fn hub(tmp: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nasdedup-hub"));
    c.env("NASDEDUP_DB", tmp.join("data/nas-agent.db"));
    c.env("NASDEDUP_HUB_DB", tmp.join("data/hub.db"));
    c.env_remove("NASDEDUP_ACCOUNTS");
    c
}

struct Web {
    child: Child,
    address: String,
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Web {
    fn start(tmp: &Path) -> Web {
        let mut child = hub(tmp)
            .args(["web", "--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut said = BufReader::new(child.stdout.take().unwrap());
        said.read_line(&mut line).unwrap();
        let address = line.trim().rsplit('/').next().unwrap().to_string();
        Web { child, address }
    }

    /// The whole answer to one request, headers and all.
    fn ask(&self, what: &str, headers: &[&str], body: &str) -> String {
        let mut s = TcpStream::connect(&self.address).unwrap();
        let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        write!(
            s,
            "{what} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.address,
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }
}

fn status(answer: &str) -> &str {
    answer.split(' ').nth(1).unwrap()
}

fn set_password(tmp: &Path, password: &str) {
    let mut child = hub(tmp)
        .args(["reset-password", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(password.as_bytes()).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
}

const PAGES: [&str; 11] = [
    "/",
    "/volumes",
    "/space",
    "/usage",
    "/folders",
    "/duplicates",
    "/duplicates/places?of=x",
    "/reference",
    "/unpacked",
    "/scans",
    "/problems",
];

#[test]
fn the_console_shows_nothing_until_one_signs_in_and_then_every_page() {
    let tmp = tempfile::tempdir().unwrap();
    let web = Web::start(tmp.path());
    // Before there is an account it says how to make one.
    assert!(web
        .ask("GET /login", &[], "")
        .contains("nasdedup-hub reset-password"));
    for page in PAGES {
        let answer = web.ask(&format!("GET {page}"), &[], "");
        assert_eq!(status(&answer), "303", "{page}: {answer}");
        assert!(answer.contains("Location: /login"), "{answer}");
    }
    set_password(tmp.path(), "correct horse\n");
    let wrong = web.ask("POST /login", &[], "user=admin&password=wrong");
    assert_eq!(status(&wrong), "401");
    assert!(!wrong.contains("Set-Cookie"));
    // A form on another site cannot sign anyone in.
    let form = "user=admin&password=correct+horse";
    let ours = format!("Origin: http://{}", web.address);
    let proxied = "X-Forwarded-Host: nas.example";
    for (headers, expected) in [
        (vec!["Origin: http://evil.example"], "403"),
        (vec!["Origin: null"], "403"),
        (vec![&ours, "Sec-Fetch-Site: cross-site"], "403"),
        (vec![&ours], "303"),
        (vec!["Origin: null", "Sec-Fetch-Site: same-origin"], "303"),
        (vec!["Origin: https://nas.example", proxied], "303"),
    ] {
        let answer = web.ask("POST /login", &headers, form);
        assert_eq!(status(&answer), expected, "{headers:?}");
    }

    let right = web.ask("POST /login", &[], form);
    assert_eq!(status(&right), "303", "{right}");
    let set = right.lines().find_map(|l| l.strip_prefix("Set-Cookie: "));
    let set = set.unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
    let cookie = format!("Cookie: {}", set.split(';').next().unwrap());

    // Two copies, one with a name that would be markup if it were let.
    for share in ["A", "B"] {
        let folder = tmp.path().join("shares").join(share);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("R&D &lt;i&gt;.bin"), vec![7u8; 1 << 20]).unwrap();
        fs::write(folder.join("own.txt"), share).unwrap();
    }
    let mut round = hub(tmp.path())
        .arg("serve")
        .arg("--shares")
        .arg(tmp.path().join("shares"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let said = BufReader::new(round.stdout.take().unwrap()).lines();
    for line in said {
        if line.unwrap().contains("the next round starts") {
            break;
        }
    }
    round.kill().unwrap();
    round.wait().unwrap();

    let web = Web::start(tmp.path());
    // Sessions are kept in memory, so the one of the other process is unknown here.
    let old = web.ask("GET /", &[&cookie], "");
    assert_eq!(status(&old), "303");
    let right = web.ask("POST /login", &[], form);
    let set = right.lines().find_map(|l| l.strip_prefix("Set-Cookie: "));
    let cookie = format!("Cookie: {}", set.unwrap().split(';').next().unwrap());
    for page in PAGES {
        let answer = web.ask(&format!("GET {page}"), &[&cookie], "");
        let expected = if page.contains('?') { "404" } else { "200" };
        assert_eq!(status(&answer), expected, "{page}");
        assert!(answer.contains("default-src 'none'"));
        assert!(!answer.contains("<script"));
    }
    let copies = web.ask("GET /duplicates?sort=1&down=1", &[&cookie], "");
    assert!(copies.contains("R&amp;D &amp;lt;i&amp;gt;.bin"), "{copies}");
    let at = copies.find("/duplicates/places?of=").unwrap();
    let link = copies[at..].split('"').next().unwrap();
    let places = web.ask(&format!("GET {link}"), &[&cookie], "");
    assert_eq!(status(&places), "200", "{places}");
    assert_eq!(places.matches("class=\"path\"").count(), 2);

    // How paths are written is remembered by the browser, and leads back to our own pages only.
    for (back, to) in [
        ("%2Fscans%3Fsort%3D1", "/scans?sort=1"),
        ("%2F%2Fevil.example", "/"),
        ("https%3A%2F%2Fevil.example", "/"),
    ] {
        let form = format!("style=windows&back={back}");
        let chosen = web.ask("POST /paths", &[&cookie], &form);
        assert!(chosen.contains(&format!("Location: {to}\r\n")), "{chosen}");
        assert!(chosen.contains("nasdedup-paths=windows;"));
    }
    let both = format!("{cookie}; nasdedup-paths=windows");
    let copies = web.ask("GET /duplicates", &[&both], "");
    assert!(copies.contains("value=\"windows\" selected"), "{copies}");
    assert_eq!(status(&web.ask("POST /paths", &[], "style=mac")), "404");

    // Nothing takes an order, and signing out ends it.
    assert_eq!(status(&web.ask("POST /scans", &[&cookie], "")), "404");
    assert_eq!(status(&web.ask("DELETE /scans", &[&cookie], "")), "405");
    assert_eq!(status(&web.ask("POST /logout", &[&cookie], "")), "303");
    assert_eq!(status(&web.ask("GET /", &[&cookie], "")), "303");
}

#[test]
fn a_made_up_password_is_printed_once_and_a_short_one_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let out = hub(tmp.path())
        .args(["reset-password", "dani"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let password = text.lines().find_map(|l| l.strip_prefix("password: "));
    assert_eq!(password.unwrap().len(), 19, "{text}");
    let kept = fs::read_to_string(tmp.path().join("data/accounts.json")).unwrap();
    assert!(kept.contains("dani") && !kept.contains(password.unwrap()));

    let mut child = hub(tmp.path())
        .args(["reset-password", "--stdin"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"short").unwrap();
    assert!(!child.wait().unwrap().success());
}
