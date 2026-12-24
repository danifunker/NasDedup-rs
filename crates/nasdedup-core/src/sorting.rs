//! Folders with songs, videos or pictures against others: what each has that the rest of the index does not
//! ([`FolderRow`]), and file by file whether chosen folders have what is in others ([`sorted`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::alike::{Known, Place};
use crate::db::Db;

const FOLDERS: usize = 5_000;
const NAMED: usize = 100;

/// Something of which one may be better than another.
pub(crate) trait Graded: Clone {
    /// Larger is better.
    fn rank(&self) -> (u64, u64);
    /// As good as another, or better.
    fn as_good_as(&self, other: &Self) -> bool;
    /// Good enough, but without a language the other has.
    fn lacks_language(&self, _other: &Self) -> bool {
        false
    }
}

/// What is looked at in a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Media {
    #[default]
    Music,
    Videos,
    Photos,
}

/// What a folder's songs, videos or pictures are to the rest of the index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRow {
    #[serde(default)]
    pub media: Media,
    pub volume_id: String,
    pub path: String,
    pub files: u64,
    pub bytes: u64,
    /// Songs, films or pictures, however many files each has in the folder.
    pub songs: u64,
    /// Elsewhere as good or better.
    pub covered: u64,
    /// Elsewhere, but only worse.
    pub worse: u64,
    /// Nowhere else.
    pub only_here: u64,
    /// The first of those that are not elsewhere as good.
    pub not_covered: Vec<String>,
}

/// What a file in a folder that is sorted out is to the folders it is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Finding {
    /// There in better quality.
    Better,
    AsGood,
    /// Not there, but a better or the same one is in the folders that are sorted out.
    TwiceHere,
    /// There, but only in worse quality.
    Worse,
    /// As good there, but without a language that this one has.
    OtherLanguage,
    /// It may be there: a question that is not answered.
    Unsure,
    /// Only another version of it is there.
    OtherVersion,
    Nowhere,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortedRow<F> {
    pub file: Place,
    pub facts: F,
    pub finding: Finding,
    /// The best file there that says so.
    pub other: Option<(Place, F)>,
}

/// A folder on a volume.
pub type Folder = (String, String);

/// The folder of the index that is at a path now.
pub fn folder_at(db: &Db, path: &std::path::Path) -> Result<Folder> {
    let missing = |why: String| crate::error::not_found(format!("{}: {why}", path.display()));
    let real = crate::platform::canonical(path).map_err(|e| missing(e.to_string()))?;
    let volume = crate::platform::volume_info(&real)?;
    let stored = volume.relative(&real);
    // By the ID the volume was scanned under, which the user may have chosen.
    let sql = "SELECT d.volume_id FROM dirs d JOIN volumes v ON v.volume_id = d.volume_id
               WHERE d.path = ?1 AND (v.detected_id = ?2 OR (v.detected_id IS NULL AND ?2 IS NULL))";
    let id = db
        .conn
        .query_row(sql, params![stored, volume.volume_id], |r| r.get(0));
    let id = id
        .optional()?
        .ok_or_else(|| missing("not in the index".into()))?;
    Ok((id, stored))
}

pub(crate) fn within(folders: &[Folder], file: &Place) -> bool {
    folders.iter().any(|(volume, path)| {
        let below = || file.path.strip_prefix(path.as_str());
        *volume == file.volume_id
            && (path.is_empty() || below().is_some_and(|r| r.starts_with('/')))
    })
}

/// Files that are the same work, the best first.
pub(crate) type Group<'a, F> = Vec<(&'a Place, &'a F)>;

/// Two that have something to do with each other without being the same.
pub(crate) struct Akin<'a, F> {
    pub unsure: bool,
    pub one: (&'a [Place], &'a F),
    pub other: (&'a [Place], &'a F),
}

