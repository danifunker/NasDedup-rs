//! Files that may be the same work beside each other, for a person who looks at them or listens
//! before deciding: what is told of each, and what the user can say.

use std::path::PathBuf;

use super::alike::{length, picture, quality, shot, taken, tracks};
use super::cleaning::key;
use super::{name_of, AppController, Page};
use crate::table::format_size;
use crate::{AlikePlace, PhotoFacts, SongFacts, VideoFacts};

/// How a file can be looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Sound,
    Video,
    Picture,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BesideFile {
    pub kind: MediaKind,
    pub volume_id: String,
    pub path: String,
    pub name: String,
    /// Its path as the user knows it.
    pub shown: String,
    /// It would stay, being the best.
    pub best: bool,
    pub facts: Vec<(&'static str, String)>,
    /// How long it plays, if it does.
    pub seconds: u64,
    /// The key of its row, when it may go on a cleanup list.
    pub offered: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Beside {
    pub title: String,
    pub files: Vec<BesideFile>,
    /// For the user to say whether the two are the same: what an answer knows them by.
    pub question: Option<(String, String)>,
}

/// What is said of a file, and how many seconds it plays.
type Told = (Vec<(&'static str, String)>, u64);

/// Files shown at most.
const MOST: usize = 12;

fn row(facts: &mut Vec<(&'static str, String)>, what: &'static str, value: String) {
    if !value.is_empty() {
        facts.push((what, value));
    }
}

fn of_song(f: &SongFacts) -> Told {
    let mut out = Vec::new();
    row(&mut out, "Title", f.title.clone().unwrap_or_default());
    row(&mut out, "Artist", f.artist.clone().unwrap_or_default());
    row(&mut out, "Album", f.album.clone().unwrap_or_default());
    row(&mut out, "Length", length(f.duration_ms));
    row(&mut out, "Quality", quality(f));
    (out, f.duration_ms / 1000)
}

fn of_video(f: &VideoFacts) -> Told {
    let mut out = Vec::new();
    row(&mut out, "Length", length(f.duration_ms));
    row(&mut out, "Picture", picture(f));
    row(&mut out, "Sound", tracks(f));
    (out, f.duration_ms / 1000)
}

fn of_photo(f: &PhotoFacts) -> Told {
    let mut out = Vec::new();
    row(&mut out, "Size", shot(f));
    row(&mut out, "Taken", taken(f));
    row(&mut out, "Camera", f.camera.clone().unwrap_or_default());
    row(
        &mut out,
        "Edited with",
        f.edited_with.clone().unwrap_or_default(),
    );
    (out, 0)
}

impl AppController {
    /// The files of a row of the pages about songs, videos and pictures, the best first; or the two
    /// of a row about versions. `None` for any other row.
    pub fn beside(&self, page: Page, row: &str) -> Option<Beside> {
        use MediaKind::*;
        let d = &self.data;
        let has = |p: &AlikePlace| key(&p.volume_id, &p.path) == row;
        let pair = |one: &str, other: &str| row == format!("{one}|{other}");
        let mut out = match page {
            Page::Songs => {
                let mut all = d.songs.rows.iter();
                let s = all.find(|s| s.versions.iter().any(|v| has(&v.file)))?;
                let files = s.versions.iter();
                let files = files.map(|v| self.file(Sound, &v.file, of_song(&v.facts)));
                (s.title.clone(), files.collect::<Vec<_>>(), None)
            }
            Page::Videos => {
                let mut all = d.videos.rows.iter();
                let s = all.find(|s| s.versions.iter().any(|v| has(&v.file)))?;
                let files = s.versions.iter();
                let files = files.map(|v| self.file(Video, &v.file, of_video(&v.facts)));
                (s.title.clone(), files.collect(), None)
            }
            Page::Photos => {
                let mut all = d.photos.rows.iter();
                let s = all.find(|s| s.versions.iter().any(|v| has(&v.file)))?;
                let files = s.versions.iter();
                let files = files.map(|v| self.file(Picture, &v.file, of_photo(&v.facts)));
                (s.title.clone(), files.collect(), None)
            }
            Page::SongVersions => {
                let mut all = d.songs.related.iter();
                let r = all.find(|r| pair(&r.one.key, &r.other.key))?;
                let files = [&r.one, &r.other].map(|v| (v.files.first(), of_song(&v.facts)));
                self.two(Sound, files, (&r.one.key, &r.other.key))?
            }
            Page::VideoVersions => {
                let mut all = d.videos.related.iter();
                let r = all.find(|r| pair(&r.one.key, &r.other.key))?;
                let files = [&r.one, &r.other].map(|v| (v.files.first(), of_video(&v.facts)));
                self.two(Video, files, (&r.one.key, &r.other.key))?
            }
            Page::PhotoVersions => {
                let mut all = d.photos.related.iter();
                let r = all.find(|r| pair(&r.one.key, &r.other.key))?;
                let files = [&r.one, &r.other].map(|v| (v.files.first(), of_photo(&v.facts)));
                self.two(Picture, files, (&r.one.key, &r.other.key))?
            }
            Page::SortOut => {
                let of = |kind, file: &AlikePlace, facts, other: Option<(&AlikePlace, _)>| {
                    let mut files = Vec::new();
                    files.extend(other.map(|(place, facts)| self.file(kind, place, facts)));
                    files.push(self.file(kind, file, facts));
                    (name_of(&file.path).to_string(), files, None)
                };
                let s = &d.sorted;
                if let Some(r) = s.songs.iter().find(|r| has(&r.file)) {
                    let other = r.other.as_ref().map(|(p, f)| (p, of_song(f)));
                    of(Sound, &r.file, of_song(&r.facts), other)
                } else if let Some(r) = s.videos.iter().find(|r| has(&r.file)) {
                    let other = r.other.as_ref().map(|(p, f)| (p, of_video(f)));
                    of(Video, &r.file, of_video(&r.facts), other)
                } else {
                    let r = s.photos.iter().find(|r| has(&r.file))?;
                    let other = r.other.as_ref().map(|(p, f)| (p, of_photo(f)));
                    of(Picture, &r.file, of_photo(&r.facts), other)
                }
            }
            _ => return None,
        };
        // The row that was chosen is always among them.
        if let Some(at) = out.1.iter().position(|f| key(&f.volume_id, &f.path) == row) {
            if at >= MOST {
                out.1.swap(MOST - 1, at);
            }
        }
        out.1.truncate(MOST);
        let (title, mut files, question) = out;
        let offered = self.offered_on(page);
        for (i, f) in files.iter_mut().enumerate() {
            f.best = i == 0 && question.is_none();
            f.offered = Some(key(&f.volume_id, &f.path)).filter(|k| offered.contains_key(k));
        }
        Some(Beside {
            title,
            files,
            question,
        })
    }

    #[allow(clippy::type_complexity)]
    fn two(
        &self,
        kind: MediaKind,
        files: [(Option<&AlikePlace>, Told); 2],
        keys: (&str, &str),
    ) -> Option<(String, Vec<BesideFile>, Option<(String, String)>)> {
        let all = files.into_iter();
        let files: Option<Vec<BesideFile>> = all
            .map(|(place, facts)| Some(self.file(kind, place?, facts)))
            .collect();
        let files = files?;
        let title = files[0].name.clone();
        Some((title, files, Some((keys.0.to_string(), keys.1.to_string()))))
    }

    fn file(&self, kind: MediaKind, place: &AlikePlace, (mut facts, seconds): Told) -> BesideFile {
        row(&mut facts, "File size", format_size(place.bytes));
        if place.title > 0 {
            row(&mut facts, "On the disc", format!("title {}", place.title));
        }
        BesideFile {
            kind,
            volume_id: place.volume_id.clone(),
            path: place.path.clone(),
            name: name_of(&place.path).to_string(),
            shown: self.place(&place.volume_id, &place.path),
            best: false,
            facts,
            seconds,
            offered: None,
        }
    }
}

// --- for a desktop app ------------------------------------------------------

/// Two files for the user to look at, and what can be pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub title: String,
    pub files: Vec<LookFile>,
    /// Whether the two are the same is the user's to say.
    pub question: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookFile {
    pub name: String,
    pub shown: String,
    pub best: bool,
    pub facts: Vec<(&'static str, String)>,
    /// Where it is, when it is reached from here; `open` when a program may be given it.
    pub reveal: Option<PathBuf>,
    pub open: Option<PathBuf>,
    /// What opening does: `Play` or `Open`.
    pub verb: &'static str,
    pub can_pick: bool,
}

/// What the user pressed there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Looked {
    /// Put this file on the cleanup list.
    Pick(usize),
    Same,
    Different,
}

impl AppController {
    fn chosen_beside(&self) -> Option<Beside> {
        let row = self.selected.get(&self.listing())?;
        self.beside(self.page, row)
    }

    pub(super) fn can_look(&self) -> bool {
        matches!(
            self.page,
            Page::Songs
                | Page::SongVersions
                | Page::Videos
                | Page::VideoVersions
                | Page::Photos
                | Page::PhotoVersions
                | Page::SortOut
        )
    }

    /// The best file and the selected one; of the best, the one after it.
    fn two_to_look_at(&self) -> Option<(Beside, Vec<BesideFile>)> {
        let row = self.selected.get(&self.listing())?;
        let b = self.chosen_beside()?;
        let mut files = b.files.clone().into_iter();
        let first = files.next()?;
        let rest: Vec<BesideFile> = files.collect();
        let own = |f: &&BesideFile| key(&f.volume_id, &f.path) == *row;
        let other = rest.iter().find(own).or(rest.first()).cloned();
        Some((b, std::iter::once(first).chain(other).collect()))
    }

    pub(super) fn look(&self) -> Option<Look> {
        let (b, files) = self.two_to_look_at()?;
        let file = |f: BesideFile| {
            let at = self.reached(&f.volume_id, &f.path);
            LookFile {
                name: f.name,
                shown: f.shown,
                best: f.best,
                facts: f.facts,
                open: at.clone().filter(|_| !super::review::runs(&f.path)),
                reveal: at,
                verb: match f.kind {
                    MediaKind::Picture => "Open",
                    _ => "Play",
                },
                can_pick: f.offered.is_some(),
            }
        };
        Some(Look {
            title: b.title,
            files: files.into_iter().map(file).collect(),
            question: b.question.is_some(),
        })
    }

    pub(super) fn looked(&mut self, what: Looked) {
        match what {
            Looked::Same => self.answer_songs(true),
            Looked::Different => self.answer_songs(false),
            Looked::Pick(i) => {
                let files = self.two_to_look_at();
                let chosen = files.and_then(|(_, f)| f.into_iter().nth(i)?.offered);
                if let Some(row) = chosen {
                    let wanted = self.wanted(self.page, Some(&[row]));
                    self.add_to_list(wanted);
                }
            }
        }
    }
}
