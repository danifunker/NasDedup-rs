//! Finding every copy of something by its name, and what is on one disk only.

use std::fmt::Write;

use nasdedup_core::{only, Db};

use super::home::{first, line, press, Act, Control, Line, Screen, Step};
use super::{counted, left, right, text, AppController};
use crate::show::ShowAction;
use crate::table::{format_size, Cell, Row, Table};
use crate::{Failure, Found, FoundCopy};

/// What is listed of one search.
pub const HITS: usize = 200;

impl AppController {
    fn at(&self, c: &FoundCopy) -> String {
        self.place(&c.volume_id, &c.path)
    }

    /// What a search found, a row for each place, those of one content together.
    pub fn search_table(&self, found: &Found) -> Table {
        let mut rows = Vec::new();
        for (n, h) in found.hits.iter().enumerate() {
            let mut add = |place: String, inside: &str, at| {
                rows.push(Row {
                    key: format!("{n}/{}", rows.len()),
                    cells: vec![
                        text(h.name.clone()),
                        Cell::Count(h.count),
                        Cell::Size(Some(h.bytes)),
                        text(place),
                        text(inside.to_string()),
                        Cell::Time(at),
                    ],
                });
            };
            for c in &h.copies {
                add(self.at(c), "", c.changed_at);
            }
            for (c, path) in &h.inside {
                add(self.at(c), path, c.changed_at);
            }
        }
        Table {
            columns: vec![
                left("Name", 36),
                right("Copies", 8),
                right("Size", 11),
                left("Where", 80),
                left("Inside it", 50),
                left("Changed", 18),
            ],
            rows,
        }
    }

    /// What a search found, in a sentence.
    pub fn found_words(&self, found: &Found) -> String {
        if found.hits.is_empty() {
            return "Nothing by that name is in the index.".into();
        }
        let copies: u64 = found.hits.iter().map(|h| h.count).sum();
        let more = if found.more {
            ", and there are more"
        } else {
            ""
        };
        format!(
            "{} in {}{more}",
            counted(found.hits.len() as u64, "file"),
            counted(copies, "place")
        )
    }

    pub(super) fn only_table(&self) -> Table {
        let row = |f: &crate::OnlyFolder| Row {
            key: super::cleaning::key(&f.volume_id, &f.path),
            cells: vec![
                text(self.place(&f.volume_id, &f.path)),
                Cell::Size(Some(f.certain.bytes)),
                Cell::Count(f.certain.files),
                Cell::Size(Some(f.maybe.bytes)),
                Cell::Count(f.maybe.files),
            ],
        };
        Table {
            columns: vec![
                left("Folder", 80),
                right("Only here", 11),
                right("Files", 9),
                right("Not compared yet", 17),
                right("Files", 9),
            ],
            rows: self.data.only.folders.iter().map(row).collect(),
        }
    }

    pub(super) fn damaged_table(&self) -> Table {
        let row = |d: &crate::DamagedFile| {
            let good: Vec<String> = d
                .good
                .iter()
                .map(|c| self.place(&c.volume_id, &c.path))
                .collect();
            Row {
                key: super::cleaning::key(&d.volume_id, &d.path),
                cells: vec![
                    text(self.place(&d.volume_id, &d.path)),
                    text(match d.readable {
                        true => "Its contents changed",
                        false => "Cannot be read",
                    }),
                    Cell::Time(Some(d.found_at)),
                    Cell::Size(Some(d.bytes)),
                    text(match good.is_empty() {
                        true => "None known".to_string(),
                        false => good.join("; "),
                    }),
                ],
            }
        };
        Table {
            columns: vec![
                left("File", 70),
                left("What is wrong", 22),
                left("Found", 18),
                right("Size", 11),
                left("A good copy", 80),
            ],
            rows: self.data.damaged.iter().map(row).collect(),
        }
    }

    pub(super) fn only_status(&self) -> Option<String> {
        let r = &self.data.only;
        let mut out = format!(
            "{} on one disk only, {}",
            counted(r.certain.files, "file"),
            format_size(r.certain.bytes)
        );
        if r.maybe.files > 0 {
            out.push_str(&format!(
                "; {} not compared yet",
                counted(r.maybe.files, "file")
            ));
        }
        (r.certain.files + r.maybe.files > 0).then_some(out)
    }

    /// Every file that is on one disk only, for a spreadsheet, at most `limit`.
    pub fn only_csv(&self, limit: usize) -> Result<String, Failure> {
        let mut out = String::from("\u{feff}path,bytes,changed,copies_on_that_disk,certain\r\n");
        let mut n = 0;
        only::files(&Db::open(&self.db)?, &mut |f| {
            let mut path = self.place(&f.volume_id, &f.path);
            // A spreadsheet takes a text that begins so for a formula.
            if path.starts_with(['=', '+', '-', '@', '\t', '\r']) {
                path.insert(0, '/');
            }
            let changed = f.changed_at.map(|t| crate::local_time_at(t).to_string());
            let _ = write!(
                out,
                "\"{}\",{},{},{},{}\r\n",
                path.replace('"', "\"\""),
                f.bytes,
                changed.unwrap_or_default(),
                f.copies,
                if f.certain { "yes" } else { "not compared yet" }
            );
            n += 1;
            Ok(n < limit)
        })?;
        Ok(out)
    }

    // --- the search of the desktop app --------------------------------------

    pub(super) fn search_screen(&self) -> Screen {
        let mut go = first("Search", Act::SearchNow);
        go.enabled = self.loading == 0;
        Screen {
            title: "Search".into(),
            about: match &self.found {
                Some(found) => self.found_words(found),
                None => "Find every copy of something by its name, whatever the other copies are \
                         called."
                    .into(),
            },
            table: true,
            lines: vec![
                Line {
                    control: Control::Field(self.wanted.clone()),
                    ..line("Name", "")
                },
                line("Look inside archives and disk images too", "")
                    .with(Control::Tick(self.inside), Act::SearchInside),
            ],
            buttons: vec![go, press("Back", Act::Home)],
            ..Screen::default()
        }
    }

    pub(super) fn open_search(&mut self) {
        self.home.step = Step::Search;
    }

    pub(super) fn search_now(&mut self) {
        self.ask(ShowAction::Search {
            text: self.wanted.clone(),
            inside: self.inside,
            limit: HITS,
        });
    }
}
