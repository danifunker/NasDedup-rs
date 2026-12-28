//! What is there more than once, as pairs of folders, file by file or by type, with the filters above
//! them. Which way, which filters and which page are all in the address, so the browser's Back works
//! and nothing is kept here for anybody. The counting is `nasdedup_controller::found`.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::Arc;

use nasdedup_controller::app::{AppController, FileKind, SIZES};
use nasdedup_controller::files::{places_of, seen_words, Seen, Wanted};
use nasdedup_controller::found::{Found, Level, Pair, Pattern, Shown, Side, Which, Wish};
use nasdedup_controller::table::{format_size, Locale};
use nasdedup_controller::{Also, Group, LeaveOut, Pick};

use super::clean::short;
use super::page::{self, encode, escape, path, query_value, Frame, Plain};

/// Rows on one page.
const ROWS: usize = 200;

/// Files that go on a list at once, the largest first. Each is looked up again to make a script.
const AT_ONCE: usize = 10_000;

/// What an address asks for.
#[derive(Default)]
pub struct Asked {
    pub which: Option<Which>,
    level: Level,
    words: String,
    /// Left out this once, with commas between.
    not: String,
    pub out: Option<i64>,
    kind: Option<FileKind>,
    least: usize,
    /// A pair of folders, by its key.
    pair: String,
    page: usize,
    /// What a quick refresh has just found.
    seen: Option<Seen>,
}

/// What a quick refresh found, for the address: figures only, so that no link can put words there.
pub fn said(s: &Seen) -> String {
    format!("{}.{}.{}.{}", s.same, s.gone, s.changed, s.not_reached)
}

fn heard(said: &str) -> Option<Seen> {
    let all: Option<Vec<usize>> = said.split('.').map(|n| n.parse().ok()).collect();
    let [same, gone, changed, not_reached] = all?[..] else {
        return None;
    };
    Some(Seen {
        same,
        gone,
        changed,
        not_reached,
    })
}

fn kind_name(kind: FileKind) -> String {
    kind.title().to_lowercase().replace(' ', "-")
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Folders => "folders",
        Level::Files => "files",
        Level::Types => "types",
    }
}

fn count(n: u64) -> String {
    format!("{} file{}", Plain.count(n), if n == 1 { "" } else { "s" })
}

impl Asked {
    pub fn new(query: &str) -> Self {
        let text = |name| query_value(query, name).unwrap_or_default();
        let number = |name| text(name).parse::<usize>().ok();
        let group = page::group_named(&text("group"));
        let of = text("of");
        let which = group.and_then(|group| {
            let machine = (!of.is_empty()).then_some(of);
            // Of all computers at once there is only what is on two of them.
            let known = machine.is_some() || group == Group::Elsewhere;
            known.then_some(Which { machine, group })
        });
        Asked {
            which,
            level: match text("show").as_str() {
                "files" => Level::Files,
                "types" => Level::Types,
                _ => Level::Folders,
            },
            words: text("q"),
            not: text("not"),
            out: text("out").parse().ok(),
            kind: FileKind::ALL
                .into_iter()
                .find(|k| kind_name(*k) == text("type")),
            least: number("least").unwrap_or(0).min(SIZES.len() - 1),
            pair: text("in"),
            page: number("p").unwrap_or(0),
            seen: heard(&text("said")),
        }
    }

