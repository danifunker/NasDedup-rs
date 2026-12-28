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
    c.env_remove("NASDEDUP_NAS_NAME");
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
        Self::run(hub(tmp).args(["web", "--listen", "127.0.0.1:0"]))
    }

    fn run(command: &mut Command) -> Web {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        let mut said = BufReader::new(child.stdout.take().unwrap());
        said.read_line(&mut line).unwrap();
        let address = line.trim().rsplit('/').next().unwrap().to_string();
        // It must be able to go on talking.
        std::thread::spawn(move || said.lines().for_each(drop));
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

/// What a program prints.
fn printed(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The `Cookie` header that an answer sets.
fn cookie_in(answer: &str) -> String {
    let set = answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: "));
    let set = set.unwrap_or_else(|| panic!("{answer}"));
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
    format!("Cookie: {}", set.split(';').next().unwrap())
}

/// The first visit: the cookie of the browser that chose the password.
fn set_up(web: &Web, password: &str) -> String {
    let form = format!("password={password}&again={password}");
    let answer = web.ask("POST /setup", &[], &form);
    assert_eq!(status(&answer), "303", "{answer}");
    cookie_in(&answer)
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

/// A picture of blocks; `level` is how hard it is packed.
fn picture(level: u32) -> Vec<u8> {
    let mut rows = Vec::new();
    for y in 0..200u32 {
        rows.push(0);
        rows.extend((0..240u32).map(|x| ((x / 30 * 7 + y / 25 * 11) * 37 % 251) as u8));
    }
    let mut packed = Vec::new();
    let mut packer = flate2::write::ZlibEncoder::new(&mut packed, flate2::Compression::new(level));
    packer.write_all(&rows).unwrap();
    packer.finish().unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let head = [
        &240u32.to_be_bytes()[..],
        &200u32.to_be_bytes(),
        &[8, 0, 0, 0, 0],
    ]
    .concat();
    for (name, body) in [(b"IHDR", head), (b"IDAT", packed), (b"IEND", Vec::new())] {
        let body = [&name[..], &body].concat();
        out.extend((body.len() as u32 - 4).to_be_bytes());
        out.extend(&body);
        out.extend(crc32fast::hash(&body).to_be_bytes());
    }
    out
}

const PAGES: [&str; 29] = [
    "/",
    "/figures",
    "/review?group=twice",
    "/leave-out",
    "/volumes",
    "/space",
    "/usage",
    "/folders",
    "/duplicates",
    "/duplicates/places?of=x",
    "/reference",
    "/unpacked",
    "/songs",
    "/song-versions",
    "/media-folders",
    "/videos",
    "/video-versions",
    "/photos",
    "/photo-versions",
    "/sort-out",
    "/documents",
    "/cleanup",
    "/one-disk",
    "/damaged",
    "/one-disk.csv",
    "/search",
    "/lists",
    "/scans",
    "/problems",
];

#[test]
fn the_console_shows_nothing_until_one_signs_in_and_then_every_page() {
    let tmp = tempfile::tempdir().unwrap();
    let web = Web::start(tmp.path());
    for page in PAGES.iter().chain(&["/login"]) {
        let answer = web.ask(&format!("GET {page}"), &[], "");
        assert_eq!(status(&answer), "303", "{page}: {answer}");
        assert!(answer.contains("Location: /setup"), "{answer}");
    }
    let first = web.ask("GET /setup", &[], "");
    assert!(first.contains("Choose a password"), "{first}");
    for bad in [
        "password=short&again=short",
        "password=correct+horse&again=correct+house",
        "",
    ] {
        let answer = web.ask("POST /setup", &[], bad);
        assert_eq!(status(&answer), "400", "{answer}");
        assert!(!answer.contains("Set-Cookie"));
    }
    let evil = ["Origin: http://evil.example"];
    let form = "password=correct+horse&again=correct+horse";
    assert_eq!(status(&web.ask("POST /setup", &evil, form)), "403");
    let cookie = set_up(&web, "correct+horse");
    assert_eq!(status(&web.ask("GET /", &[&cookie], "")), "200");
    // Nobody is first any more.
    assert_eq!(status(&web.ask("POST /setup", &[], form)), "403");
    for page in PAGES.iter().chain(&["/setup"]) {
        let answer = web.ask(&format!("GET {page}"), &[], "");
        assert_eq!(status(&answer), "303", "{page}: {answer}");
        assert!(answer.contains("Location: /login"), "{answer}");
    }
    let wrong = web.ask("POST /login", &[], "password=wrong");
    assert_eq!(status(&wrong), "401");
    assert!(!wrong.contains("Set-Cookie"));
    // A form on another site cannot sign anyone in.
    let form = "password=correct+horse";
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
    let by_password = cookie_in(&right);

    // Two copies, one with a name that would be markup if it were let.
    for share in ["A", "B"] {
        let folder = tmp.path().join("shares").join(share);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("R&D &lt;i&gt;.bin"), vec![7u8; 1 << 20]).unwrap();
        fs::write(folder.join("own.txt"), share).unwrap();
        fs::write(
            folder.join("saved.png"),
            picture(if share == "A" { 9 } else { 0 }),
        )
        .unwrap();
    }
    let mut round = hub(tmp.path())
        .arg("serve")
        .arg("--shares")
        .arg(tmp.path().join("shares"))
        .arg("--compare")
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
    // A session outlives a restart, until its password changes.
    assert_eq!(status(&web.ask("GET /", &[&by_password], "")), "200");
    set_password(tmp.path(), "battery staple");
    assert_eq!(status(&web.ask("GET /", &[&by_password], "")), "303");
    let form = "password=battery+staple";
    let cookie = cookie_in(&web.ask("POST /login", &[], form));
    for page in PAGES {
        let answer = web.ask(&format!("GET {page}"), &[&cookie], "");
        let expected = if page.contains('?') { "404" } else { "200" };
        if page.ends_with(".csv") {
            assert_eq!(status(&answer), expected, "{page}");
            continue;
        }
        assert_eq!(status(&answer), expected, "{page}");
        assert!(answer.contains("default-src 'none'"));
        assert!(!answer.contains("<script"));
    }
    // The icon is there before anybody signs in, as the sign-in page has it too.
    for (icon, kind) in [("/favicon.ico", "image/x-icon"), ("/icon.png", "image/png")] {
        let mut s = TcpStream::connect(&web.address).unwrap();
        write!(
            s,
            "GET {icon} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let head = String::from_utf8_lossy(&out[..400]);
        assert!(
            head.starts_with("HTTP/1.1 200") && head.contains(kind),
            "{head}"
        );
        assert!(web.ask("GET /login", &[], "").contains(icon));
    }
    // The first page says it in a line, and leads to the files.
    let first = web.ask("GET /", &[&cookie], "");
    assert!(first.contains("More than once on the NAS"), "{first}");
    // The same picture, packed twice.
    assert!(first.contains("href=\"/photos\""), "{first}");
    let at = first
        .find("/review?of=")
        .unwrap_or_else(|| panic!("{first}"));
    let link = first[at..].split('"').next().unwrap().replace("&amp;", "&");
    let files = web.ask(&format!("GET {link}"), &[&cookie], "");
    assert_eq!(status(&files), "200", "{files}");
    assert!(files.contains("R&amp;D &amp;lt;i&amp;gt;.bin"), "{files}");
    let odd = web.ask("GET /review?of=x&group=twice", &[&cookie], "");
    assert_eq!(status(&odd), "404");
    // What is on one disk only is most of a NAS: a page of its own, not a line of the first one.
    assert!(!first.contains("href=\"/one-disk\""), "{first}");

    // The files behind a pair of folders, by type, and with the filters.
    let get = |link: &str| web.ask(&format!("GET {link}"), &[&cookie], "");
    let to_files = files
        .split("href=\"")
        .find(|h| h.starts_with("/review?") && h.contains("in=") && h.contains("show=files"));
    let to_files = to_files.unwrap_or_else(|| panic!("{files}"));
    let to_files = to_files.split('"').next().unwrap().replace("&amp;", "&");
    let listed = get(&to_files);
    assert!(listed.contains("Only what is in"), "{listed}");
    assert_eq!(listed.matches("name=\"n\"").count(), 1, "{listed}");
    let types = get(&format!("{link}&show=types"));
    assert!(
        types.contains("<b>Disk images</b>") && types.contains(".bin"),
        "{types}"
    );
    for (filter, there) in [
        ("q=*.bin", true),
        ("q=zebra", false),
        ("not=*.bin", false),
        ("not=*.jpg,R%26D/", true),
        ("type=videos", false),
        ("least=3", false),
    ] {
        let page = get(&format!("{link}&show=files&{filter}"));
        assert_eq!(status(&page), "200");
        let none = page.contains("No file passes the filters");
        assert_eq!(none, !there, "{filter}: {page}");
    }

    // A list of what is left out: made, chosen above the files, changed, and gone.
    let query = link.split_once('?').unwrap().1;
    let back = query.replace('=', "%3D").replace('&', "%26");
    let post = |path: &str, form: &str| web.ask(&format!("POST {path}"), &[&cookie], form);
    let form = format!("of=0&name=Small+%3Cstuff%3E&patterns=*.bin%0D%0A&back={back}&do=save");
    assert_eq!(status(&web.ask("POST /leave-out", &[], &form)), "404");
    let made = post("/leave-out", &form);
    let there = made
        .split("Location: ")
        .nth(1)
        .unwrap_or_else(|| panic!("{made}"));
    let there = there.split('\r').next().unwrap();
    assert!(there.contains("out=1"), "{there}");
    let page = get(there);
    assert!(
        page.contains("No file passes") && page.contains("Small &lt;stuff&gt;"),
        "{page}"
    );
    let edit = get("/leave-out?of=1");
    assert!(edit.contains("\n*.bin\n</textarea>"), "{edit}");
    assert_eq!(status(&post("/leave-out", "of=1&do=delete")), "303");
    assert!(!get("/leave-out").contains("stuff"));

    // Which of two folders keeps its files, this list's cleanup, and a page that is old.
    let page = get(&format!("{link}&show=folders"));
    let value = |page: &str, name: &str| {
        let at = page
            .split(name)
            .nth(1)
            .unwrap_or_else(|| panic!("{name} in {page}"));
        at.split('"').next().unwrap().to_string()
    };
    let made_at = value(&page, "name=\"made\" value=\"");
    let form = |what: &str, made: &str| format!("at={back}&made={made}&do={what}");
    let keep = value(&page, "name=\"do\" value=\"keep:");
    let keep = format!("keep:{keep}").replace(':', "%3A");
    assert_eq!(status(&post("/review", &form(&keep, "1"))), "400");
    assert_eq!(status(&post("/review", &form(&keep, &made_at))), "303");
    let kept = get(&link);
    assert!(kept.contains("value=\"forget:0\""), "{kept}");
    let answer = post("/review", &form("forget%3A0", &made_at));
    assert_eq!(status(&answer), "303", "{answer}");
    assert!(!get(&link).contains("forget:"));
    let hide = keep.replace("keep", "hide");
    let answer = post("/review", &form(&hide, &made_at));
    assert!(answer.contains("out=1"), "{answer}");
    let hidden = get(&format!("{link}&out=1"));
    assert!(hidden.contains("No file passes"), "{hidden}");
    assert_eq!(status(&post("/leave-out", "of=1&do=delete")), "303");
    let answer = post("/review", &form("all", &made_at));
    assert!(answer.contains("Location: /list?of=1"), "{answer}");
    let list = get("/list?of=1");
    assert!(list.contains("1 on the list, 1 ready"), "{list}");
    let answer = post("/lists/change", "of=1&do=delete");
    assert!(answer.contains("Location: /lists\r\n"), "{answer}");
    let copies = web.ask("GET /duplicates?sort=1&down=1", &[&cookie], "");
    assert!(copies.contains("R&amp;D &amp;lt;i&amp;gt;.bin"), "{copies}");
    let at = copies.find("/duplicates/places?of=").unwrap();
    let link = copies[at..].split('"').next().unwrap();
    let places = web.ask(&format!("GET {link}"), &[&cookie], "");
    assert_eq!(status(&places), "200", "{places}");
    assert_eq!(places.matches("class=\"path\"").count(), 2);

    // Whatever a copy is called, it is found by a word of its name or folder.
    let found = web.ask("GET /search?q=r%26D+bin", &[&cookie], "");
    assert!(found.contains("1 file in 2 places"), "{found}");
    let alone = web.ask("GET /one-disk.csv", &[&cookie], "");
    assert!(alone.contains("own.txt"), "{alone}");

    // The two pictures beside each other, and the files themselves, only for who is signed in.
    let photos = web.ask("GET /photos", &[&cookie], "");
    let part = |page: &str, from: &str| {
        let at = page
            .find(from)
            .unwrap_or_else(|| panic!("{from} in {page}"));
        page[at..].split('"').next().unwrap().replace("&amp;", "&")
    };
    let link = part(&photos, "/beside?page=photos");
    let both = web.ask(&format!("GET {link}"), &[&cookie], "");
    assert_eq!(both.matches("<img src=\"/file?").count(), 2, "{both}");
    let link = part(&both, "/file?v=");
    assert_eq!(status(&web.ask(&format!("GET {link}"), &[], "")), "303");
    let bytes = |headers: &[&str], link: &str| {
        let mut s = TcpStream::connect(&web.address).unwrap();
        let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        write!(
            s,
            "GET {link} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (
            String::from_utf8(out[..end].to_vec()).unwrap(),
            out[end + 4..].to_vec(),
        )
    };
    let (head, body) = bytes(&[&cookie], &link);
    assert!(
        head.contains("image/png") && head.contains("nosniff"),
        "{head}"
    );
    assert!([picture(0), picture(9)].contains(&body), "{head}");
    let (head, piece) = bytes(&[&cookie, "Range: bytes=1-3"], &link);
    assert!(
        head.contains("206") && head.contains("bytes 1-3/"),
        "{head}"
    );
    assert_eq!(piece, b"PNG");
    let (_, small) = bytes(&[&cookie], &link.replace("/file?", "/tiny?"));
    assert_eq!((&small[..2], small.len()), (&b"BM"[..], 3126));
    // Nothing that is not in the index, whatever its path, and nothing a browser would run.
    let volume = link.split('&').next().unwrap();
    for bad in [
        "..%2F..%2Fdata%2Fhub.db",
        "%2Fetc%2Fpasswd.png",
        "own.txt",
        "",
    ] {
        let answer = web.ask(&format!("GET {volume}&p={bad}"), &[&cookie], "");
        assert!(["404", "415"].contains(&status(&answer)), "{bad}: {answer}");
    }

    // One is not needed: it goes on a list, and the list becomes a script for another computer.
    let put = |form: &str| web.ask("POST /lists/add", &[&cookie], form);
    assert_eq!(
        status(&web.ask("POST /lists/add", &[], "page=photos&all=1")),
        "404"
    );
    assert_eq!(status(&put("page=photos")), "400");
    let answer = put("page=photos&all=1");
    assert!(answer.contains("Location: /list?of=1"), "{answer}");
    let list = web.ask("GET /list?of=1", &[&cookie], "");
    assert!(list.contains("1 on the list, 1 ready"), "{list}");
    assert!(list.contains("Another version stays"), "{list}");
    let run = "computer/powershell/another Windows PC";
    let shown = web.ask(
        &format!("GET /list?of=1&run={}", run.replace(' ', "%20")),
        &[&cookie],
        "",
    );
    let root = part(&shown, "name=\"r0\" value=\"");
    assert!(root.is_empty() || !root.contains('<'));
    let root = shown
        .split("name=\"r0\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let form = format!(
        "of=1&run={}&r0={}&p0=M%3A&do=make",
        run.replace(' ', "+"),
        root.replace('&', "%26").replace('|', "%7C")
    );
    let script = web.ask("POST /lists/script", &[&cookie], &form);
    assert!(
        script.contains("attachment; filename=\"Cleanup.ps1\""),
        "{script}"
    );
    assert!(
        script.contains("Path = 'M:\\") && script.contains("What = 'alike'"),
        "{script}"
    );
    // And taken off again, by what the page says of it.
    let tick = list.split("name=\"k\" value=\"").nth(1).unwrap();
    let form = format!("of=1&do=off&k={}", tick.split('"').next().unwrap());
    assert_eq!(
        status(&web.ask("POST /lists/change", &[&cookie], &form)),
        "303"
    );
    let list = web.ask("GET /list?of=1", &[&cookie], "");
    assert!(list.contains("Nothing is on this list"), "{list}");
    // Copies are chosen one by one.
    let key = part(&copies, "/duplicates/places?of=");
    let key = key.split("of=").nth(1).unwrap();
    let answer = web.ask("POST /lists/copies", &[&cookie], &format!("of={key}&n=1"));
    assert_eq!(status(&answer), "303", "{answer}");
    let list = web.ask("GET /list?of=1", &[&cookie], "");
    assert!(list.contains("An identical copy stays"), "{list}");
    let answer = web.ask("POST /lists/change", &[&cookie], "of=1&do=delete");
    assert!(answer.contains("Location: /lists\r\n"), "{answer}");
    assert_eq!(status(&web.ask("GET /list?of=1", &[&cookie], "")), "404");

    // One copy is deleted: a quick refresh takes it off the list, and needs no scan for that.
    let link = part(&get("/"), "/review?of=");
    let listed = get(&format!("{link}&show=files"));
    assert!(listed.contains(">Quick refresh files</button>"), "{listed}");
    let back = value(&listed, "name=\"at\" value=\"").replace("&amp;", "&");
    let back = back.replace('=', "%3D").replace('&', "%26");
    let made_at = value(&listed, "name=\"made\" value=\"");
    let look = |what: &str| {
        let form = format!("at={back}&made={made_at}&do={what}");
        assert_eq!(status(&web.ask("POST /review", &[], &form)), "404");
        let answer = post("/review", &form);
        let there = answer.split("Location: ").nth(1);
        let there = there.unwrap_or_else(|| panic!("{answer}"));
        get(there.split('\r').next().unwrap())
    };
    let page = look("look");
    assert!(page.contains("2 files are still there."), "{page}");
    let one = value(&listed, "value=\"look:").replace('=', "%3D");
    fs::remove_file(tmp.path().join("shares/B/R&D &lt;i&gt;.bin")).unwrap();
    let page = look(&format!("look%3A{one}"));
    assert!(page.contains("1 file is gone and off the list."), "{page}");
    assert!(page.contains("There is nothing here any more"), "{page}");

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

    // This one scans nothing, so nothing takes an order; and signing out ends it.
    assert_eq!(status(&web.ask("GET /settings", &[&cookie], "")), "404");
    assert_eq!(status(&web.ask("POST /scan/start", &[&cookie], "")), "404");
    assert_eq!(status(&web.ask("POST /scans", &[&cookie], "")), "404");
    assert_eq!(status(&web.ask("DELETE /scans", &[&cookie], "")), "405");
    assert_eq!(status(&web.ask("POST /logout", &[&cookie], "")), "303");
    assert_eq!(status(&web.ask("GET /", &[&cookie], "")), "303");
}

// One program scans and shows, and the pages say when it scans.
// M7: whether two songs are the same is the user's to say, once they have signed in.
#[test]
fn an_answer_about_two_songs_is_stored() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("data")).unwrap();
    nasdedup_core::Db::open(&tmp.path().join("data/nas-agent.db")).unwrap();
    let web = Web::start(tmp.path());
    let form = format!("of={}|{}&same=no", "0b".repeat(32), "0a".repeat(32));
    let cookie = set_up(&web, "correct+horse");
    let stranger = web.ask("POST /songs/answer", &[], &form);
    assert_eq!(status(&stranger), "404");
    let answers = || {
        let db = nasdedup_core::Db::open(&tmp.path().join("data/nas-agent.db")).unwrap();
        let sql = "SELECT COUNT(*) FROM song_answers WHERE same = 0 AND one < other";
        db.conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    assert_eq!(answers(), 0);
    let bad = web.ask("POST /songs/answer", &[&cookie], "of=x&same=no");
    assert_eq!(status(&bad), "400");
    let answer = web.ask("POST /songs/answer", &[&cookie], &form);
    assert_eq!(status(&answer), "303", "{answer}");
    assert!(answer.contains("Location: /song-versions"), "{answer}");
    assert_eq!(answers(), 1);
    let sorted = web.ask("GET /sort-out?m=v%7Ca&t=v%7Cb", &[&cookie], "");
    assert_eq!(status(&sorted), "200", "{sorted}");
}

#[test]
fn a_scan_is_started_and_planned_from_the_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let share = tmp.path().join("shares/Media");
    fs::create_dir_all(&share).unwrap();
    for other in ["Old", "Time Machine"] {
        let other = tmp.path().join("shares").join(other);
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("other.txt"), "other").unwrap();
    }
    fs::write(share.join("a.txt"), "a").unwrap();
    let web = Web::run(
        hub(tmp.path())
            .args(["serve", "--web", "127.0.0.1:0", "--shares"])
            .arg(tmp.path().join("shares")),
    );
    for order in ["start", "stop", "schedule"] {
        let answer = web.ask(&format!("POST /scan/{order}"), &[], "when=asked");
        assert_eq!(status(&answer), "404", "nobody is signed in");
    }
    // Nor is anything scanned before somebody has set a password.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(!tmp.path().join("data/nas-agent.db").exists());
    let cookie = set_up(&web, "correct+horse");
    // Nor before the folders are chosen, which is where every page leads until then.
    let page = web.ask("GET /", &[&cookie], "");
    assert!(page.contains("Location: /setup/folders"), "{page}");
    let page = web.ask("GET /setup/folders", &[&cookie], "");
    let ticks: Vec<&str> = page.split("name=\"folder\"").skip(1).collect();
    let ticked = |name: &str| {
        let line = ticks.iter().find(|t| t.contains(&format!("<span>{name}<")));
        line.unwrap_or_else(|| panic!("{name} in {page}"))
            .split("<span>")
            .next()
            .unwrap()
            .contains("checked")
    };
    assert!(ticked("Media") && ticked("Old") && !ticked("Time Machine"));
    std::thread::sleep(std::time::Duration::from_millis(1000));
    assert!(!tmp.path().join("data/nas-agent.db").exists());
    let folder = |name: &str| {
        let line = ticks
            .iter()
            .find(|t| t.contains(&format!("<span>{name}<")))
            .unwrap();
        let path = line
            .split("value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        format!(
            "folder={}",
            path.replace(':', "%3A")
                .replace('/', "%2F")
                .replace(' ', "+")
        )
    };
    let choose = |path: &str, form: &str| web.ask(&format!("POST {path}"), &[&cookie], form);
    assert_eq!(
        status(&choose("/setup/folders", "at=02%3A00")),
        "400",
        "none chosen"
    );
    let form = format!("{}&at=02%3A00", folder("Media"));
    assert_eq!(
        status(&web.ask("POST /setup/folders", &[], &form)),
        "404",
        "a stranger"
    );
    assert!(choose("/setup/folders", &form).contains("Location: /\r\n"));
    // The page, once it says so.
    let wait_for = |what: &str, times: usize| {
        for _ in 0..600 {
            let page = web.ask("GET /settings", &[&cookie], "");
            if page.matches(what).count() >= times {
                return page;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{what}: {}", web.ask("GET /settings", &[&cookie], ""));
    };
    // What a round found is on the pages as soon as it has ended.
    wait_for("the next round starts", 1);
    let page = wait_for("Nothing is running", 1);
    // The log is on disk beside the index, for whoever is signed in, and as detailed as is wanted.
    let name = page.split("href=\"/logs/").nth(1).unwrap();
    let name = name.split('"').next().unwrap();
    assert_eq!(
        status(&web.ask(&format!("GET /logs/{name}"), &[], "")),
        "303"
    );
    let log = web.ask(&format!("GET /logs/{name}"), &[&cookie], "");
    assert!(log.contains(" starts") && log.contains("scanned "), "{log}");
    assert!(log.contains("working out siblings"), "{log}");
    for bad in ["level", "..%2Fnas-agent.db", "../nas-agent.db", ""] {
        let answer = web.ask(&format!("GET /logs/{bad}"), &[&cookie], "");
        assert_eq!(status(&answer), "404", "{bad}");
    }
    assert_eq!(
        status(&web.ask("POST /logs/level", &[&cookie], "level=loud")),
        "400"
    );
    let set = web.ask("POST /logs/level", &[&cookie], "level=DEBUG");
    assert_eq!(status(&set), "303");
    wait_for("value=\"DEBUG\" selected", 1);
    let log = web.ask(&format!("GET /logs/{name}"), &[&cookie], "");
    assert!(log.contains("DEBUG web: GET /settings: 200"), "{log}");
    let scans = web.ask("GET /scans", &[&cookie], "");
    assert_eq!(scans.matches("Finished").count(), 1, "only Media: {scans}");
    assert!(page.contains("Left out: Old, Time Machine"), "{page}");
    assert!(page.contains("Every day at 02:00"), "{page}");

    let order = |path: &str, form: &str| web.ask(&format!("POST {path}"), &[&cookie], form);
    // Every file is read again once a month, unless the user wants it otherwise.
    assert!(page.contains("<option value=\"30\" selected>"), "{page}");
    assert_eq!(status(&order("/scan/recheck", "days=7")), "400");
    assert_eq!(status(&order("/scan/recheck", "days=90")), "303");
    let page = web.ask("GET /settings", &[&cookie], "");
    assert!(page.contains("<option value=\"90\" selected>"), "{page}");
    assert_eq!(
        status(&order("/scan/schedule", "when=daily&at=25%3A00")),
        "400"
    );
    let changed = order("/scan/schedule", "when=daily&at=03%3A15");
    assert!(changed.contains("Location: /settings\r\n"), "{changed}");
    assert!(web
        .ask("GET /settings", &[&cookie], "")
        .contains("Every day at 03:15"));
    order("/scan/schedule", "when=asked&at=03%3A15");
    let page = web.ask("GET /settings", &[&cookie], "");
    assert!(page.contains("Only when you press Check now"), "{page}");

    // What is read overnight is chosen here, and a full check can be asked for.
    assert_eq!(
        status(&order("/scan/overnight", "read=all&until=07%3A00")),
        "400"
    );
    order("/scan/overnight", "read=everything&until=06%3A30");
    let page = web.ask("GET /settings", &[&cookie], "");
    assert!(page.contains("value=\"everything\" checked"), "{page}");
    assert!(page.contains("value=\"06:30\"") && page.contains("Full check"));
    let before = page.matches("1 new, 0 changed").count();
    assert_eq!(before, 1, "{page}");
    fs::write(share.join("b.txt"), "b").unwrap();
    assert_eq!(status(&order("/scan/full", "")), "303");
    wait_for("when it is asked for", 1);
    wait_for("Nothing is running", 1);
    let scans = web.ask("GET /scans", &[&cookie], "");
    assert_eq!(scans.matches("Finished").count(), 2, "{scans}");
    assert!(printed(hub(tmp.path()).arg("sign-out")).contains("signed out: 1"));
    assert_eq!(status(&web.ask("GET /settings", &[&cookie], "")), "303");
}

#[test]
fn a_made_up_password_is_printed_once_and_a_short_one_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let out = hub(tmp.path()).arg("reset-password").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let password = text.lines().find_map(|l| l.strip_prefix("password: "));
    assert_eq!(password.unwrap().len(), 19, "{text}");
    let kept = fs::read_to_string(tmp.path().join("data/accounts.json")).unwrap();
    assert!(!kept.contains(password.unwrap()));

    let mut child = hub(tmp.path())
        .args(["reset-password", "--stdin"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"short").unwrap();
    assert!(!child.wait().unwrap().success());
}
