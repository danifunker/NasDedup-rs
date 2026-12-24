//! The pages about songs, documents and what may be tidied up. Each row is one file, those
//! that belong together one after the other, the best or newest first.

use std::path::PathBuf;

use super::{counted, left, name_of, right, text, AppController, AppEffect, Page};
use crate::table::{format_size, Cell, Row, Table};
use crate::{Care, JunkRow, Relation, SongFacts, VolumeState};

/// Files listed on one page; the status line has the figures of all.
const SHOWN: usize = 3000;

/// `FLAC, 44.1 kHz, 16 bits` or `MP3, about 192 kbps`.
fn quality(f: &SongFacts) -> String {
    let khz = f.sample_rate as f64 / 1000.0;
    if f.lossless {
        let bits = f.bits.map_or(String::new(), |b| format!(", {b} bits"));
        return format!("{}, {khz} kHz{bits}", f.codec);
    }
    let about = if f.vbr { "about " } else { "" };
    let low = match f.sample_rate {
        1..44_100 => format!(", {khz} kHz"),
        _ => String::new(),
    };
    format!("{}, {about}{} kbps{low}", f.codec, f.kbps)
}

fn length(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

fn relation(r: Relation) -> &'static str {
    match r {
        Relation::Best => "Best version",
        Relation::Copy => "The same file",
        Relation::SameSound => "Same sound, other tags",
        Relation::SameRecording => "Sounds the same",
        Relation::SameTitle => "Same title and length",
    }
}

fn some(names: &[String], all: u64) -> String {
    let mut out: Vec<&str> = names.iter().take(4).map(String::as_str).collect();
    let more = (all as usize).saturating_sub(out.len());
    let rest = format!("and {more} more");
    if more > 0 {
        out.push(&rest);
    }
    out.join(", ")
}

/// Its row's key, with which [`AppController::show_place`] finds the file again.
fn key(volume: &str, path: &str) -> String {
    format!("{volume}|{path}")
}

impl AppController {
    pub(super) fn songs_table(&self) -> Table {
        let versions = self.data.songs.rows.iter();
        let versions = versions.flat_map(|song| song.versions.iter().map(move |v| (song, v)));
        let row = |(song, v): (&crate::SongRow, &crate::SongVersion)| Row {
            key: key(&v.file.volume_id, &v.file.path),
            cells: vec![
                text(song.title.clone()),
                text(song.artist.clone()),
                text(relation(v.relation)),
                text(quality(&v.facts)),
                text(length(v.facts.duration_ms)),
                Cell::Size(Some(v.file.bytes)),
                text(self.place(&v.file.volume_id, &v.file.path)),
                text(v.facts.album.clone().unwrap_or_default()),
                text(v.facts.encoder.clone().unwrap_or_default()),
            ],
        };
        Table {
            columns: vec![
                left("Song", 28),
                left("Artist", 22),
                left("Compared", 22),
                left("Quality", 26),
                right("Length", 8),
                right("Size", 11),
                left("File", 70),
                left("Album", 28),
                left("Encoder", 18),
            ],
            rows: versions.take(SHOWN).map(row).collect(),
        }
    }

    pub(super) fn music_folders_table(&self) -> Table {
        let row = |f: &crate::MusicFolderRow| Row {
            key: key(&f.volume_id, &f.path),
            cells: vec![
                text(self.place(&f.volume_id, &f.path)),
                Cell::Count(f.songs),
                Cell::Count(f.covered),
                Cell::Count(f.worse),
                Cell::Count(f.only_here),
                Cell::Size(Some(f.bytes)),
                text(some(&f.not_covered, f.worse + f.only_here)),
            ],
        };
        Table {
            columns: vec![
                left("Folder", 56),
                right("Songs", 8),
                right("As good elsewhere", 18),
                right("Only worse elsewhere", 20),
                right("Only here", 10),
                right("Size", 11),
                left("Not as good elsewhere", 60),
            ],
            rows: self
                .data
                .songs
                .folders
                .iter()
                .take(SHOWN)
                .map(row)
                .collect(),
        }
    }