    /// The same address with some of it changed; an empty value takes a part out.
    pub fn address(&self, change: &[(&str, &str)]) -> String {
        let Some(which) = &self.which else {
            return String::new();
        };
        let now = [
            ("of", which.machine.clone().unwrap_or_default()),
            ("group", page::group_name(which.group).to_string()),
            ("show", level_name(self.level).to_string()),
            ("q", self.words.clone()),
            ("not", self.not.clone()),
            ("out", self.out.map_or(String::new(), |o| o.to_string())),
            ("type", self.kind.map_or(String::new(), kind_name)),
            (
                "least",
                match self.least {
                    0 => String::new(),
                    n => n.to_string(),
                },
            ),
            ("in", self.pair.clone()),
            (
                "p",
                match self.page {
                    0 => String::new(),
                    n => n.to_string(),
                },
            ),
        ];
        let mut out = Vec::new();
        for (name, value) in now {
            let new = change.iter().find(|(n, _)| *n == name);
            let value = new.map_or(value.as_str(), |(_, v)| v);
            if !value.is_empty() {
                out.push(format!("{name}={}", encode(value)));
            }
        }
        out.join("&")
    }

    fn link(&self, change: &[(&str, &str)], text: &str, class: &str) -> String {
        format!(
            "<a{class} href=\"/review?{}\">{}</a>",
            escape(&self.address(change)),
            escape(text)
        )
    }
}

/// The files of a view, and what is said of it.
pub struct Here {
    pub title: String,
    pub about: String,
    pub made_at: i64,
    pub found: Arc<Found>,
    pub outs: Vec<LeaveOut>,
}

/// What a pair is called in an address: the same whichever of its two sides stays.
fn key(pair: &Pair) -> String {
    let of = |s: &Side| format!("{}/{}", s.at.volume_id, s.at.path);
    let mut both = [
        of(&pair.goes),
        pair.stays.as_ref().map_or(String::new(), of),
    ];
    both.sort();
    short(&both.join("\n"))
}

impl Here {
    /// `KEY:0` for the side whose files go, `KEY:1` for the other; and the one that is not meant.
    pub fn sides(&self, said: &str) -> Option<(&Side, Option<&Side>)> {
        let (of, side) = said.split_once(':')?;
        let pair = self.found.pairs.iter().find(|p| key(p) == of)?;
        match side {
            "0" => Some((&pair.goes, pair.stays.as_ref())),
            _ => Some((pair.stays.as_ref()?, Some(&pair.goes))),
        }
    }

    fn shown(&self, app: &AppController, asked: &Asked) -> Shown {
        let list = self.outs.iter().find(|l| Some(l.list_id) == asked.out);
        let mut out = list.map_or(Vec::new(), |l| Pattern::all(&l.patterns));
        out.extend(asked.not.split(',').filter_map(Pattern::new));
        let pair = (!asked.pair.is_empty()).then(|| {
            let mut all = self.found.pairs.iter();
            // One that is not there any more has no files.
            all.position(|p| key(p) == asked.pair).unwrap_or(usize::MAX)
        });
        let mut hidden: HashSet<FileKind> = HashSet::new();
        if let Some(kind) = asked.kind {
            hidden.extend(FileKind::ALL.into_iter().filter(|k| *k != kind));
        }
        let wish = Wish {
            words: asked.words.clone(),
            out,
            hidden,
            least: SIZES[asked.least].1,
            pair,
            folder: None,
        };
        self.found.shown(&wish, &|a| app.ways(a))
    }

    /// Where the files are that are to be looked at again: of a pair, one file, or all shown.
    pub fn places(&self, app: &AppController, asked: &Asked, of: &str) -> Vec<(String, String)> {
        let rows = &self.found.rows;
        let shown = || self.shown(app, asked).files.into_iter();
        let which: Vec<usize> = match of.split_once('=') {
            Some(("file", id)) => {
                let id = id.parse().ok();
                let at = rows.iter().position(|f| Some(f.entry_id) == id);
                at.into_iter().collect()
            }
            Some(("pair", wanted)) => {
                let at = self.found.pairs.iter().position(|p| key(p) == wanted);
                let of_pair = shown().map(|i| i as usize);
                let of_pair = of_pair.filter(|i| Some(self.found.pair_of(*i)) == at);
                of_pair.take(AT_ONCE).collect()
            }
            _ => shown().take(AT_ONCE).map(|i| i as usize).collect(),
        };
        which.iter().flat_map(|i| places_of(&rows[*i])).collect()
    }

