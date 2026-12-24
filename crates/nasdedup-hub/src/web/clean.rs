//! Cleanup lists on the web: what is put on them, what they have, and the script that comes of
//! one. Nothing here removes a file; the script is the user's to read and to run.

use std::collections::HashMap;
use std::fmt::Write;

use nasdedup_controller::files::Wanted;
use nasdedup_controller::lists::{Lists, Outlook, Script};
use nasdedup_controller::script::places::Owner;
use nasdedup_controller::table::{format_size, Table};
use nasdedup_controller::{CleanupItem, CleanupList, Failure};
use sha2::{Digest, Sha256};

use super::page::{self, encode, escape, framed, path, Frame};
use super::Page;

/// Files of a list on its page; the script has all.
const SHOWN: usize = 2000;

/// A row's key in a form, where thousands may be ticked at once.
pub fn short(key: &str) -> String {
    let sum = Sha256::digest(key);
    sum[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The keys behind the ticks of a form.
pub fn ticked<'a>(body: &str, keys: impl Iterator<Item = &'a String>) -> Vec<String> {
    let wanted: std::collections::HashSet<String> =
        page::query_values(body, "k").into_iter().collect();
    keys.filter(|k| wanted.contains(&short(k)))
        .cloned()
        .collect()
}

/// The buttons above a page with rows that can be ticked, and the form they are in.
pub fn form(which: Page, offered: &HashMap<String, bool>) -> String {
    let all = match which {
        Page::Junk => "Put on it all that is made again when needed",
        _ => "Put all extra copies on it",
    };
    let all = match offered.values().any(|clear| *clear) {
        true => format!(" <button name=\"all\" value=\"1\">{all}</button>"),
        false => String::new(),
    };
    format!(
        "<form method=\"post\" action=\"/lists/add\"><input type=\"hidden\" name=\"page\" \
         value=\"{}\"><p class=\"choice\">Tick what you do not need: <button>Put on the cleanup \
         list</button>{all} <a href=\"/lists\">Cleanup lists</a></p>",
        page::name(which)
    )
}

pub fn tick(key: &str) -> String {
    format!(
        "<td class=\"pick\"><input type=\"checkbox\" name=\"k\" value=\"{}\" aria-label=\"Not needed\"></td>",
        short(key)
    )
}

/// Every list.
pub fn lists(f: &Frame<'_>, all: &[CleanupList]) -> String {
    let mut out = String::from(
        "<p class=\"soft\">Files you do not need any more. Each list becomes a script that you run, \
         on any of your computers. Until then nothing is removed.</p>",
    );
    if all.is_empty() {
        out.push_str(
            "<p>There is no list yet. Tick files on the pages of what was found: \
             <a href=\"/duplicates\">Duplicates</a>, <a href=\"/songs\">Same songs</a>, \
             <a href=\"/videos\">Same videos</a>, <a href=\"/photos\">Same pictures</a>, \
             <a href=\"/sort-out\">Sort out folders</a> or \
             <a href=\"/cleanup\">Potential cleanup</a>.</p>",
        );
    }
    out.push_str("<div class=\"lines\">");
    for l in all {
        let _ = write!(
            out,
            "<div><span><b>{}</b><small>{} files</small></span><span class=\"n\">{}</span>\
             <a class=\"button\" href=\"/list?of={}\">Open</a></div>",
            escape(&l.name),
            l.files,
            format_size(l.bytes),
            l.list_id
        );
    }
    out.push_str(
        "</div><form method=\"post\" action=\"/lists/new\"><p><button>New list</button></p></form>\
         <p class=\"soft\">What you tick goes on the newest list.</p>",
    );
    framed(f, "lists", "Cleanup lists", &out)
}

/// What one list has, and what its script would be like.
pub fn list(
    f: &Frame<'_>,
    list: &CleanupList,
    items: &[CleanupItem],
    table: &Table,
    script: &Outlook,
) -> String {
    let id = list.list_id;
    let hidden = format!("<input type=\"hidden\" name=\"of\" value=\"{id}\">");
    let mut out = format!(
        "<p><a href=\"/lists\">All lists</a></p>\
         <form class=\"choice\" method=\"post\" action=\"/lists/change\">{hidden}\
         <label>Name <input name=\"name\" value=\"{}\" maxlength=\"80\"></label>\
         <button name=\"do\" value=\"rename\">Rename</button>\
         <button name=\"do\" value=\"delete\">Delete this list</button></form>",
        escape(&list.name)
    );
    let ready = items.iter().filter(|i| i.go.is_ok()).count();
    if ready > 0 {
        out.push_str(&script_form(&hidden, script));
    }
    if items.is_empty() {
        out.push_str("<p>Nothing is on this list.</p>");
        return framed(f, "list", &list.name, &out);
    }
    let _ = write!(
        out,
        "<h2>{} on the list, {ready} ready</h2><form method=\"post\" action=\"/lists/change\">{hidden}\
         <p class=\"choice\"><button name=\"do\" value=\"off\">Take the ticked ones off</button></p>\
         <div class=\"wide\"><table><thead><tr><th></th>",
        items.len()
    );
    for c in &table.columns {
        let class = if c.right { " class=\"n\"" } else { "" };
        let _ = write!(out, "<th{class}>{}</th>", escape(c.title));
    }
    out.push_str("</tr></thead><tbody>");
    for row in table.rows.iter().take(SHOWN) {
        out.push_str("<tr>");
        out.push_str(&tick(&row.key));
        for (cell, column) in row.cells.iter().zip(&table.columns) {
            let text = cell.text(&page::Plain);
            let _ = match (column.right, text.len() > 24) {
                (true, _) => write!(out, "<td class=\"n\">{}</td>", escape(&text)),
                (_, true) => write!(out, "<td class=\"path\">{}</td>", path(&text)),
                _ => write!(out, "<td>{}</td>", escape(&text)),
            };
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div></form>");
    if table.rows.len() > SHOWN {
        let _ = write!(
            out,
            "<p class=\"soft\">And {} more, which the script has too.</p>",
            table.rows.len() - SHOWN
        );
    }
    framed(f, "list", &list.name, &out)
}

fn script_form(hidden: &str, s: &Outlook) -> String {
    let mut out = format!(
        "<h2>Make a script of it</h2><form method=\"post\" action=\"/lists/script\">{hidden}\
         <p class=\"choice\"><label>Where will you run it? <select name=\"run\">"
    );
    for r in &s.runners {
        let now = if r.id() == s.runner.id() {
            " selected"
        } else {
            ""
        };
        let _ = write!(
            out,
            "<option value=\"{}\"{now}>{}</option>",
            escape(&r.id()),
            escape(&r.title())
        );
    }
    out.push_str(
        "</select></label><button name=\"do\" value=\"show\">Choose</button></p>\
         <div class=\"wide\"><table><thead><tr><th>Folder</th><th>What it is called there</th></tr>\
         </thead><tbody>",
    );
    for (n, (root, written, said)) in s.roots.iter().enumerate() {
        let owner = match &root.owner {
            Owner::Nas => "the NAS",
            Owner::Computer(name) => name,
        };
        let usual = written.as_deref().filter(|_| !said).unwrap_or_default();
        let own = written.as_deref().filter(|_| *said).unwrap_or_default();
        let hint = match (usual, own) {
            ("", "") => "Not known: its files are left out until you say",
            (usual, _) => usual,
        };
        let _ = write!(
            out,
            "<tr><td class=\"path\">{} on {}</td><td><input type=\"hidden\" name=\"r{n}\" \
             value=\"{}\"><input name=\"p{n}\" value=\"{}\" placeholder=\"{}\" aria-label=\"What it is \
             called there\"></td></tr>",
            path(&root.path),
            escape(owner),
            escape(&root.id()),
            escape(own),
            escape(hint)
        );
    }
    let _ = write!(
        out,
        "</tbody></table></div><p class=\"soft\">Leave a field empty for the usual name. For a \
         mapped drive write its letter, such as M:\\, and in WSL where you mounted the share.</p>\
         <label class=\"tick\"><input type=\"checkbox\" name=\"good\" value=\"1\">Delete for good \
         where there is no recycle bin <small>(otherwise such files are left)</small></label>\
         <p>{} ready for it, {}.",
        s.ready,
        format_size(s.bytes)
    );
    if s.unreached > 0 {
        let _ = write!(out, " {} cannot be reached from there.", s.unreached);
    }
    out.push_str(
        "</p><p><button name=\"do\" value=\"make\">Download the script</button></p></form>\
         <p class=\"soft\">It shows what it will do, asks before it begins, and checks each file \
         again. Files go to the recycle bin: the computer's own, or that of the share on the NAS, \
         which has to be turned on there. It writes a log and goes on when one fails.</p>",
    );
    out
}

/// The folders' names of the script form.
pub fn names(body: &str) -> Vec<(String, String)> {
    let one = |n: usize| {
        let root = page::query_value(body, &format!("r{n}"))?;
        Some((
            root,
            page::query_value(body, &format!("p{n}")).unwrap_or_default(),
        ))
    };
    (0..).map_while(one).take(500).collect()
}

/// The two halves of a link to one file.
pub fn of_file(volume: &str, file: &str) -> String {
    format!("v={}&amp;p={}", encode(volume), encode(file))
}

/// Put what was ticked on the newest list.
pub fn add(lists: &Lists, wanted: Wanted) -> Result<i64, Failure> {
    let (id, files) = lists.add(wanted)?;
    log::info!("{files} files were put on a cleanup list");
    Ok(id)
}

/// The name of a script as a header takes it: plain letters only.
pub fn attachment(s: &Script) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || " .-_".contains(c);
    let name: String = s
        .name
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    format!("attachment; filename=\"{name}\"")
}
