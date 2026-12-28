//! The report a scheduled round leaves behind: `report.html` to read and `duplicates.csv` for a
//! spreadsheet. Both are written whole and then put in place, so a reader never
//! sees half of one.
//!
//! File names come from the scanned disks and are not trusted: they are escaped in the
//! page, which has no script, and every path in the CSV starts with `/`, so that
//! a spreadsheet takes none for a formula.

use std::fmt::Write;
use std::path::Path;

use nasdedup_core::platform::LocalTime;

use crate::paths;
use crate::table::format_size;
use crate::{
    CopyRow, DuplicateReport, Failure, ItemKind, ReferenceReport, Role, VolumeState, VolumeStatus,
};

/// Items in the page. The CSV has the rest.
const ITEMS_SHOWN: usize = 500;

/// Copies named per item in the page.
const COPIES_SHOWN: usize = 20;

pub(crate) struct Report<'a> {
    pub at: LocalTime,
    /// What the round said, trouble included.
    pub log: &'a [String],
    pub volumes: &'a [VolumeStatus],
    pub duplicates: &'a DuplicateReport,
    pub reference: &'a ReferenceReport,
}

/// The agent's own folder, which the caller made sure is not inside one that is scanned.
#[allow(clippy::disallowed_methods)]
pub(crate) fn write(folder: &Path, report: &Report<'_>) -> Result<(), Failure> {
    let failed = |e: &std::io::Error, path: &Path| Failure::from_io(e, &path.display().to_string());
    std::fs::create_dir_all(folder).map_err(|e| failed(&e, folder))?;
    let put = |name: &str, text: String| {
        let path = folder.join(name);
        let new = folder.join(format!("{name}.new"));
        std::fs::write(&new, text).map_err(|e| failed(&e, &new))?;
        std::fs::rename(&new, &path).map_err(|e| failed(&e, &path))
    };
    // Both are tried: the table may be open in a spreadsheet, which locks it on Windows.
    let page = put("report.html", page(report));
    put("duplicates.csv", csv(report.duplicates, report.volumes)).and(page)
}