    pub(super) fn documents_table(&self) -> Table {
        let drafts = self.data.documents.rows.iter().flat_map(|family| {
            let first = family.drafts.first().map(|d| d.file.clone());
            family
                .drafts
                .iter()
                .enumerate()
                .map(move |(i, d)| (i, first.clone(), d))
        });
        let row = |(i, first, d): (usize, Option<crate::AlikePlace>, &crate::Draft)| Row {
            key: key(&d.file.volume_id, &d.file.path),
            cells: vec![
                text(name_of(&d.file.path)),
                text(match (i, d.same_text) {
                    (0, _) => "Newest".to_string(),
                    (_, true) => "Same text".to_string(),
                    _ => format!("{}% the same", d.percent),
                }),
                text(first.map_or(String::new(), |f| name_of(&f.path).to_string())),
                text(d.facts.format.clone()),
                Cell::Count(d.facts.words),
                Cell::Time(d.file.changed_at),
                Cell::Size(Some(d.file.bytes)),
                text(self.place(&d.file.volume_id, &d.file.path)),
                text(d.facts.title.clone().unwrap_or_default()),
                text(d.facts.start.clone()),
            ],
        };
        Table {
            columns: vec![
                left("Name", 34),
                left("Compared", 16),
                left("With", 30),
                left("Format", 16),
                right("Words", 9),
                left("Changed", 18),
                right("Size", 11),
                left("File", 66),
                left("Title", 30),
                left("Begins", 50),
            ],
            rows: drafts.take(SHOWN).map(row).collect(),
        }
    }

    pub(super) fn junk_table(&self) -> Table {
        let row = |j: &JunkRow| Row {
            key: key(&j.volume_id, &j.path),
            cells: vec![
                text(match j.path.is_empty() {
                    true => format!("All over {}", self.volume_name(&j.volume_id)),
                    false => self.place(&j.volume_id, &j.path),
                }),
                text(j.kind.title()),
                Cell::Size(Some(j.bytes)),
                Cell::Count(j.files),
                text(match j.care {
                    Care::MadeAgain => "Made again when needed",
                    Care::LookFirst => "Look first",
                }),
                text(j.why.clone()),
                Cell::Time(j.changed_at),
            ],
        };
        Table {
            columns: vec![
                left("Where", 70),
                left("What", 24),
                right("Size", 11),
                right("Files", 9),
                left("Before removing", 24),
                left("Why it is listed", 32),
                left("Newest file", 18),
            ],
            rows: self.data.junk.rows.iter().take(SHOWN).map(row).collect(),
        }
    }

    /// The figures of all, also of what the page has no room for.
    pub(super) fn alike_status(&self) -> Option<String> {
        let (songs, documents) = (&self.data.songs, &self.data.documents);
        match self.page {
            Page::Songs if songs.files > 0 => Some(format!(
                "{} of music looked at. {} in several versions; all but the best take {}",
                counted(songs.files, "file"),
                counted(songs.songs, "song"),
                format_size(songs.extra_bytes)
            )),
            Page::Documents if documents.files > 0 => {
                let mut out = format!(
                    "{} read, {} much like another",
                    counted(documents.files, "document"),
                    documents.alike
                );
                if documents.without_text > 0 {
                    out.push_str(&format!(", {} without any text", documents.without_text));
                }
                Some(out)
            }
            Page::Junk if !self.data.junk.kinds.is_empty() => {
                let kinds = self.data.junk.kinds.iter();
                let kinds =
                    kinds.map(|(k, bytes, _)| format!("{} {}", k.title(), format_size(*bytes)));
                Some(kinds.collect::<Vec<_>>().join(", "))
            }
            _ => None,
        }
    }

    /// A double click shows the file or folder where it is, when that is on this computer.
    pub(super) fn show_place(&self) -> Vec<AppEffect> {
        let row = self.selected.get(&self.listing());
        let path = row.and_then(|key| {
            let (volume, path) = key.split_once('|')?;
            let v = self.volume(volume).filter(|v| v.computer.is_none())?;
            let mount = v.mount_point.as_deref()?;
            let there = v.state == VolumeState::Connected && !path.is_empty();
            there.then(|| super::native(&format!("{}/{path}", mount.trim_end_matches('/'))))
        });
        path.map(|p| AppEffect::Reveal(PathBuf::from(p)))
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_songs_quality_is_told_in_few_words() {
        let mut f = SongFacts {
            codec: "MP3".into(),
            kbps: 191,
            vbr: true,
            sample_rate: 44_100,
            ..SongFacts::default()
        };
        assert_eq!(quality(&f), "MP3, about 191 kbps");
        (f.sample_rate, f.vbr) = (22_050, false);
        assert_eq!(quality(&f), "MP3, 191 kbps, 22.05 kHz");
        (f.codec, f.lossless, f.bits) = ("FLAC".into(), true, Some(16));
        assert_eq!(quality(&f), "FLAC, 22.05 kHz, 16 bits");
        assert_eq!(
            (length(59_600), length(3_725_000)),
            ("1:00".into(), "1:02:05".into())
        );
    }
}