    /// The ticked files, or all that pass the filters.
    pub fn wanted(
        &self,
        app: &AppController,
        asked: &Asked,
        ticks: Option<&Vec<String>>,
    ) -> Wanted {
        let pick = |i: usize| {
            let f = &self.found.rows[i];
            Pick {
                place: (f.volume_id.to_string(), f.path()),
                ..Pick::default()
            }
        };
        let picks = match ticks {
            Some(ticks) => {
                let ids: HashSet<i64> = ticks.iter().filter_map(|t| t.parse().ok()).collect();
                let rows = self.found.rows.iter().enumerate();
                let ticked = rows.filter(|(_, f)| ids.contains(&f.entry_id));
                ticked.map(|(i, _)| pick(i)).collect()
            }
            None => {
                let shown = self.shown(app, asked).files;
                let largest = shown.iter().take(AT_ONCE);
                largest.map(|i| pick(*i as usize)).collect()
            }
        };
        Wanted {
            picks,
            ..Wanted::default()
        }
    }
}

/// While the files are being read, which takes a while when there are many.
pub fn reading(f: &Frame<'_>) -> String {
    let frame = Frame {
        loading: true,
        trouble: f.trouble.clone(),
        scanning: f.scanning.clone(),
        ..*f
    };
    let text = "<p>The list of files is being read. That takes a moment when there are many.</p>";
    page::framed(&frame, "review", "One moment", text)
}