/// What an estimate says: its low and its high figure.
fn range(low: u64, high: u64) -> String {
    match low == high {
        true => format_size(high),
        false => format!("{} to {}", format_size(low), format_size(high)),
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "\
:root{color-scheme:light dark;--line:#8884;--soft:#777}\
body{font:15px/1.5 system-ui,sans-serif;max-width:70rem;margin:2rem auto;padding:0 1rem}\
h1{font-size:1.5rem}h2{font-size:1.15rem;margin-top:2rem}\
table{border-collapse:collapse;width:100%}\
th,td{text-align:left;padding:.4rem .6rem;border-bottom:1px solid var(--line);vertical-align:top}\
td.n{text-align:right;white-space:nowrap}\
.path{overflow-wrap:anywhere}.soft{color:var(--soft)}\
li{overflow-wrap:anywhere}";

fn page(r: &Report<'_>) -> String {
    let d = r.duplicates;
    let mut o = String::new();
    let _ = write!(
        o,
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\">\
         <title>NasDedup report</title><style>{STYLE}</style></head><body>\n\
         <h1>NasDedup report</h1><p class=\"soft\">{}</p>\n",
        r.at
    );
    let _ = writeln!(
        o,
        "<h2>Copies</h2><table>\
         <tr><td>Extra copies, certain</td><td class=\"n\">{}</td></tr>\
         <tr><td>Extra copies, likely</td><td class=\"n\">{}</td></tr>\
         <tr><td>Copies on another disk, which may be backups</td><td class=\"n\">{}</td></tr>\
         <tr><td>Likely copies not read in full yet</td><td class=\"n\">{} in {} files</td></tr>\
         <tr><td>Files with the size of another one, not compared yet</td>\
         <td class=\"n\">{}</td></tr></table>\
         <p class=\"soft\">One copy stays on every disk in these figures. Snapshots and the \
         recycle bin can hold on to space after a file is removed. How the figures are made: \
         {}.</p>",
        range(d.low, d.high),
        range(0, d.likely),
        format_size(d.other_volumes + d.likely_other_volumes),
        format_size(d.unconfirmed_bytes),
        d.unconfirmed_files,
        d.not_compared_files,
        escape(&d.method)
    );
    if d.items.is_empty() {
        o.push_str("<p>No copies were found.</p>\n");
    } else {
        o.push_str(
            "<table><tr><th>Extra</th><th>On another disk</th><th>What</th>\
             <th>Where (the first one stays)</th></tr>\n",
        );
    }
    for i in d.items.iter().take(ITEMS_SHOWN) {
        let what = match i.kind {
            ItemKind::Folder => format!("Folder, {} files", i.files),
            ItemKind::File => "File".to_string(),
        };
        let sure = if i.confirmed { "" } else { ", likely" };
        let _ = write!(
            o,
            "<tr><td class=\"n\">{}</td><td class=\"n\">{}</td><td>{what}{sure}</td>\
             <td class=\"path\">",
            range(i.low, i.high),
            format_size(i.other_volumes)
        );
        for (n, c) in i.paths.iter().take(COPIES_SHOWN).enumerate() {
            let line = if n > 0 { "<br>" } else { "" };
            let _ = write!(o, "{line}{}", escape(&shown(r.volumes, c)));
            if c.role == Role::OtherVolume {
                o.push_str(" <span class=\"soft\">(another disk)</span>");
            }
        }
        if i.copies > COPIES_SHOWN as u64 {
            let _ = write!(o, "<br>and {} more", i.copies - COPIES_SHOWN as u64);
        }
        o.push_str("</td></tr>\n");
    }
    if !d.items.is_empty() {
        o.push_str("</table>\n");
    }
    let groups = d.folder_groups + d.file_groups;
    if groups > ITEMS_SHOWN as u64 {
        let _ = writeln!(
            o,
            "<p class=\"soft\">The first {ITEMS_SHOWN} of {groups}. The rest is in duplicates.csv.</p>"
        );
    }
    if !r.reference.volumes.is_empty() {
        o.push_str(
            "<h2>Already in the reference set</h2><table><tr><th>Volume</th><th>There</th>\
             <th>Likely there</th><th>Not known</th><th>Not there</th></tr>\n",
        );
        for v in &r.reference.volumes {
            let _ = write!(o, "<tr><td class=\"path\">{}</td>", escape(&v.volume_id));
            for a in [&v.there, &v.likely, &v.not_known, &v.not_there] {
                let size = format_size(a.bytes);
                let _ = write!(o, "<td class=\"n\">{size}<br>{} files</td>", a.files);
            }
            o.push_str("</tr>\n");
        }
        o.push_str("</table>\n");
    }
    o.push_str("<h2>Volumes</h2><table><tr><th>Volume</th><th>Capacity</th><th>Free</th></tr>\n");
    for v in r.volumes {
        let size = |b: Option<u64>| b.map_or("not known".to_string(), format_size);
        let away = match v.state {
            VolumeState::Connected => "",
            _ => " <span class=\"soft\">(not connected)</span>",
        };
        let name = v.label.as_deref().unwrap_or(&v.volume_id);
        let _ = writeln!(
            o,
            "<tr><td class=\"path\">{}{away}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
            escape(name),
            size(v.capacity),
            size(v.free)
        );
    }
    o.push_str("</table>\n<h2>What this round did</h2><ul>\n");
    for line in r.log {
        let _ = writeln!(o, "<li>{}</li>", escape(line));
    }
    o.push_str("</ul></body></html>\n");
    o
}

/// Always with a `/` at the start.
fn shown(volumes: &[VolumeStatus], c: &CopyRow) -> String {
    let volume = volumes.iter().find(|v| v.volume_id == c.volume_id);
    paths::on_nas(volume, &c.path).unwrap_or_else(|| format!("/{}", c.path))
}

fn csv(d: &DuplicateReport, volumes: &[VolumeStatus]) -> String {
    let field = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    // The mark tells Excel that the text is UTF-8.
    let mut o = String::from(
        "\u{feff}group,kind,certain,role,volume,path,bytes,files,\
         copies,frees_at_least,frees_at_most,on_other_disks\r\n",
    );
    for (group, i) in d.items.iter().enumerate() {
        for c in &i.paths {
            let _ = write!(
                o,
                "{},{},{},{},{},{},{},{},{},{},{},{}\r\n",
                group + 1,
                match i.kind {
                    ItemKind::Folder => "folder",
                    ItemKind::File => "file",
                },
                if i.confirmed { "yes" } else { "likely" },
                match c.role {
                    Role::Kept => "stays",
                    Role::Extra => "extra",
                    Role::OtherVolume => "other disk",
                },
                field(&c.volume_id),
                field(&shown(volumes, c)),
                i.bytes,
                i.files,
                i.copies,
                i.low,
                i.high,
                i.other_volumes
            );
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CopyRow, DuplicateItem};

    fn report(path: &str) -> DuplicateReport {
        let copy = |role| CopyRow {
            volume_id: "v".into(),
            path: path.into(),
            role,
            reference: false,
        };
        DuplicateReport {
            file_groups: 1,
            items: vec![DuplicateItem {
                kind: ItemKind::File,
                confirmed: false,
                bytes: 5,
                files: 1,
                low: 0,
                high: 5,
                other_volumes: 0,
                copies: 2,
                paths: vec![copy(Role::Kept), copy(Role::Extra)],
            }],
            ..DuplicateReport::default()
        }
    }

    // Every estimate has a low and a high figure and says how it was made.
    #[test]
    fn the_figures_come_with_their_range_and_method() {
        let mut duplicates = report("a");
        (duplicates.low, duplicates.high) = (1 << 20, 3 << 20);
        duplicates.method = "by hand & eye".into();
        duplicates.items[0].other_volumes = 7 << 20;
        let html = page(&Report {
            at: LocalTime::default(),
            log: &[],
            volumes: &[],
            duplicates: &duplicates,
            reference: &ReferenceReport::default(),
        });
        let both = format!("{} to {}", format_size(1 << 20), format_size(3 << 20));
        assert!(html.contains(&both), "{html}");
        assert!(html.contains("by hand &amp; eye"));
        assert!(html.contains(&format_size(7 << 20)));
    }

    #[test]
    fn names_from_a_disk_are_text_and_nothing_else() {
        let duplicates = report("=cmd|<script>alert(\"1\")</script>");
        let html = page(&Report {
            at: LocalTime::default(),
            log: &["a <b> folder".to_string()],
            volumes: &[],
            duplicates: &duplicates,
            reference: &ReferenceReport::default(),
        });
        assert!(!html.contains("<script") && !html.contains("<b>"));
        assert!(html.contains("/=cmd|&lt;script&gt;alert(&quot;1&quot;)"));
        let csv = csv(&duplicates, &[]);
        let line = csv.lines().nth(2).unwrap();
        let want =
            "1,file,likely,extra,\"v\",\"/=cmd|<script>alert(\"\"1\"\")</script>\",5,1,2,0,5,0";
        assert_eq!(line, want);
    }
}
