//! The pages about songs, documents and what may be tidied up. Each row is one file, those
//! that belong together one after the other, the best or newest first.

use std::path::PathBuf;

use super::{counted, left, name_of, right, text, AppController, AppEffect, Page};
use crate::show::ShowAction;
use crate::table::{format_size, Cell, Row, Table};
use crate::{
    Care, Finding, JunkRow, Kin, Related, RelatedRow, Relation, SongFacts, SongFolder, SortedRow,
    VolumeState,
};

/// Files listed on one page; the status line has the figures of all.
const SHOWN: usize = 3000;

/// The music folders the user wants to sort out, and those to compare them with. With none of the
/// second kind it is everything outside the first.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Sorting {
    messy: Vec<SongFolder>,
    tidy: Vec<SongFolder>,
}

fn kin(k: Kin) -> &'static str {
    match k {
        Kin::Unsure => "Maybe the same",
        Kin::OtherName => "Sounds the same, other name",
        Kin::PartOf => "Shorter or longer",
        Kin::OtherMix => "Another mix",
    }
}

fn finding(f: Finding) -> &'static str {
    match f {
        Finding::Better => "Better one there",
        Finding::AsGood => "As good there",
        Finding::TwiceHere => "Twice in these folders",
        Finding::Worse => "Only worse there",
        Finding::Unsure => "Maybe there",
        Finding::OtherVersion => "Other version there",
        Finding::Nowhere => "Not there",
    }
}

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

fn folder_of(key: &str) -> Option<SongFolder> {
    let (volume, path) = key.split_once('|')?;
    Some((volume.to_string(), path.to_string()))
}