pub fn page(f: &Frame<'_>, app: &AppController, asked: &Asked, here: &Here) -> String {
    let found = &here.found;
    let shown = here.shown(app, asked);
    let mut out = format!(
        "<p><a href=\"/\">Back</a></p><p class=\"soft\">{} The largest are listed first.</p>",
        escape(&here.about)
    );
    if let Some(seen) = &asked.seen {
        let _ = write!(
            out,
            "<p class=\"note\" role=\"status\">{}</p>",
            escape(&seen_words(seen))
        );
    }
    if found.rows.is_empty() {
        out.push_str("<p>There is nothing here any more.</p>");
        return page::framed(f, "review", &here.title, &out);
    }
    out.push_str("<div class=\"levels\">");
    for (level, text) in [
        (Level::Folders, "Folders"),
        (Level::Files, "Files"),
        (Level::Types, "File types"),
    ] {
        let now = match level == asked.level {
            true => " aria-current=\"page\"",
            false => "",
        };
        let show = [("show", level_name(level)), ("p", "")];
        out.push_str(&asked.link(&show, text, now));
    }
    out.push_str("</div>");
    filters(&mut out, asked, here);
    if !asked.pair.is_empty() {
        let mut all = found.pairs.iter();
        if let Some(pair) = all.find(|p| key(p) == asked.pair) {
            let of = |s: &Side| format!("<b class=\"path\">{}</b>", path(&app.shown_at(&s.at)));
            let both = pair.stays.as_ref().filter(|_| !pair.is_one_folder());
            let text = match both {
                Some(s) => format!("in {} and in {}", of(&pair.goes), of(s)),
                None => format!("in {}", of(&pair.goes)),
            };
            let all = asked.link(
                &[("in", ""), ("show", "folders"), ("p", "")],
                "All folders",
                "",
            );
            let _ = write!(out, "<p>Only what is {text}. {all}</p>");
        }
    }
    let _ = write!(
        out,
        "<form method=\"post\" action=\"/review\"><input type=\"hidden\" name=\"at\" value=\"{}\">\
         <input type=\"hidden\" name=\"made\" value=\"{}\">",
        escape(&asked.address(&[])),
        here.made_at
    );
    for (n, (volume, folder)) in found.keeps.iter().enumerate() {
        let name = app.shown_at(&place(volume, folder));
        let _ = write!(
            out,
            "<p class=\"choice\">The copies in <b class=\"path\">{}</b> stay. \
             <button class=\"small\" name=\"do\" value=\"forget:{n}\">Undo</button></p>",
            path(&name)
        );
    }
    let some = shown.sum.files > 0;
    let many = found.rows.len() >= nasdedup_controller::files::MOST;
    let _ = write!(
        out,
        "<p>{}, {}{}{}</p>",
        count(shown.sum.files),
        format_size(shown.sum.bytes),
        match shown.files.len() < found.rows.len() {
            true => format!(" of {}", count(found.rows.len() as u64)),
            false => String::new(),
        },
        if many { ", the largest ones" } else { "" }
    );
    let can_pick = asked.which.as_ref().is_some_and(Which::can_pick);
    if some && can_pick {
        out.push_str("<p class=\"choice\">");
        if asked.level == Level::Files {
            out.push_str("<button name=\"do\" value=\"add\">Put the ticked ones on the cleanup list</button>");
        }
        let all = match shown.files.len() > AT_ONCE {
            true => format!("Put the largest {AT_ONCE} on the cleanup list"),
            false if shown.sum.files == 1 => "Put it on the cleanup list".to_string(),
            false => format!("Put all {} on the cleanup list", count(shown.sum.files)),
        };
        let _ = write!(
            out,
            "<button name=\"do\" value=\"all\">{all}</button> <a href=\"/lists\">Cleanup lists</a></p>"
        );
    }
    if some {
        let all = match shown.files.len() > AT_ONCE {
            true => format!("the largest {AT_ONCE} files"),
            false => "these files".into(),
        };
        let _ = write!(
            out,
            "<p class=\"choice\"><button class=\"small\" name=\"do\" value=\"look\">Quick refresh files</button> \
             <small>Looks whether {all} are still there, without a full check.</small></p>"
        );
    }
    let rows = match asked.level {
        _ if !some => {
            out.push_str("<p>No file passes the filters.</p>");
            0
        }
        Level::Folders => folders(&mut out, app, asked, found, &shown),
        Level::Files => files(&mut out, app, asked, found, &shown, can_pick),
        Level::Types => types(&mut out, asked, found, &shown),
    };
    out.push_str("</form>");
    if rows > ROWS {
        let last = (rows - 1) / ROWS;
        let now = asked.page.min(last);
        let _ = write!(out, "<p class=\"choice\">Page {} of {}", now + 1, last + 1);
        if now > 0 {
            let to = (now - 1).to_string();
            out.push_str(&asked.link(&[("p", &to)], "Previous", " class=\"button\""));
        }
        if now < last {
            let to = (now + 1).to_string();
            out.push_str(&asked.link(&[("p", &to)], "Next", " class=\"button\""));
        }
        out.push_str("</p>");
    }
    out.push_str(&page::path_choice(f));
    page::framed(f, "review", &here.title, &out)
}

fn place(volume: &str, folder: &str) -> Also {
    Also {
        computer: None,
        volume_id: volume.to_string(),
        mount_point: None,
        filesystem: None,
        path: folder.to_string(),
    }
}

/// Which rows of so many are on this page.
fn on_page(asked: &Asked, rows: usize) -> std::ops::Range<usize> {
    let from = asked.page.min(rows.saturating_sub(1) / ROWS) * ROWS;
    from..(from + ROWS).min(rows)
}

