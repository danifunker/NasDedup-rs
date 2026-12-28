//! The console's pages as HTML. Every piece of text goes through [`escape`]: names come from
//! the scanned disks and may hold anything.

use std::collections::HashMap;
use std::fmt::Write;

use nasdedup_controller::app::{Act, Control as Kind, CopyPlace, Line, Page, View};
use nasdedup_controller::control::{Control, Folder, Overnight};
use nasdedup_controller::service::TimeOfDay;
use nasdedup_controller::table::{format_size, Cell, Locale, Table};
use nasdedup_controller::{local_time_at, Group, PathStyle, SenderRow};

pub const STYLE: &str = include_str!("style.css");

/// The apps' icon: for a browser's tab, and larger for the pages and a phone's home screen.
pub const ICON: &[u8] = include_bytes!("../../../nasdedup-win32/assets/app.ico");
pub const PICTURE: &[u8] = include_bytes!("../../../../assets/icon-256.png");

/// Beside the name, which says it already.
const LOGO: &str = "<img src=\"/icon.png\" alt=\"\" width=\"28\" height=\"28\">";

use super::accounts::SHORTEST;
use super::clean;
use crate::logbook;

/// How often every file is read again, in days, and what that is called.
pub const RECHECK_CHOICES: [(u32, &str); 4] = [
    (30, "Every month"),
    (90, "Every three months"),
    (180, "Every six months"),
    (0, "Never"),
];
use crate::computers::{Computer, Waiting};

/// What is around every page.
pub struct Frame<'a> {
    /// The address of this very page.
    pub url: &'a str,
    pub style: PathStyle,
    pub version: &'a str,
    pub trouble: Option<String>,
    /// What a scan is doing now, whichever program runs it.
    pub scanning: Option<String>,
    /// Whether this console starts scans.
    pub scans: bool,
    /// There is a page for the other computers.
    pub agents: bool,
    /// Computers that ask to be let in.
    pub waiting: usize,
    pub loading: bool,
}

pub struct Plain;

impl Locale for Plain {
    fn count(&self, n: u64) -> String {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, d) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(d);
        }
        out
    }

    fn time(&self, unix: i64) -> String {
        local_time_at(unix).to_string()
    }
}

/// A page's name in its address.
pub fn name(page: Page) -> &'static str {
    match page {
        Page::Volumes => "volumes",
        Page::Space => "space",
        Page::Usage => "usage",
        Page::Folders => "folders",
        Page::Duplicates => "duplicates",
        Page::Reference => "reference",
        Page::Extracted => "unpacked",
        Page::Siblings => "siblings",
        Page::Songs => "songs",
        Page::SongVersions => "song-versions",
        Page::SortOut => "sort-out",
        Page::Videos => "videos",
        Page::VideoVersions => "video-versions",
        Page::Photos => "photos",
        Page::PhotoVersions => "photo-versions",
        Page::MediaFolders => "media-folders",
        Page::Documents => "documents",
        Page::Junk => "cleanup",
        Page::Only => "one-disk",
        Page::Damaged => "damaged",
        Page::Scans => "scans",
        Page::Problems => "problems",
    }
}

/// The page of that name in an address.
pub fn named(wanted: &str) -> Option<Page> {
    Page::ALL.into_iter().find(|p| name(*p) == wanted)
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            // Marks that turn the direction of writing could make a name read as another.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Text that may hold paths: a line may end after a separator, so that names stay whole where
/// there is room, but never inside `\\\\nas\\`, `//nas/` or `smb://nas/`.
pub fn path(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let start = [r"\\", "smb://", "//"]
            .into_iter()
            .find(|s| rest.starts_with(s));
        let is_separator = |c: char| c == '/' || c == '\\';
        let from = start.map_or(0, str::len);
        let end = rest[from..]
            .find(is_separator)
            .map_or(rest.len(), |i| from + i + 1);
        let (piece, after) = rest.split_at(end);
        match start {
            Some(_) => {
                let _ = write!(out, "<span class=\"whole\">{}</span>", escape(piece));
            }
            None => out.push_str(&escape(piece)),
        }
        out.push_str("<wbr>");
        rest = after;
        // Several paths in one cell are listed with "; " between them.
        if let Some(next) = rest
            .find("; ")
            .filter(|i| !rest[..*i].contains(is_separator))
        {
            let (piece, after) = rest.split_at(next + 2);
            out.push_str(&escape(piece));
            rest = after;
        }
    }
    out
}

/// For a value in an address.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&b, after)) = rest.split_first() {
        rest = after;
        let pair = after.get(..2).and_then(|p| std::str::from_utf8(p).ok());
        let byte = pair.and_then(|p| u8::from_str_radix(p, 16).ok());
        match (b, byte) {
            (b'%', Some(byte)) => {
                out.push(byte);
                rest = &after[2..];
            }
            (b'+', _) => out.push(b' '),
            _ => out.push(b),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One value of an address's query, or of a form.
pub fn query_value(query: &str, name: &str) -> Option<String> {
    let mut pairs = query.split('&').filter_map(|p| p.split_once('='));
    pairs.find(|(n, _)| *n == name).map(|(_, v)| decode(v))
}

/// Every value of that name, as tick boxes send them.
pub fn query_values(query: &str, name: &str) -> Vec<String> {
    let pairs = query.split('&').filter_map(|p| p.split_once('='));
    let named = pairs.filter(|(n, _)| *n == name);
    named.map(|(_, v)| decode(v)).collect()
}

/// A group's name in an address.
pub fn group_name(group: Group) -> &'static str {
    match group {
        Group::OnHub => "on-hub",
        Group::Twice => "twice",
        Group::OtherDrive => "other-drive",
        Group::Elsewhere => "elsewhere",
        Group::Only => "only",
    }
}

