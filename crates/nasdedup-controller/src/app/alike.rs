//! The pages about songs, videos, pictures, documents and what may be tidied up. Each row is one file, those
//! that belong together one after the other, the best or newest first.

use std::path::PathBuf;

use super::cleaning::{junk_key, key};
use super::{counted, left, name_of, right, text, AppController, AppEffect, Page};
use crate::show::ShowAction;
use crate::table::{format_size, Cell, Row, Table};
use crate::{
    Care, Finding, FolderRow, JunkRow, Kin, Media, MediaFolder, PhotoFacts, PhotoKin, PhotoPair,
    Related, RelatedPhoto, RelatedRow, RelatedVideo, Relation, SongFacts, SortedRow, VideoFacts,
    VideoKin, VideoPair, VideoSound, VolumeState,
};

/// Files listed on one page; the status line has the figures of all.
const SHOWN: usize = 3000;

/// The folders the user wants to sort out, and those to compare them with. With none of the
/// second kind it is everything outside the first.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Sorting {
    messy: Vec<MediaFolder>,
    tidy: Vec<MediaFolder>,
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
        Finding::OtherLanguage => "There in another language",
        Finding::Unsure => "Maybe there",
        Finding::OtherVersion => "Other version there",
        Finding::Nowhere => "Not there",
    }
}