fn filters(out: &mut String, asked: &Asked, here: &Here) {
    out.push_str("<form class=\"choice filters\" method=\"get\" action=\"/review\">");
    let Some(which) = &asked.which else {
        return;
    };
    for (name, value) in [
        ("of", which.machine.as_deref().unwrap_or_default()),
        ("group", page::group_name(which.group)),
        ("show", level_name(asked.level)),
        ("in", &asked.pair),
    ] {
        if !value.is_empty() {
            let _ = write!(
                out,
                "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
                escape(value)
            );
        }
    }
    let _ = write!(
        out,
        "<label>Name or folder has <input type=\"search\" name=\"q\" value=\"{}\" \
         placeholder=\"holiday or *.mkv\"></label>\
         <label>But not <input type=\"search\" name=\"not\" value=\"{}\" \
         placeholder=\"*.nfo, @eaDir\"></label>",
        escape(&asked.words),
        escape(&asked.not)
    );
    let mut choose = |label: &str, name: &str, all: Vec<(String, String, bool)>| {
        let _ = write!(out, "<label>{label} <select name=\"{name}\">");
        for (value, text, now) in all {
            let now = if now { " selected" } else { "" };
            let _ = write!(
                out,
                "<option value=\"{}\"{now}>{}</option>",
                escape(&value),
                escape(&text)
            );
        }
        out.push_str("</select></label>");
    };
    let none = |text: &str| (String::new(), text.to_string(), false);
    let mut kinds = vec![none("All types")];
    kinds.extend(FileKind::ALL.into_iter().map(|k| {
        let now = asked.kind == Some(k);
        (kind_name(k), k.title().to_string(), now)
    }));
    choose("Type", "type", kinds);
    let sizes = SIZES.iter().enumerate();
    let sizes = sizes.map(|(i, (text, _))| (i.to_string(), text.to_string(), i == asked.least));
    choose("Size", "least", sizes.collect());
    let mut lists = vec![none("Nothing")];
    lists.extend(here.outs.iter().map(|l| {
        let now = Some(l.list_id) == asked.out;
        (l.list_id.to_string(), l.name.clone(), now)
    }));
    choose("Leave out list", "out", lists);
    let there = here.outs.iter().any(|l| Some(l.list_id) == asked.out);
    let of = asked.out.filter(|_| there).unwrap_or(0);
    let _ = write!(
        out,
        "<button>Show</button><a href=\"/leave-out?of={of}&amp;back={}\">{}</a></form>",
        encode(&asked.address(&[("p", "")])),
        if there { "Edit" } else { "New leave-out list" }
    );
}

/// One side of a pair: where it is, how it looks, and what can be said of it.
fn side(
    app: &AppController,
    which: &Which,
    pair: &Pair,
    stays: bool,
    name: Option<String>,
) -> String {
    let one = match stays {
        false => Some(&pair.goes),
        true => pair.stays.as_ref(),
    };
    let Some(one) = one else {
        return "<td></td>".into();
    };
    if stays && name.is_none() && pair.is_one_folder() {
        return "<td class=\"soft\">The same folder</td>".into();
    }
    let single = name.is_some();
    let shown = name.unwrap_or_else(|| app.shown_at(&one.at));
    let mut out = format!("<td class=\"path\">{}", path(&shown));
    let mut said = Vec::new();
    if one.organized {
        said.push("<b class=\"neat\">Looks organized</b>".to_string());
    }
    if one.folders > 1 && !single {
        said.push(format!("{} folders", one.folders));
    }
    if !said.is_empty() {
        let _ = write!(out, "<small>{}</small>", said.join(", "));
    }
    let of = format!("{}:{}", key(pair), u8::from(stays));
    out.push_str("<span class=\"acts\">");
    if which.can_choose() && !pair.is_one_folder() {
        let _ = write!(
            out,
            "<button class=\"small\" name=\"do\" value=\"keep:{of}\">Keep this one</button>"
        );
    }
    let _ = write!(
        out,
        "<button class=\"small\" name=\"do\" value=\"hide:{of}\">Leave out</button></span></td>"
    );
    out
}

fn head(out: &mut String, columns: &[(&str, bool)]) {
    out.push_str("<div class=\"wide\"><table><thead><tr>");
    for (title, right) in columns {
        let class = if *right { " class=\"n\"" } else { "" };
        let _ = write!(out, "<th{class}>{title}</th>");
    }
    out.push_str("</tr></thead><tbody>");
}