pub fn group_named(name: &str) -> Option<Group> {
    Group::ALL.into_iter().find(|g| group_name(*g) == name)
}

fn document(title: &str, head: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">{head}\
         <title>{} - NasDedup</title><link rel=\"icon\" href=\"/favicon.ico\" sizes=\"any\">\
         <link rel=\"apple-touch-icon\" href=\"/icon.png\">\
         <link rel=\"stylesheet\" href=\"/style.css\"></head>\
         <body>{body}</body></html>\n",
        escape(title)
    )
}

/// A page with nothing but a sentence.
pub fn message(text: &str) -> String {
    let body = format!(
        "<main class=\"small\"><h1 class=\"logo\">{LOGO}NasDedup</h1><p>{}</p><p><a href=\"/\">To the start</a></p></main>",
        escape(text)
    );
    document("NasDedup", "", &body)
}

fn trouble(why: Option<&str>) -> String {
    why.map_or(String::new(), |why| {
        format!("<p class=\"trouble\" role=\"alert\">{}</p>", escape(why))
    })
}

/// For password managers, which want a name to file the password under.
const NAME: &str = "<input type=\"text\" name=\"user\" value=\"admin\" \
                    autocomplete=\"username\" hidden>";

pub fn sign_in(why: Option<&str>) -> String {
    let body = format!(
        "<main class=\"small\"><h1 class=\"logo\">{LOGO}NasDedup</h1>{}\
         <form method=\"post\" action=\"/login\">{NAME}\
         <label>Password<input name=\"password\" type=\"password\" \
         autocomplete=\"current-password\" required autofocus></label>\
         <button>Sign in</button></form></main>",
        trouble(why)
    );
    document("Sign in", "", &body)
}

/// The first visit.
pub fn set_up(why: Option<&str>) -> String {
    let field = |label: &str, name: &str, more: &str| {
        format!(
            "<label>{label}<input name=\"{name}\" type=\"password\" minlength=\"{SHORTEST}\" \
             autocomplete=\"new-password\" required{more}></label>"
        )
    };
    let body = format!(
        "<main class=\"small\"><h1>Welcome to NasDedup</h1>\
         <p>Choose a password for these pages. Anyone with it can see the names of your \
         files. Browsers stay signed in for months, so you will rarely need it.</p>{}\
         <form method=\"post\" action=\"/setup\">{NAME}{}{}\
         <p class=\"soft\">At least {SHORTEST} characters.</p>\
         <button>Continue</button></form></main>",
        trouble(why),
        field("Password", "password", " autofocus"),
        field("The same again", "again", "")
    );
    document("Setup", "", &body)
}

pub fn framed(f: &Frame<'_>, here: &str, title: &str, content: &str) -> String {
    let link = |place: &str, text: &str| {
        let now = if place == here {
            " aria-current=\"page\""
        } else {
            ""
        };
        format!("<a href=\"/{place}\"{now}>{text}</a>")
    };
    let mut nav = String::new();
    let detailed = here == "figures" || Page::ALL.iter().any(|p| name(*p) == here);
    if detailed {
        nav.push_str("<a href=\"/\">&larr; Overview</a>");
        nav.push_str(&link("figures", "Figures"));
        for page in Page::ALL {
            nav.push_str(&link(name(page), page.title()));
        }
    } else {
        nav.push_str(&link("", "Overview"));
        if f.agents {
            nav.push_str(&link("computers", "Computers"));
        }
        if f.scans {
            nav.push_str(&link("settings", "Settings"));
        }
        nav.push_str(&link("search", "Search"));
        nav.push_str(&link("lists", "Cleanup lists"));
        nav.push_str(&link("figures", "Advanced"));
    }
    let mut notes = String::new();
    if let (Some(doing), true) = (&f.scanning, here != "settings") {
        let _ = write!(
            notes,
            "<p class=\"note\">Working: {}. The figures are not complete until it is done.</p>",
            escape(doing)
        );
    }
    if f.loading {
        notes.push_str("<p class=\"note\">Reading the index. This page loads again by itself.</p>");
    }
    if let Some(why) = &f.trouble {
        let _ = write!(
            notes,
            "<p class=\"trouble\" role=\"alert\">{}</p>",
            escape(why)
        );
    }
    if f.waiting > 0 && here != "computers" {
        notes.push_str(
            "<p class=\"note\">A computer wants to connect. <a href=\"/computers\">Look at it</a></p>",
        );
    }
    // Only while something changes: a table one is reading should stay put.
    let head = match (f.loading, f.scanning.is_some()) {
        (_, true) if here == "settings" => "<meta http-equiv=\"refresh\" content=\"3\">",
        // One comes here to see a computer turn up.
        _ if here == "computers" => "<meta http-equiv=\"refresh\" content=\"5\">",
        (true, _) => "<meta http-equiv=\"refresh\" content=\"3\">",
        (false, true) => "<meta http-equiv=\"refresh\" content=\"30\">",
        (false, false) => "",
    };
    let body = format!(
        "<header><b class=\"logo\">{LOGO}NasDedup</b><nav>{nav}</nav><form method=\"post\" action=\"/logout\">\
         <button>Sign out</button></form></header>\
         <main><h1>{}</h1>{notes}{content}</main><footer>NasDedup {}. Your files are \
         only ever read.</footer>",
        escape(title),
        escape(f.version)
    );
    document(title, head, &body)
}