/// The key of a row with two songs.
fn pair(r: &RelatedRow) -> String {
    format!("{}|{}", r.one.key, r.other.key)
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

    /// The music folder that is selected.
    pub(super) fn chosen_folder(&self) -> Option<SongFolder> {
        folder_of(self.selected.get(&self.listing())?)
    }

    pub(super) fn choose_folder(&mut self, messy: bool) {
        let Some(folder) = self.chosen_folder() else {
            return;
        };
        let Sorting { messy: a, tidy: b } = &mut self.sorting;
        let (to, from) = if messy { (a, b) } else { (b, a) };
        from.retain(|f| *f != folder);
        match to.iter().position(|f| *f == folder) {
            Some(at) => drop(to.remove(at)),
            None => to.push(folder),
        }
        self.ask_to_sort();
    }

    /// Sort out these folders, by the keys of their rows.
    pub fn sort_out(&mut self, messy: &[String], tidy: &[String]) {
        let of = |keys: &[String]| keys.iter().filter_map(|k| folder_of(k)).collect::<Vec<_>>();
        let new = Sorting {
            messy: of(messy),
            tidy: of(tidy),
        };
        if new != self.sorting {
            self.sorting = new;
            self.ask_to_sort();
        }
    }

    pub(super) fn ask_to_sort(&mut self) {
        let Sorting { messy, tidy } = self.sorting.clone();
        match messy.is_empty() {
            true => self.data.sorted.clear(),
            false => self.ask(ShowAction::SortOut { messy, tidy }),
        }
    }

    pub(super) fn chosen_songs(&self) -> Option<&RelatedRow> {
        let key = self.selected.get(&self.listing())?;
        let mut rows = self.data.songs.related.iter();
        rows.find(|r| pair(r) == *key)
    }

    pub(super) fn answer_songs(&mut self, same: bool) {
        if let Some(row) = self.chosen_songs() {
            let (one, other) = (row.one.key.clone(), row.other.key.clone());
            self.ask(ShowAction::Answer { one, other, same });
        }
    }

    pub(super) fn song_versions_table(&self) -> Table {
        let place = |r: &Related| {
            let first = r.files.first();
            let more = r.files.len().saturating_sub(1);
            let at = first.map_or(String::new(), |f| self.place(&f.volume_id, &f.path));
            match more {
                0 => at,
                n => format!("{at} (and {} more)", counted(n as u64, "file")),
            }
        };
        let named = |r: &Related| {
            let name = r.files.first().map_or("", |f| name_of(&f.path));
            r.facts.title.clone().unwrap_or_else(|| name.to_string())
        };
        let row = |r: &RelatedRow| Row {
            key: pair(r),
            cells: vec![
                text(if r.open { "Please say" } else { "" }),
                text(kin(r.kin)),
                text(named(&r.one)),
                text(named(&r.other)),
                text(r.one.facts.artist.clone().unwrap_or_default()),
                text(length(r.one.facts.duration_ms)),
                text(length(r.other.facts.duration_ms)),
                text(format!("{}% and {}%", r.of_one, r.of_other)),
                text(format!("{}%", r.fit)),
                text(place(&r.one)),
                text(place(&r.other)),
            ],
        };
        Table {
            columns: vec![
                left("Question", 12),
                left("Compared", 28),
                left("One song", 34),
                left("Other song", 34),
                left("Artist", 22),
                right("Length", 8),
                right("Other length", 13),
                right("In the other", 15),
                right("Agreement", 11),
                left("One file", 60),
                left("Other file", 60),
            ],
            rows: self
                .data
                .songs
                .related
                .iter()
                .take(SHOWN)
                .map(row)
                .collect(),
        }
    }

    pub(super) fn sorted_table(&self) -> Table {
        let row = |r: &SortedRow| {
            let (place, facts) = r
                .other
                .as_ref()
                .map_or((String::new(), None), |(f, facts)| {
                    (self.place(&f.volume_id, &f.path), Some(facts))
                });
            Row {
                key: key(&r.file.volume_id, &r.file.path),
                cells: vec![
                    text(name_of(&r.file.path)),
                    text(finding(r.finding)),
                    text(quality(&r.facts)),
                    text(facts.map_or(String::new(), quality)),
                    text(length(r.facts.duration_ms)),
                    Cell::Size(Some(r.file.bytes)),
                    text(self.place(&r.file.volume_id, &r.file.path)),
                    text(place),
                ],
            }
        };
        Table {
            columns: vec![
                left("Song", 34),
                left("Compared", 24),
                left("Quality", 24),
                left("Quality there", 24),
                right("Length", 8),
                right("Size", 11),
                left("File", 66),
                left("The other one", 66),
            ],
            rows: self.data.sorted.iter().take(SHOWN * 4).map(row).collect(),
        }
    }

    pub(super) fn music_folders_table(&self) -> Table {
        let row = |f: &crate::MusicFolderRow| Row {
            key: key(&f.volume_id, &f.path),
            cells: vec![
                text(self.place(&f.volume_id, &f.path)),
                text({
                    let here = |all: &[SongFolder]| {
                        all.iter().any(|(v, p)| *v == f.volume_id && *p == f.path)
                    };
                    match (here(&self.sorting.messy), here(&self.sorting.tidy)) {
                        (true, _) => "Sort out",
                        (_, true) => "Compare with",
                        _ => "",
                    }
                }),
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
                left("Chosen", 14),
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
            Page::SongVersions if !songs.related.is_empty() => {
                let open = songs.related.iter().filter(|r| r.open).count();
                let all = counted(songs.related.len() as u64, "pair");
                Some(format!("{all} of versions, {open} of them for you to say"))
            }
            Page::SortOut if !self.data.sorted.is_empty() => {
                let mut sums: std::collections::BTreeMap<Finding, (u64, u64)> = Default::default();
                for r in &self.data.sorted {
                    let sum = sums.entry(r.finding).or_default();
                    *sum = (sum.0 + 1, sum.1 + r.file.bytes);
                }
                let one = |(f, (n, bytes)): (&Finding, &(u64, u64))| {
                    format!("{}: {n} ({})", finding(*f), format_size(*bytes))
                };
                Some(sums.iter().map(one).collect::<Vec<_>>().join(", "))
            }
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
        let songs = self.chosen_songs().and_then(|r| r.one.files.first());
        let songs = songs.filter(|_| self.page == Page::SongVersions);
        let song = songs.map(|f| key(&f.volume_id, &f.path));
        let path = song.as_ref().or(row).and_then(|key| {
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