fn folders(
    out: &mut String,
    app: &AppController,
    asked: &Asked,
    found: &Found,
    shown: &Shown,
) -> usize {
    let Some(which) = &asked.which else {
        return 0;
    };
    let rows = found.folders(&shown.files);
    let extra = match which.group {
        Group::Elsewhere => ("On one computer", "And on another"),
        _ => ("Extra copies in", "These stay"),
    };
    head(
        out,
        &[
            (extra.0, false),
            ("Files", true),
            ("Size", true),
            (extra.1, false),
            ("Compared by", false),
            ("", false),
        ],
    );
    for row in &rows[on_page(asked, rows.len())] {
        let pair = &found.pairs[row.pair];
        let only = row.only.map(|i| &found.rows[i]);
        let goes = only.map(|f| app.shown_at(&place(&f.volume_id, &f.path())));
        let stays = only.and_then(|f| f.stays.as_ref()).map(|s| {
            let path = format!("{}/{}", s.folder.path, s.name);
            app.shown_at(&Also {
                path,
                ..Also::clone(&s.folder)
            })
        });
        let _ = write!(
            out,
            "<tr>{}<td class=\"n\">{}</td><td class=\"n\">{}</td>{}<td>{}</td><td>{}{}</td></tr>",
            side(app, which, pair, false, goes),
            Plain.count(row.sum.files),
            format_size(row.sum.bytes),
            side(app, which, pair, true, stays),
            row.sum.sure(),
            asked.link(
                &[("show", "files"), ("in", &key(pair)), ("p", "")],
                "View files",
                " class=\"button whole\""
            ),
            look(&format!("pair={}", key(pair)))
        );
    }
    out.push_str("</tbody></table></div>");
    rows.len()
}

/// The button that has the files of one row looked at again.
fn look(of: &str) -> String {
    format!(
        "<span class=\"acts whole\"><button class=\"small\" name=\"do\" value=\"look:{of}\">\
         Quick refresh files</button></span>"
    )
}

fn files(
    out: &mut String,
    app: &AppController,
    asked: &Asked,
    found: &Found,
    shown: &Shown,
    can_pick: bool,
) -> usize {
    let other = match asked.which.as_ref().map(|w| w.group) {
        Some(Group::Elsewhere) => "The same file on another computer",
        _ => "The copy that stays",
    };
    let mut columns = vec![
        ("File", false),
        ("Size", true),
        ("Folder", false),
        (other, false),
        ("Compared by", false),
        ("", false),
    ];
    if can_pick {
        columns.insert(0, ("", false));
    }
    head(out, &columns);
    for i in &shown.files[on_page(asked, shown.files.len())] {
        let f = &found.rows[*i as usize];
        out.push_str("<tr>");
        if can_pick {
            let _ = write!(
                out,
                "<td class=\"pick\"><input type=\"checkbox\" name=\"n\" value=\"{}\" \
                 aria-label=\"Not needed\"></td>",
                f.entry_id
            );
        }
        let stays = f.stays.as_ref().map_or(String::new(), |s| {
            let path = format!("{}/{}", s.folder.path, s.name);
            app.shown_at(&Also {
                path,
                ..Also::clone(&s.folder)
            })
        });
        let _ = write!(
            out,
            "<td class=\"path\">{}</td><td class=\"n\">{}</td><td class=\"path\">{}</td>\
             <td class=\"path\">{}</td><td>{}</td><td>{}</td></tr>",
            escape(&f.name),
            format_size(f.bytes),
            path(&app.shown_at(&place(&f.volume_id, &f.folder))),
            path(&stays),
            match f.alike {
                true => "Size and samples match",
                false => "Full match (SHA-256)",
            },
            look(&format!("file={}", f.entry_id))
        );
    }
    out.push_str("</tbody></table></div>");
    shown.files.len()
}