fn lasted(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

/// What runs, what is planned, and the log. While something runs it loads again by itself, so
/// the form for the schedule is there only when nothing does.
pub fn settings(f: &Frame<'_>, control: &Control, given: TimeOfDay) -> String {
    let mut out = String::new();
    // Counting them can take minutes, for which no page waits.
    let totals = control.totals();
    let button = |action: &str, text: &str| {
        format!(
            "<form class=\"choice\" method=\"post\" action=\"/scan/{action}\">\
             <button>{text}</button></form>"
        )
    };
    let running = control.running();
    if let Some(r) = &running {
        let _ = write!(
            out,
            "<p class=\"note\"><b>{}{}</b><br>{} files, {} read. The round has run for {}.\
             <br><span class=\"soft path\">{}</span></p>",
            escape(&r.doing),
            if r.stopping { ", stopping" } else { "" },
            Plain.count(r.files),
            format_size(r.read_bytes),
            lasted(r.since.elapsed().as_secs()),
            escape(&r.at)
        );
        if !r.stopping {
            out.push_str(&button("stop", "Stop"));
            out.push_str(
                "<p class=\"soft\">Stopping keeps what was done; the next scan goes on from \
                 there.</p>",
            );
        }
    } else if control.waiting() {
        out.push_str("<p class=\"note\">The scan begins in a moment.</p>");
    } else {
        out.push_str("<p>Nothing is running.</p>");
        out.push_str("<div class=\"choice\">");
        out.push_str(&button("start", "Check now"));
        out.push_str(&button("full", "Full check"));
        out.push_str("</div>");
        if let Some((files, bytes)) = totals.map(|t| t.unread) {
            // What a Synology's disks read when nothing else is asked of them, roughly.
            let hours = bytes / (120 << 20) / 3600;
            let _ = write!(
                out,
                "<p class=\"soft\">A full check reads every file from beginning to end, and what is \
                 in archives, day and night until it is done. Reading everything overnight does \
                 the same a few hours at a time. That is still to be done for {} files, {}: about {} at 120 MB a \
                 second.</p>",
                Plain.count(files),
                format_size(bytes),
                match hours {
                    0 => "an hour at most".to_string(),
                    1..48 => format!("{hours} hours"),
                    _ => format!("{} days", hours / 24),
                }
            );
        }
    }
    if let Some(folders) = control.folders().ok().filter(|f| !f.is_empty()) {
        let of = |scanned| {
            let some = folders.iter().filter(|f| f.scanned == scanned);
            some.map(|f| escape(&f.name)).collect::<Vec<_>>().join(", ")
        };
        let _ = write!(out, "<h2>Shared folders</h2><p>Checked: {}</p>", of(true));
        if folders.iter().any(|f| !f.scanned) {
            let _ = write!(out, "<p class=\"soft\">Left out: {}</p>", of(false));
        }
        out.push_str("<p><a href=\"/settings/folders\">Change</a></p>");
    }
    let schedule = control.schedule(given);
    out.push_str("<h2>Schedule</h2><p>");
    match (schedule, control.next_in(given)) {
        (Some(at), Some(left)) => {
            let _ = write!(
                out,
                "Every day at {at}, by the clock of the NAS. The next time is in {}.",
                lasted(left)
            );
        }
        _ => out.push_str("Only when you press Check now."),
    }
    out.push_str("</p>");
    if running.is_none() && !control.waiting() {
        let picked = |yes: bool| if yes { " checked" } else { "" };
        let _ = write!(
            out,
            "<form class=\"choice\" method=\"post\" action=\"/scan/schedule\">\
             <label><input type=\"radio\" name=\"when\" value=\"daily\"{}> Every day at</label>\
             <input type=\"time\" name=\"at\" value=\"{}\" aria-label=\"Time\" required>\
             <label><input type=\"radio\" name=\"when\" value=\"asked\"{}> Only when I ask</label>\
             <button>Save</button></form>",
            picked(schedule.is_some()),
            schedule.unwrap_or(given),
            picked(schedule.is_none())
        );
    }
    if running.is_none() && !control.waiting() {
        let (now, until) = match control.overnight() {
            Some((what, until)) => (Some(what), until.to_string()),
            None => (None, "07:00".to_string()),
        };
        let choice = |what: Overnight, id: &str, text: &str| {
            let on = if now == Some(what) { " checked" } else { "" };
            format!(
                "<label class=\"tick\"><input type=\"radio\" name=\"read\" value=\"{id}\"{on} \
                 required><span>{text}</span></label>"
            )
        };
        let _ = write!(
            out,
            "<h2>Reading overnight</h2><p class=\"soft\">Files are first compared by size and small \
             samples. Reading them from beginning to end makes that certain, and looks into archives, \
             disk images, songs, videos and pictures. It is done after the nightly check, the \
             largest files first, and goes on the next night.{}</p>\
             <form method=\"post\" action=\"/scan/overnight\"><div class=\"ticks\">{}{}{}</div>\
             <div class=\"choice\"><label>Begin no file after <input type=\"time\" name=\"until\" \
             value=\"{until}\" required></label><button>Save</button></div></form>",
            match now {
                None => " Nothing was chosen here yet, so it goes by how the hub was started.",
                Some(_) => "",
            },
            choice(Overnight::Nothing, "nothing", "Do not read files in full"),
            choice(Overnight::Likely, "likely", "Files that look the same as another"),
            choice(
                Overnight::Everything,
                "everything",
                "Those first, then all others, a few hours each night"
            )
        );
    }
    let days = control.recheck();
    out.push_str(
        "<h2>Damaged files</h2><p class=\"soft\">A disk can damage a file without anybody noticing. So \
         a share of all files is read again every night, and compared with what they were when they \
         were first read. It begins after the nightly check, and no file after the time above, or \
         07:00. A damaged file is only reported, with where a good copy is.</p>",
    );
    if totals.is_none() && days > 0 {
        out.push_str("<p class=\"soft\">The files are being counted. Look again in a while.</p>");
    }
    let standing = totals.map(|t| t.standing);
    if let Some(s) = standing.filter(|s| s.files > 0 && days > 0) {
        let _ = write!(
            out,
            "<p>{} of {} files, {} of {}, were read within the last {days} days.</p>",
            Plain.count(s.fresh_files),
            Plain.count(s.files),
            format_size(s.fresh_bytes),
            format_size(s.bytes)
        );
    }
    let unread = totals.map(|t| t.unread).unwrap_or_default();
    if days > 0 && unread.0 > 0 {
        let _ = write!(
            out,
            "<p class=\"soft\">{} more files, {}, were never read from beginning to end, so there is \
             nothing yet to compare them with. A full check or reading everything overnight does \
             that.</p>",
            Plain.count(unread.0),
            format_size(unread.1)
        );
    }
    out.push_str(
        "<form class=\"choice\" method=\"post\" action=\"/scan/recheck\"><label>Read every file \
         again <select name=\"days\">",
    );
    let mut choices = RECHECK_CHOICES.to_vec();
    if !choices.iter().any(|c| c.0 == days) {
        // From the command line.
        choices.push((days, "As the command says"));
    }
    for (n, text) in choices {
        let now = if n == days { " selected" } else { "" };
        let _ = write!(out, "<option value=\"{n}\"{now}>{text}</option>");
    }
    out.push_str("</select></label><button>Save</button></form>");

    out.push_str("<h2 id=\"log\">Log</h2>");
    if let Some(book) = logbook::book() {
        logs(&mut out, book);
    }
    let lines = control.lines();
    if lines.is_empty() {
        out.push_str("<p>Nothing was logged yet.</p>");
    } else {
        out.push_str("<div class=\"wide\"><table>");
        for line in lines {
            let bad = if line.text.starts_with("Warning") {
                " trouble"
            } else {
                ""
            };
            let _ = write!(
                out,
                "<tr><td class=\"t\">{}</td><td class=\"path{bad}\">{}</td></tr>",
                line.at,
                escape(&line.text)
            );
        }
        out.push_str("</table></div>");
    }
    framed(f, "settings", "Settings", &out)
}

/// How much is logged, and the logs on disk.
fn logs(out: &mut String, book: &logbook::Logbook) {
    out.push_str(
        "<form class=\"choice\" method=\"post\" action=\"/logs/level\"><label>How much to log \
         <select name=\"level\">",
    );
    for (level, text) in logbook::LEVELS {
        let now = if level == book.level() {
            " selected"
        } else {
            ""
        };
        let _ = write!(out, "<option value=\"{level}\"{now}>{text}</option>");
    }
    let _ = write!(
        out,
        "</select></label><button>Save</button></form>\
         <p class=\"soft\">The logs of the last {} days are kept, also when the container is \
         replaced. They name your folders and files, so look through one before you send it to \
         somebody.</p><p class=\"choice\">",
        logbook::DAYS
    );
    for (name, size) in book.files() {
        let _ = write!(
            out,
            "<a href=\"/logs/{name}\">{name}</a> <small>{}</small>",
            format_size(size)
        );
    }
    out.push_str("</p>");
}

/// The computers that wait, each with its number and what to do. `more` goes into the forms.
fn waiting_list(waiting: &[Waiting], more: &str) -> String {
    let mut out = String::new();
    for w in waiting {
        let button = |action: &str, text: &str| {
            format!(
                "<form method=\"post\" action=\"/computers/{action}\">{more}\
                 <input type=\"hidden\" name=\"of\" value=\"{}\"><button>{text}</button></form>",
                w.id
            )
        };
        let _ = write!(
            out,
            "<div class=\"note\"><p><b>{}</b> at {} wants to connect.</p>\
             <p>Its number is <b class=\"big\">{}</b></p>\
             <p class=\"soft\">Approve it only if it shows the same number.</p>\
             <div class=\"choice\">{}{}</div></div>",
            escape(&w.name),
            escape(&w.from),
            escape(&w.number),
            button("approve", "Approve"),
            button("decline", "Decline")
        );
    }
    out
}

/// How a computer is added.
fn how_to_add(address: &str) -> String {
    format!(
        "<p>Install NasDedup on it, say that you have a NAS, and enter <code>{0}</code>. \
         It then turns up here.</p><p class=\"soft\">Without the app: \
         <code>nasdedup hub pair {0}</code></p>",
        escape(address)
    )
}

/// The setup's second step, and later the same from the settings.
pub fn folders(all: &[Folder], at: TimeOfDay, action: &str) -> String {
    let mut lines = String::new();
    for f in all {
        let (state, note) = match (f.closed, f.scanned) {
            (true, _) => (
                " disabled",
                " <small>Left out where the hub is started</small>",
            ),
            (false, true) => (" checked", ""),
            (false, false) => ("", ""),
        };
        let _ = write!(
            lines,
            "<label class=\"tick\"><input type=\"checkbox\" name=\"folder\" value=\"{}\"{state}>\
             <span>{}{note}</span></label>",
            escape(&f.path),
            escape(&f.name)
        );
    }
    let first = action == "/setup/folders";
    let label = if first { "Start" } else { "Save" };
    let back = match first {
        true => "",
        false => "<p><a href=\"/settings\">Back</a></p>",
    };
    let time = match first {
        true => format!(
            "<label>Check every night at<input type=\"time\" name=\"at\" value=\"{at}\" required>\
             </label>"
        ),
        false => String::new(),
    };
    let body = format!(
        "<main class=\"small\"><h1>Which shared folders should it check?</h1>\
         <p>Files are only read, never changed. Backups are left out unless you tick them. Folders \
         you add later are checked too.</p>\
         <form method=\"post\" action=\"{action}\"><div class=\"ticks\">{lines}</div>{time}\
         <button>{label}</button></form>{back}</main>"
    );
    document("Folders", "", &body)
}

/// The setup's last step.
pub fn first_computers(all: &[Computer], waiting: &[Waiting], address: &str) -> String {
    let more = "<input type=\"hidden\" name=\"setup\" value=\"1\">";
    let mut there = String::new();
    for c in all {
        let _ = write!(there, "<p>{} is connected.</p>", escape(&c.name));
    }
    let done = if all.is_empty() {
        "Skip for now"
    } else {
        "Done"
    };
    let body = format!(
        "<main class=\"small\"><h1>Add your computers</h1>{}{there}{}\
         <p><a class=\"button\" href=\"/\">{done}</a></p></main>",
        waiting_list(waiting, more),
        how_to_add(address)
    );
    let head = "<meta http-equiv=\"refresh\" content=\"5\">";
    document("Your computers", head, &body)
}

/// The first page: where the copies are, in a few lines.
pub fn home(f: &Frame<'_>, lines: &[Line]) -> String {
    if lines.is_empty() {
        let text = match (f.loading, &f.scanning) {
            (true, _) => "",
            (_, Some(_)) => "<p>What is found will be here once this check is far enough.</p>",
            _ => "<p>Nothing was checked yet. What is found will be here.</p>",
        };
        return framed(f, "", "Overview", text);
    }
    let mut out = String::from("<div class=\"lines\">");
    for l in lines {
        let to = match &l.act {
            Some(Act::Review(of, group)) => {
                format!("/review?of={}&amp;group={}", encode(of), group_name(*group))
            }
            Some(Act::Between) => "/review?group=elsewhere".into(),
            Some(Act::See(page)) => format!("/{}", name(*page)),
            Some(Act::Computers) if f.agents => "/computers".into(),
            _ => String::new(),
        };
        let button = match &l.control {
            Kind::Button(label) if !to.is_empty() => {
                format!("<a class=\"button\" href=\"{to}\">{label}</a>")
            }
            _ => String::new(),
        };
        let _ = write!(
            out,
            "<div><span><b>{}</b><small>{}</small></span><span class=\"n\">{}</span>{button}</div>",
            escape(&l.title),
            escape(&l.detail),
            escape(&l.amount)
        );
    }
    out.push_str(
        "</div><p class=\"soft\">Sizes are what the extra copies take on disk. Freeing them may give \
         less where files share space. Nothing is ever deleted from here: a cleanup list \
         becomes a script that you run yourself.</p>",
    );
    framed(f, "", "Overview", &out)
}

/// A table one only reads.
fn plain_table(table: &Table) -> String {
    let mut out = String::new();
    out.push_str("<div class=\"wide\"><table><thead><tr>");
    for c in &table.columns {
        let class = if c.right { " class=\"n\"" } else { "" };
        let _ = write!(out, "<th{class}>{}</th>", escape(c.title));
    }
    out.push_str("</tr></thead><tbody>");
    for row in &table.rows {
        out.push_str("<tr>");
        for (cell, column) in row.cells.iter().zip(&table.columns) {
            let text = cell.text(&Plain);
            let _ = match (column.right, text.len() > 24) {
                (true, _) => write!(out, "<td class=\"n\">{}</td>", escape(&text)),
                (_, true) => write!(out, "<td class=\"path\">{}</td>", path(&text)),
                _ => write!(out, "<td>{}</td>", escape(&text)),
            };
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div>");
    out
}

/// Every copy of something, found by its name.
pub fn search(
    f: &Frame<'_>,
    asked: &str,
    inside: bool,
    said: Option<&str>,
    table: &Table,
) -> String {
    let mut out = format!(
        "<p class=\"soft\">Finds every copy of something on every computer, whatever the other copies \
         are called.</p><form class=\"choice\" method=\"get\" action=\"/search\">\
         <label>Words of its name or folder <input type=\"search\" name=\"q\" value=\"{}\" required \
         autofocus></label><label class=\"tick\"><input type=\"checkbox\" name=\"inside\" value=\"1\"{}>\
         Inside archives and disk images too</label><button>Search</button></form>",
        escape(asked),
        if inside { " checked" } else { "" }
    );
    if let Some(said) = said {
        let _ = write!(out, "<p>{}</p>", escape(said));
    }
    if !table.rows.is_empty() {
        out.push_str(&path_choice(f));
        out.push_str(&plain_table(table));
    }
    framed(f, "search", "Search", &out)
}

/// The computers that send their index, those that ask to, and how to add one.
pub fn computers(
    f: &Frame<'_>,
    all: &[Computer],
    known: &[SenderRow],
    waiting: &[Waiting],
    address: &str,
) -> String {
    let mut out = String::from(
        "<p class=\"soft\">Each scans its own files and sends what it found: names, sizes, dates \
         and checksums, never what is in a file. Copies on two computers are then found here. In \
         return each keeps a copy of the index of all of them, unless you turn that off, so that it \
         can show the duplicates of the NAS too.</p>",
    );
    let button = |action: &str, of: &str, text: &str| {
        format!(
            "<form class=\"choice\" method=\"post\" action=\"/computers/{action}\">\
             <input type=\"hidden\" name=\"of\" value=\"{}\"><button>{text}</button></form>",
            escape(of)
        )
    };
    out.push_str(&waiting_list(waiting, ""));
    if all.is_empty() {
        out.push_str("<p>No other computer sends its index here yet.</p>");
    } else {
        out.push_str(
            "<div class=\"wide\"><table><thead><tr><th>Computer</th><th class=\"n\">Files</th>\
             <th class=\"n\">Size</th><th>Last synced</th><th>Added</th><th>Fingerprint</th>\
             <th></th></tr></thead><tbody>",
        );
        for c in all {
            let sent = known.iter().find(|k| k.machine_id == c.machine_id);
            let (files, size, last) = match sent {
                Some(k) => (
                    Plain.count(k.files),
                    format_size(k.bytes),
                    Plain.time(k.last_sync),
                ),
                None => (String::new(), String::new(), "Not yet".to_string()),
            };
            let _ = write!(
                out,
                "<tr><td>{}</td><td class=\"n\">{files}</td><td class=\"n\">{size}</td>\
                 <td class=\"t\">{last}</td><td class=\"t\">{}</td>\
                 <td class=\"t\"><code>{}</code></td><td>{}{}</td></tr>",
                escape(&c.name),
                Plain.time(c.added),
                escape(&c.fingerprint()),
                match c.sees_all {
                    true => button("hide", &c.machine_id, "Keep the others' files from it"),
                    false => button("see", &c.machine_id, "Let it see all files"),
                },
                button("remove", &c.machine_id, "Clear")
            );
        }
        out.push_str(
            "</tbody></table></div><p class=\"soft\">Clear forgets the computer's fingerprint and \
             deletes everything it sent. Nothing on the computer itself changes.</p>",
        );
    }
    let _ = write!(out, "<h2>Add a computer</h2>{}", how_to_add(address));
    framed(f, "computers", "Computers", &out)
}

/// The pulldown for how paths are written. It has a button, since the pages have no script.
pub fn path_choice(f: &Frame<'_>) -> String {
    let mut out = format!(
        "<form class=\"choice\" method=\"post\" action=\"/paths\">\
         <input type=\"hidden\" name=\"back\" value=\"{}\">\
         <label>Show paths as <select name=\"style\">",
        escape(f.url)
    );
    for style in PathStyle::ALL {
        let now = if style == f.style { " selected" } else { "" };
        let example = match style {
            PathStyle::Nas => "/volume1/share",
            PathStyle::Windows => r"\\nas\share",
            PathStyle::Mac => "/Volumes/share",
            PathStyle::Smb => "smb://nas/share",
            PathStyle::Cifs => "//nas/share",
            PathStyle::Nfs => "nas:/volume1/share",
        };
        let _ = write!(
            out,
            "<option value=\"{}\"{now}>{} ({example})</option>",
            style.id(),
            style.title()
        );
    }
    out.push_str("</select></label><button>Show</button></form>");
    out
}

/// The detailed figures, which the advanced pages begin with.
pub fn overview(f: &Frame<'_>, figures: &[(&'static str, String)]) -> String {
    let mut out = String::from("<dl class=\"figures\">");
    for (what, value) in figures {
        let _ = write!(
            out,
            "<div><dt>{}</dt><dd>{}</dd></div>",
            escape(what),
            escape(value)
        );
    }
    out.push_str(
        "</dl><p class=\"soft\">One copy stays on every volume in these figures. Certain means \
         both were read in full; likely means the same size and the same samples.</p>\
         <p><a href=\"/duplicates\">See the duplicates</a></p>",
    );
    framed(f, "figures", "Figures", &out)
}

pub fn places(f: &Frame<'_>, key: &str, places: &[CopyPlace]) -> String {
    let mut out = String::from("<p><a href=\"/duplicates\">Back to all duplicates</a></p>");
    if places.is_empty() {
        out.push_str("<p>This is not in the index any more.</p>");
        return framed(f, "duplicates", "Copies", &out);
    }
    let _ = write!(
        out,
        "<form method=\"post\" action=\"/lists/copies\"><input type=\"hidden\" name=\"of\" \
         value=\"{}\"><p class=\"choice\">Tick the copies you do not need: <button>Put on the \
         cleanup list</button></p>",
        escape(key)
    );
    for (n, place) in places.iter().enumerate() {
        let _ = write!(
            out,
            "<h2><label class=\"tick\"><input type=\"checkbox\" name=\"n\" value=\"{n}\">Copy {} \
             <small>{}</small></label></h2><div class=\"wide\"><table>",
            n + 1,
            place.role
        );
        for (what, path) in &place.ways {
            let _ = write!(
                out,
                "<tr><th scope=\"row\">{what}</th><td class=\"path\"><code>{}</code></td></tr>",
                escape(path)
            );
        }
        out.push_str("</table></div>");
    }
    out.push_str(
        "</form><p class=\"soft\">Any of them may be the one that stays. Look into a \
         folder before removing it: files the rules exclude are not in the index.</p>",
    );
    framed(f, "duplicates", "Copies", &out)
}

pub fn table(f: &Frame<'_>, view: &View, offered: &HashMap<String, bool>) -> String {
    let here = name(view.page);
    let mut out = format!("<p class=\"soft\">{}</p>", escape(view.about));
    if !view.status.is_empty() {
        let _ = write!(out, "<p>{}</p>", escape(&view.status));
    }
    if view.page == Page::Only && !view.table.rows.is_empty() {
        out.push_str("<p><a href=\"/one-disk.csv\">Every file, for a spreadsheet</a></p>");
    }
    let has_paths = !matches!(view.page, Page::Volumes | Page::Space | Page::Usage);
    if has_paths && !view.table.rows.is_empty() {
        out.push_str(&path_choice(f));
    }
    if view.table.rows.is_empty() {
        let _ = write!(out, "<p>{}</p>", escape(view.empty));
        return framed(f, here, view.page.title(), &out);
    }
    // Two ticks before each folder, and two buttons before each pair of songs.
    let folders = view.page == Page::MediaFolders;
    let answers = match view.page {
        Page::SongVersions => Some("songs"),
        Page::VideoVersions => Some("videos"),
        Page::PhotoVersions => Some("photos"),
        _ => None,
    };
    let (songs, answers) = (answers.is_some(), answers.unwrap_or_default());
    if folders {
        out.push_str(
            "<form method=\"get\" action=\"/sort-out\"><p>Tick the folders to sort out, and the ones to \
             compare them with (none for everything else): <button>Compare</button></p>",
        );
    }
    // A tick before each file that may go, and a look at songs, videos and pictures.
    // Of duplicates one ticks the single copies, on a page of their own.
    let picks = !offered.is_empty() && view.page != Page::Duplicates;
    if picks {
        out.push_str(&clean::form(view.page, offered));
    }
    let looks = songs
        || matches!(
            view.page,
            Page::Songs | Page::Videos | Page::Photos | Page::SortOut
        );
    out.push_str("<div class=\"wide\"><table><thead><tr>");
    if picks {
        out.push_str("<th>Not needed</th>");
    }
    if looks {
        out.push_str("<th>Look</th>");
    }
    if folders {
        out.push_str("<th>Sort out</th><th>Compare with</th>");
    }
    if songs {
        out.push_str("<th>Your answer</th>");
    }
    for (i, c) in view.table.columns.iter().enumerate() {
        let class = if c.right { " class=\"n\"" } else { "" };
        // The space report is read as a whole.
        if view.page == Page::Space {
            let _ = write!(out, "<th{class}>{}</th>", escape(c.title));
            continue;
        }
        let (down, mark, state) = match view.sort {
            Some(s) if s.column == i && s.descending => (false, " &#9660;", "descending"),
            Some(s) if s.column == i => (true, " &#9650;", "ascending"),
            // Numbers are asked for largest first, names from A.
            _ => (c.right, "", "none"),
        };
        let down = if down { "&amp;down=1" } else { "" };
        let _ = write!(
            out,
            "<th{class} aria-sort=\"{state}\"><a href=\"/{here}?sort={i}{down}\">{}{mark}</a></th>",
            escape(c.title)
        );
    }
    out.push_str("</tr></thead><tbody>");
    for row in &view.table.rows {
        out.push_str("<tr>");
        let key = escape(&row.key);
        if picks {
            out.push_str(&match offered.contains_key(&row.key) {
                true => clean::tick(&row.key),
                false => "<td class=\"pick\"></td>".into(),
            });
        }
        if looks {
            let of = encode(&row.key);
            let _ = write!(
                out,
                "<td><a href=\"/beside?page={here}&amp;of={of}\">Compare</a></td>"
            );
        }
        if folders {
            for name in ["m", "t"] {
                let _ = write!(
                    out,
                    "<td><input type=\"checkbox\" name=\"{name}\" value=\"{key}\" \
                     aria-label=\"{}\"></td>",
                    if name == "m" {
                        "Sort out"
                    } else {
                        "Compare with"
                    }
                );
            }
        }
        if songs {
            let _ = write!(
                out,
                "<td><form method=\"post\" action=\"/{answers}/answer\">\
                 <input type=\"hidden\" name=\"of\" value=\"{key}\">\
                 <button name=\"same\" value=\"yes\">Same</button> \
                 <button name=\"same\" value=\"no\">Different</button></form></td>"
            );
        }
        for (i, (cell, column)) in row.cells.iter().zip(&view.table.columns).enumerate() {
            let class = match cell {
                _ if column.right => "n",
                Cell::Time(_) => "t",
                // Paths may break anywhere; short words should not.
                Cell::Text(t) if t.len() > 24 => "path",
                _ => "",
            };
            let text = cell.text(&Plain);
            let text = if class == "path" {
                path(&text)
            } else {
                escape(&text)
            };
            let _ = write!(out, "<td class=\"{class}\">");
            if i == 0 && view.page == Page::Duplicates {
                let key = encode(&row.key);
                let _ = write!(out, "<a href=\"/duplicates/places?of={key}\">{text}</a>");
            } else {
                out.push_str(&text);
            }
            out.push_str("</td>");
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div>");
    if folders || picks {
        out.push_str("</form>");
    }
    framed(f, here, view.page.title(), &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_survives_an_address_and_a_form() {
        let odd = "File/true/btrfs:1/a & b=c%20+é/\"<x>\"";
        let query = format!("sort=1&of={}", encode(odd));
        assert_eq!(query_value(&query, "of").as_deref(), Some(odd));
        assert_eq!(query_value("user=a+b%21&x=%zz%", "user").unwrap(), "a b!");
        assert_eq!(query_value("x=%zz%", "x").as_deref(), Some("%zz%"));
        assert_eq!(query_value("x=1", "y"), None);
    }

    // File names come from the disks: they are text, whatever is in them.
    #[test]
    fn a_name_is_never_markup() {
        let frame = Frame {
            url: "/\"><script>",
            style: PathStyle::Nas,
            version: "0",
            trouble: None,
            scanning: Some("<script>1</script>".into()),
            scans: true,
            agents: true,
            waiting: 1,
            loading: false,
        };
        let bad = "<img src=x onerror=alert(1)>\"'\u{202e}gpj.exe".to_string();
        let ways = vec![("Path", bad.clone())];
        let page = places(
            &frame,
            &bad,
            &[CopyPlace {
                role: "Extra",
                ways,
            }],
        ) + &path_choice(&frame);
        assert!(
            !page.contains("<img src=x") && !page.contains("<script"),
            "{page}"
        );
        assert!(!page.contains('\u{202e}'));
    }

    #[test]
    fn a_line_ends_after_a_separator_and_never_inside_the_name_of_the_nas() {
        let whole = |t: &str| format!("<span class=\"whole\">{t}</span><wbr>");
        let nas = r"\\nas.local\";
        let expected = whole(nas) + r"Media\<wbr>a &amp; b.mkv<wbr>";
        assert_eq!(path(r"\\nas.local\Media\a & b.mkv"), expected);
        assert_eq!(path("smb://nas/a"), whole("smb://nas/") + "a<wbr>");
        assert_eq!(path("/volume1/a b"), "/<wbr>volume1/<wbr>a b<wbr>");
        let two = path(r"\\n\a; \\n\b");
        assert_eq!(two, whole(r"\\n\") + "a; " + &whole(r"\\n\") + "b<wbr>");
        for odd in ["", "/", "//", r"\\", "; ", "é/ü; ", "no path"] {
            path(odd);
        }
    }

    #[test]
    fn numbers_are_grouped() {
        let shown = [0, 999, 1000, 1234567].map(|n| Plain.count(n));
        assert_eq!(shown, ["0", "999", "1,000", "1,234,567"]);
    }
}