/// `FLAC, 44.1 kHz, 16 bits` or `MP3, about 192 kbps`.
pub(super) fn quality(f: &SongFacts) -> String {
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

pub(super) fn length(ms: u64) -> String {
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

/// `1080p HEVC, 2.4 Mbit/s`.
pub(super) fn picture(f: &VideoFacts) -> String {
    let lines = [2160, 1440, 1080, 720, 576, 480, 360, 240];
    let near = lines.into_iter().find(|l| f.lines() * 100 >= l * 92);
    let size = near.map_or(format!("{}x{}", f.width, f.height), |l| format!("{l}p"));
    let hdr = if f.hdr { " HDR" } else { "" };
    let mbit = f.kbps as f64 / 1000.0;
    format!("{size}{hdr} {}, {mbit:.1} Mbit/s", f.codec)
}

/// `eng AC-3 5.1, eng AAC stereo (Commentary)`; a track that does not say its language is `?`.
pub(super) fn tracks(f: &VideoFacts) -> String {
    let one = |s: &VideoSound| {
        let channels = match s.channels {
            0 => String::new(),
            1 => " mono".into(),
            2 => " stereo".into(),
            6 => " 5.1".into(),
            8 => " 7.1".into(),
            n => format!(" {n} channels"),
        };
        let title = s
            .title
            .as_ref()
            .map_or(String::new(), |t| format!(" ({t})"));
        let language = s.language.as_deref().unwrap_or("?");
        format!("{language} {}{channels}{title}", s.codec)
    };
    match f.sounds.is_empty() {
        true => "no sound".into(),
        false => f.sounds.iter().map(one).collect::<Vec<_>>().join(", "),
    }
}

/// `4032 x 3024 HEIC`, with what else says how good it is.
pub(super) fn shot(f: &PhotoFacts) -> String {
    let mut out = format!("{} x {} {}", f.width, f.height, f.format);
    if let Some(quality) = f.quality {
        out.push_str(&format!(" {quality}%"));
    }
    if f.grey {
        out.push_str(", grey");
    }
    out
}

/// By the camera's own clock.
pub(super) fn taken(f: &PhotoFacts) -> String {
    f.taken_at().unwrap_or_default()
}

/// The languages of the subtitles, each once.
fn subtitles(f: &VideoFacts) -> String {
    let mut all: Vec<&str> = Vec::new();
    for l in f
        .subtitles
        .iter()
        .map(|l| if l.is_empty() { "?" } else { l })
    {
        if !all.contains(&l) {
            all.push(l);
        }
    }
    all.join(", ")
}

fn folder_of(key: &str) -> Option<MediaFolder> {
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
                text(self.shown(&v.file)),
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

    /// The folder that is selected.
    pub(super) fn chosen_folder(&self) -> Option<MediaFolder> {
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
            true => self.data.sorted = Default::default(),
            false => self.ask(ShowAction::SortOut { messy, tidy }),
        }
    }

    /// The two songs or videos of the selected row, by what an answer knows them by.
    pub(super) fn chosen_pair(&self) -> Option<(String, String)> {
        let (one, other) = self.selected.get(&self.listing())?.split_once('|')?;
        Some((one.to_string(), other.to_string()))
    }

    pub(super) fn answer_songs(&mut self, same: bool) {
        if let Some((one, other)) = self.chosen_pair() {
            self.ask(ShowAction::Answer { one, other, same });
        }
    }

    pub(super) fn videos_table(&self) -> Table {
        let all = self.data.videos.rows.iter();
        let all = all.flat_map(|film| film.versions.iter().enumerate().map(move |v| (film, v)));
        let row = |(film, (n, v)): (&crate::VideoRow, (usize, &crate::VideoVersion))| Row {
            key: key(&v.file.volume_id, &v.file.path),
            cells: vec![
                text(film.title.clone()),
                text(match (n, v.copy, v.extra) {
                    (0, _, _) => "Best version",
                    _ if v.file.title > 0 => "On a disc",
                    (_, true, _) => "The same file",
                    (_, _, true) => "Extra copy",
                    _ if v.own.is_empty() => "Better picture or sound",
                    _ => "Has something of its own",
                }),
                text(v.own.join(", ")),
                text(picture(&v.facts)),
                text(tracks(&v.facts)),
                text(length(v.facts.duration_ms)),
                Cell::Size(Some(v.file.bytes)),
                text(self.shown(&v.file)),
                text(subtitles(&v.facts)),
            ],
        };
        Table {
            columns: vec![
                left("Film or episode", 40),
                left("Compared", 24),
                left("Not in the best", 26),
                left("Picture", 28),
                left("Sound tracks", 40),
                right("Length", 8),
                right("Size", 11),
                left("File", 80),
                left("Subtitles", 30),
            ],
            rows: all.take(SHOWN).map(row).collect(),
        }
    }

    pub(super) fn video_versions_table(&self) -> Table {
        let place = |r: &RelatedVideo| self.first_of(&r.files);
        let row = |r: &VideoPair| Row {
            key: format!("{}|{}", r.one.key, r.other.key),
            cells: vec![
                text(if r.open { "Please say" } else { "" }),
                text(match r.kin {
                    VideoKin::Unsure => "Maybe the same",
                    VideoKin::PartOf => "Shorter or longer",
                    VideoKin::InPart => "Partly the same",
                }),
                text(place(&r.one)),
                text(place(&r.other)),
                text(length(r.one.facts.duration_ms)),
                text(length(r.other.facts.duration_ms)),
                text(format!("{}% and {}%", r.of_one, r.of_other)),
                text(picture(&r.one.facts)),
                text(picture(&r.other.facts)),
            ],
        };
        Table {
            columns: vec![
                left("Question", 12),
                left("Compared", 20),
                left("One file", 70),
                left("Other file", 70),
                right("Length", 8),
                right("Other length", 13),
                right("In the other", 15),
                left("Picture", 28),
                left("Other picture", 28),
            ],
            rows: self
                .data
                .videos
                .related
                .iter()
                .take(SHOWN)
                .map(row)
                .collect(),
        }
    }

    fn shown(&self, file: &crate::AlikePlace) -> String {
        self.place(&file.volume_id, &file.shown())
    }

    pub(super) fn photos_table(&self) -> Table {
        let all = self.data.photos.rows.iter();
        let all = all.flat_map(|p| p.versions.iter().enumerate().map(move |v| (p, v)));
        let row = |(picture, (n, v)): (&crate::PhotoRow, (usize, &crate::PhotoVersion))| Row {
            key: key(&v.file.volume_id, &v.file.path),
            cells: vec![
                text(picture.title.clone()),
                text(match (n, v.copy, v.extra) {
                    (0, _, _) => "Best version",
                    (_, true, _) => "The same file",
                    (_, _, true) => "Extra copy",
                    _ if v.own.is_empty() => "Larger or finer",
                    _ => "Has something of its own",
                }),
                text(v.own.join(", ")),
                text(shot(&v.facts)),
                text(taken(&v.facts)),
                Cell::Size(Some(v.file.bytes)),
                text(self.shown(&v.file)),
                text(v.facts.camera.clone().unwrap_or_default()),
                text(v.facts.edited_with.clone().unwrap_or_default()),
            ],
        };
        Table {
            columns: vec![
                left("Picture", 30),
                left("Compared", 24),
                left("Not in the best", 26),
                left("Size and format", 24),
                left("Taken", 18),
                right("Size", 11),
                left("File", 80),
                left("Camera", 24),
                left("Edited with", 20),
            ],
            rows: all.take(SHOWN).map(row).collect(),
        }
    }

    pub(super) fn photo_versions_table(&self) -> Table {
        let place = |r: &RelatedPhoto| self.first_of(&r.files);
        let row = |r: &PhotoPair| Row {
            key: format!("{}|{}", r.one.key, r.other.key),
            cells: vec![
                text(if r.open { "Please say" } else { "" }),
                text(match r.kin {
                    PhotoKin::Unsure => "Maybe the same",
                    PhotoKin::Edited => "The same shot, edited",
                    PhotoKin::NextShot => "Taken seconds apart",
                }),
                text(place(&r.one)),
                text(place(&r.other)),
                text(format!("{}%", r.alike)),
                text(shot(&r.one.facts)),
                text(shot(&r.other.facts)),
                text(taken(&r.one.facts)),
                text(taken(&r.other.facts)),
            ],
        };
        Table {
            columns: vec![
                left("Question", 12),
                left("Compared", 24),
                left("One file", 66),
                left("Other file", 66),
                right("Alike", 7),
                left("Size and format", 24),
                left("The other's", 24),
                left("Taken", 18),
                left("The other", 18),
            ],
            rows: self
                .data
                .photos
                .related
                .iter()
                .take(SHOWN)
                .map(row)
                .collect(),
        }
    }

    /// The first of some files, and how many more there are.
    fn first_of(&self, files: &[crate::AlikePlace]) -> String {
        let at = files.first().map_or(String::new(), |f| self.shown(f));
        match files.len().saturating_sub(1) {
            0 => at,
            n => format!("{at} (and {} more)", counted(n as u64, "file")),
        }
    }

    pub(super) fn song_versions_table(&self) -> Table {
        let place = |r: &Related| self.first_of(&r.files);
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
        struct Shown<'a> {
            row: (&'a crate::AlikePlace, Finding),
            other: Option<&'a crate::AlikePlace>,
            quality: [String; 2],
            ms: u64,
        }
        fn shown<F>(r: &SortedRow<F>, quality: fn(&F) -> String, ms: u64) -> Shown<'_> {
            let there = r.other.as_ref();
            Shown {
                row: (&r.file, r.finding),
                other: there.map(|(file, _)| file),
                quality: [
                    quality(&r.facts),
                    there.map_or(String::new(), |(_, facts)| quality(facts)),
                ],
                ms,
            }
        }
        let film = |f: &VideoFacts| format!("{}, {}", picture(f), f.languages().join(", "));
        let sorted = &self.data.sorted;
        let songs = sorted
            .songs
            .iter()
            .map(|r| shown(r, quality, r.facts.duration_ms));
        let videos = sorted
            .videos
            .iter()
            .map(|r| shown(r, film, r.facts.duration_ms));
        let photos = sorted.photos.iter().map(|r| shown(r, shot, 0));
        let row = |r: Shown<'_>| {
            let (file, found) = r.row;
            let [here, there] = r.quality;
            Row {
                key: key(&file.volume_id, &file.path),
                cells: vec![
                    text(name_of(&file.path)),
                    text(finding(found)),
                    text(here),
                    text(there),
                    text(match r.ms {
                        0 => String::new(),
                        ms => length(ms),
                    }),
                    Cell::Size(Some(file.bytes)),
                    text(self.shown(file)),
                    text(r.other.map_or(String::new(), |f| self.shown(f))),
                ],
            }
        };
        Table {
            columns: vec![
                left("Name", 34),
                left("Compared", 24),
                left("Quality", 30),
                left("Quality there", 30),
                right("Length", 8),
                right("Size", 11),
                left("File", 66),
                left("The other one", 66),
            ],
            rows: songs
                .chain(videos)
                .chain(photos)
                .take(SHOWN * 4)
                .map(row)
                .collect(),
        }
    }

    /// Those with music, with videos and with pictures, the larger first of each.
    fn media_folders(&self) -> impl Iterator<Item = &FolderRow> {
        let data = &self.data;
        let all = [
            &data.songs.folders,
            &data.videos.folders,
            &data.photos.folders,
        ];
        all.into_iter().flat_map(|f| f.iter().take(SHOWN / 3))
    }

    pub(super) fn media_folders_table(&self) -> Table {
        let row = |f: &FolderRow| Row {
            key: key(&f.volume_id, &f.path),
            cells: vec![
                text(self.place(&f.volume_id, &f.path)),
                text(match f.media {
                    Media::Music => "Music",
                    Media::Videos => "Video",
                    Media::Photos => "Pictures",
                }),
                text({
                    let here = |all: &[MediaFolder]| {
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
                left("Holds", 9),
                left("Chosen", 14),
                right("Works", 8),
                right("As good elsewhere", 18),
                right("Only worse elsewhere", 20),
                right("Only here", 10),
                right("Size", 11),
                left("Not as good elsewhere", 60),
            ],
            rows: self.media_folders().take(SHOWN).map(row).collect(),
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
                text(self.shown(&d.file)),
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
            key: junk_key(j),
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
            Page::Videos if self.data.videos.files > 0 => {
                let v = &self.data.videos;
                Some(format!(
                    "{} looked at. {} in several files; the extra copies take {}",
                    counted(v.files, "video"),
                    counted(v.films, "work"),
                    format_size(v.extra_bytes)
                ))
            }
            Page::VideoVersions if !self.data.videos.related.is_empty() => {
                let all = &self.data.videos.related;
                let open = all.iter().filter(|r| r.open).count();
                let pairs = counted(all.len() as u64, "pair");
                Some(format!(
                    "{pairs} of versions, {open} of them for you to say"
                ))
            }
            Page::Photos if self.data.photos.files > 0 => {
                let p = &self.data.photos;
                Some(format!(
                    "{} looked at. {} in several files; the extra copies take {}",
                    counted(p.files, "picture"),
                    p.pictures,
                    format_size(p.extra_bytes)
                ))
            }
            Page::PhotoVersions if !self.data.photos.related.is_empty() => {
                let all = &self.data.photos.related;
                let open = all.iter().filter(|r| r.open).count();
                let pairs = counted(all.len() as u64, "pair");
                Some(format!(
                    "{pairs} of versions, {open} of them for you to say"
                ))
            }
            Page::SortOut if !self.sorting.messy.is_empty() => {
                let mut sums: std::collections::BTreeMap<Finding, (u64, u64)> = Default::default();
                let sorted = &self.data.sorted;
                let songs = sorted.songs.iter().map(|r| (r.finding, r.file.bytes));
                let videos = sorted.videos.iter().map(|r| (r.finding, r.file.bytes));
                let photos = sorted.photos.iter().map(|r| (r.finding, r.file.bytes));
                for (finding, bytes) in songs.chain(videos).chain(photos) {
                    let sum = sums.entry(finding).or_default();
                    *sum = (sum.0 + 1, sum.1 + bytes);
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
            Page::Only => self.only_status(),
            _ => None,
        }
    }

    /// A double click shows the file or folder where it is, when that is on this computer.
    pub(super) fn show_place(&self) -> Vec<AppEffect> {
        let row = self.selected.get(&self.listing());
        // Of two songs or videos the first is shown.
        let pair = |one: &str, other: &str, key: &str| format!("{one}|{other}") == *key;
        let (songs, videos) = (&self.data.songs.related, &self.data.videos.related);
        let first = row.and_then(|key| match self.page {
            Page::SongVersions => {
                let found = songs.iter().find(|r| pair(&r.one.key, &r.other.key, key));
                found.and_then(|r| r.one.files.first())
            }
            Page::VideoVersions => {
                let found = videos.iter().find(|r| pair(&r.one.key, &r.other.key, key));
                found.and_then(|r| r.one.files.first())
            }
            Page::PhotoVersions => {
                let mut all = self.data.photos.related.iter();
                let found = all.find(|r| pair(&r.one.key, &r.other.key, key));
                found.and_then(|r| r.one.files.first())
            }
            _ => None,
        });
        let scattered = row.and_then(|key| {
            let mut all = self.data.junk.rows.iter().filter(|j| j.scattered);
            let found = all.find(|j| self.page == Page::Junk && junk_key(j) == *key)?;
            Some(super::cleaning::key(&found.volume_id, &found.path))
        });
        let first = first.map(|f| key(&f.volume_id, &f.path)).or(scattered);
        let path = first.as_ref().or(row).and_then(|key| {
            let (volume, path) = key.split_once('|')?;
            self.reached(volume, path)
        });
        path.map(AppEffect::Reveal).into_iter().collect()
    }

    /// Where a file or folder is, when this computer can open it: on a drive of its own, or on
    /// the NAS over the network.
    pub(super) fn reached(&self, volume: &str, path: &str) -> Option<PathBuf> {
        let v = self.volume(volume)?;
        if path.is_empty() {
            return None;
        }
        if v.computer.is_some() {
            return self.on_share(path);
        }
        let mount = v.mount_point.as_deref()?;
        let whole = || super::native(&format!("{}/{path}", mount.trim_end_matches('/')));
        (v.state == VolumeState::Connected).then(|| PathBuf::from(whole()))
    }

    /// A file of the NAS as this system names it on the network.
    fn on_share(&self, path: &str) -> Option<PathBuf> {
        let host = self.hub.as_deref()?;
        let naming = crate::PathNaming {
            style: match cfg!(windows) {
                true => crate::PathStyle::Windows,
                false => crate::PathStyle::Mac,
            },
            server: host.rsplit_once(':').map_or(host, |(h, _)| h).to_string(),
        };
        crate::paths::named(&naming, None, path).map(PathBuf::from)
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