fn types(out: &mut String, asked: &Asked, found: &Found, shown: &Shown) -> usize {
    let rows = found.types(&shown.files);
    head(
        out,
        &[
            ("Type", false),
            ("Files", true),
            ("Size", true),
            ("Mostly", false),
            ("", false),
        ],
    );
    for t in &rows {
        let kind = kind_name(t.kind);
        let view = [("show", "files"), ("type", kind.as_str()), ("p", "")];
        let ends = t.ends.iter().map(|(end, sum)| {
            let size = format_size(sum.bytes);
            match end.as_str() {
                "" => format!("no ending {size}"),
                end => {
                    let only = format!("*.{end}");
                    let mut view = view.to_vec();
                    view.push(("q", &only));
                    // Words that are typed already count as well, and an address has them once.
                    match asked.words.is_empty() {
                        true => format!("{} {size}", asked.link(&view, &format!(".{end}"), "")),
                        false => format!(".{} {size}", escape(end)),
                    }
                }
            }
        });
        let _ = write!(
            out,
            "<tr><td><b>{}</b></td><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td><td>{}</td></tr>",
            t.kind.title(),
            Plain.count(t.sum.files),
            format_size(t.sum.bytes),
            ends.collect::<Vec<_>>().join(", "),
            asked.link(&view, "View files", " class=\"button whole\"")
        );
    }
    out.push_str("</tbody></table></div>");
    rows.len()
}

/// Every list of what is left out, and the one that is changed or made.
pub fn leave_outs(f: &Frame<'_>, all: &[LeaveOut], of: Option<i64>, back: &str) -> String {
    let mut out = String::from(
        "<p class=\"soft\">A list hides files and folders on the pages of what is there more than \
         once. It changes nothing on the disk, and they are still checked.</p>",
    );
    let there = Asked::new(back);
    if there.which.is_some() {
        out = format!("<p>{}</p>{out}", there.link(&[], "Back", ""));
    }
    let known = all.iter().find(|l| Some(l.list_id) == of);
    let new = LeaveOut::default();
    let one = known.unwrap_or(&new);
    let _ = write!(
        out,
        "<h2>{}</h2><form method=\"post\" action=\"/leave-out\">\
         <input type=\"hidden\" name=\"of\" value=\"{}\"><input type=\"hidden\" name=\"back\" value=\"{}\">\
         <label>Name <input name=\"name\" value=\"{}\" maxlength=\"80\" required></label>\
         <label>One on each line <textarea name=\"patterns\" rows=\"12\" spellcheck=\"false\">\n{}</textarea></label>\
         <p class=\"choice\"><button name=\"do\" value=\"save\">Save</button>{}</p></form>\
         <table class=\"help\"><tr><td><code>*.nfo</code></td><td>every file with that ending</td></tr>\
         <tr><td><code>@eaDir</code></td><td>every file or folder of that name, and all in it</td></tr>\
         <tr><td><code>Photos/Old</code></td><td>a folder in another one, wherever it is</td></tr>\
         <tr><td><code>/volume1/Backup</code></td><td>one folder only</td></tr></table>",
        match known {
            Some(l) => escape(&l.name),
            None => "New list".into(),
        },
        one.list_id,
        escape(back),
        escape(&one.name),
        escape(&one.patterns),
        match known {
            Some(_) => " <button name=\"do\" value=\"delete\" formnovalidate>Delete this list</button>",
            None => "",
        }
    );
    let others: Vec<&LeaveOut> = all.iter().filter(|l| Some(l.list_id) != of).collect();
    if !others.is_empty() || known.is_some() {
        out.push_str("<h2>Other lists</h2><p class=\"choice\">");
        for l in others {
            let _ = write!(
                out,
                "<a class=\"button\" href=\"/leave-out?of={}&amp;back={}\">{}</a>",
                l.list_id,
                encode(back),
                escape(&l.name)
            );
        }
        let _ = write!(
            out,
            "<a class=\"button\" href=\"/leave-out?back={}\">New list</a></p>",
            encode(back)
        );
    }
    page::framed(f, "leave-out", "Leave out", &out)
}