/// Go through all files in some folders: are they in the others, and as good there? With no other
/// folders they are compared with everything outside.
pub(crate) fn sorted<F: Graded>(
    groups: &[Group<'_, F>],
    akin: &[Akin<'_, F>],
    all: &[Known<F>],
    messy: &[Folder],
    tidy: &[Folder],
) -> Vec<SortedRow<F>> {
    let is_messy = |f: &Place| within(messy, f);
    let is_tidy = |f: &Place| !is_messy(f) && (tidy.is_empty() || within(tidy, f));
    let mut group_of: HashMap<&Place, &Group<'_, F>> = HashMap::new();
    for group in groups {
        group_of.extend(group.iter().map(|(file, _)| (*file, group)));
    }
    // Of every file, what has something to do with it and is in the tidy folders.
    let mut kin: HashMap<&Place, (bool, &Place, &F)> = HashMap::new();
    for pair in akin {
        for (one, other) in [(&pair.one, &pair.other), (&pair.other, &pair.one)] {
            let Some(there) = other.0.iter().find(|f| is_tidy(f)) else {
                continue;
            };
            for file in one.0 {
                let known = kin.entry(file).or_insert((pair.unsure, there, other.1));
                if pair.unsure && !known.0 {
                    *known = (true, there, other.1);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (k, file) in all.iter().flat_map(|k| k.files.iter().map(move |f| (k, f))) {
        if !is_messy(file) {
            continue;
        }
        let versions = group_of.get(file).map_or(&[][..], |g| &g[..]);
        let there = || versions.iter().filter(|v| is_tidy(v.0));
        // One that is as good counts more than the best, which may lack something.
        let found = there()
            .find(|v| v.1.as_good_as(&k.facts))
            .or(there().next());
        // They are sorted, so what comes before this file is as good or better.
        let mut before = versions.iter().take_while(|v| v.0 != file);
        let of = |(place, facts): &(&Place, &F)| Some(((*place).clone(), (*facts).clone()));
        let (finding, other) = if let Some(v) = found {
            let finding = match (v.1.as_good_as(&k.facts), k.facts.as_good_as(v.1)) {
                (true, true) => Finding::AsGood,
                (true, false) => Finding::Better,
                _ if v.1.lacks_language(&k.facts) => Finding::OtherLanguage,
                _ => Finding::Worse,
            };
            (finding, of(v))
        } else if let Some(v) = before.find(|v| is_messy(v.0) && v.1.as_good_as(&k.facts)) {
            (Finding::TwiceHere, of(v))
        } else if let Some((unsure, place, facts)) = kin.get(file) {
            let finding = match unsure {
                true => Finding::Unsure,
                false => Finding::OtherVersion,
            };
            (finding, of(&(place, facts)))
        } else {
            (Finding::Nowhere, None)
        };
        out.push(SortedRow {
            file: file.clone(),
            facts: k.facts.clone(),
            finding,
            other,
        });
    }
    out.sort_by(|a, b| (a.finding, &a.file.path).cmp(&(b.finding, &b.file.path)));
    out
}

#[derive(Default)]
pub(crate) struct Folders {
    rows: HashMap<(String, String), FolderRow>,
    pub media: Media,
}

impl Folders {
    pub fn add<F: Graded>(&mut self, all: &[Known<F>], group: &[usize]) {
        let files: Vec<(&Place, &F)> = group
            .iter()
            .flat_map(|i| all[*i].files.iter().map(|f| (f, &all[*i].facts)))
            .collect();
        // Every folder one of them is in, at any depth.
        let mut inside: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
        for (n, (file, _)) in files.iter().enumerate() {
            let mut path = file.path.as_str();
            while let Some((folder, _)) = path.rsplit_once('/') {
                inside.entry((&file.volume_id, folder)).or_default().push(n);
                path = folder;
            }
        }
        for ((volume, folder), here) in inside {
            let row = self.rows.entry((volume.to_string(), folder.to_string()));
            let row = row.or_insert_with(|| FolderRow {
                media: self.media,
                volume_id: volume.to_string(),
                path: folder.to_string(),
                ..FolderRow::default()
            });
            row.files += here.len() as u64;
            row.bytes += here.iter().map(|n| files[*n].0.bytes).sum::<u64>();
            row.songs += 1;
            let best = here.iter().map(|n| files[*n].1).max_by_key(|f| f.rank());
            let best = best.expect("a folder is listed for a file in it");
            let mut others = (0..files.len()).filter(|n| !here.contains(n)).peekable();
            if others.peek().is_none() {
                row.only_here += 1;
            } else if others.any(|n| files[n].1.as_good_as(best)) {
                row.covered += 1;
                continue;
            } else {
                row.worse += 1;
            }
            if row.not_covered.len() < NAMED {
                let path = &files[here[0]].0.path;
                let below = path.strip_prefix(folder).unwrap_or(path);
                row.not_covered
                    .push(below.trim_start_matches('/').to_string());
            }
        }
    }

    pub fn rows(self) -> Vec<FolderRow> {
        let mut rows: Vec<FolderRow> = self.rows.into_values().collect();
        rows.sort_by(|a, b| {
            let key = |r: &FolderRow| (std::cmp::Reverse(r.songs), r.path.len());
            key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
        });
        // A folder that has nothing but another one would say the same twice.
        let mut seen: HashSet<(String, u64, u64)> = HashSet::new();
        let mut kept = Vec::new();
        for row in rows.into_iter().rev() {
            if seen.insert((row.volume_id.clone(), row.files, row.bytes)) {
                kept.push(row);
            }
        }
        kept.reverse();
        kept.truncate(FOLDERS);
        kept
    }
}
