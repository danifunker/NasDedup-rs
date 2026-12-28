//! Looking through files that are there more than once: by folder, one by one or by type, with what
//! the user leaves out, and with the copies staying that the user would rather keep. For the web
//! pages as for the apps.
//!
//! **Pairs.** Two folders with copies of each other are one row. Folders that are called the same on
//! both sides are taken together at the first level where they are not: `Photos/2019` and
//! `Backup/Photos/2019` belong to the pair of `Photos` and `Backup/Photos`.
//!
//! **Organized.** When the files of one folder have their copies spread over several others, and
//! those have theirs in few, the others look organized and the one like a heap. They are one row
//! then too. Folders of the same name do not count for that: they are backups of one another.
//!
//! **What stays.** A choice only swaps which copy of a group is said to stay. A cleanup list looks
//! at it again and never takes the last one.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use nasdedup_core::cleanup::Place;
use nasdedup_core::views::{self, is_in};
use nasdedup_core::whereabouts::{self, FileRow, Group, Staying};
use nasdedup_core::Db;

use crate::app::FileKind;
use crate::job::{Job, NoNotify};
use crate::table::Sort;
use crate::{ending, Also, Failure, LeaveOut};

/// So many folders have to hold the copies of one before they look organized.
const SPREAD: usize = 3;

/// The endings named of a type.
const ENDINGS: usize = 6;

/// Which files: of one computer or of all, and in what way they are there more than once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Which {
    pub machine: Option<String>,
    pub group: Group,
}

impl Which {
    /// What the choices of this view are stored under.
    pub fn view(&self) -> String {
        let group = match self.group {
            Group::OnHub => "on-hub",
            Group::Twice => "twice",
            Group::OtherDrive => "other-drive",
            Group::Elsewhere => "elsewhere",
            Group::Only => "only",
        };
        format!("{group}:{}", self.machine.as_deref().unwrap_or_default())
    }

    /// Whether the user can say which copy stays. Between a computer and the hub, the hub's does.
    pub fn can_choose(&self) -> bool {
        matches!(self.group, Group::Twice | Group::OtherDrive)
    }

    pub fn can_pick(&self) -> bool {
        self.can_choose() || (self.group == Group::OnHub && self.machine.is_some())
    }
}

/// How to look at them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Level {
    Folders,
    #[default]
    Files,
    Types,
}

/// One of the two sides of a pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// A folder.
    pub at: Also,
    /// How many folders of it have files in this pair.
    pub folders: usize,
    pub organized: bool,
}

impl Side {
    pub fn place(&self) -> Place {
        (self.at.volume_id.clone(), self.at.path.clone())
    }

    /// Another folder on the same drive.
    pub fn at_folder(&self, path: &str) -> Also {
        Also {
            path: path.to_string(),
            ..self.at.clone()
        }
    }
}

/// Two folders that have copies of each other's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub goes: Side,
    pub stays: Option<Side>,
}

impl Pair {
    /// Both copies are in one folder, so there is nothing to choose between.
    pub fn is_one_folder(&self) -> bool {
        let goes = &self.goes.at;
        let same = |s: &Side| s.at.volume_id == goes.volume_id && s.at.path == goes.path;
        self.stays.as_ref().is_some_and(same)
    }
}

/// What the user wants to see.
#[derive(Debug, Clone, Default)]
pub struct Wish {
    /// What a name or one of the two folders has to contain; with `*` or `?`, a pattern.
    pub words: String,
    pub out: Vec<Pattern>,
    pub hidden: HashSet<FileKind>,
    pub least: u64,
    /// Only the files of this pair.
    pub pair: Option<usize>,
    /// Only this folder and those in it.
    pub folder: Option<Place>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sum {
    pub files: u64,
    pub bytes: u64,
    /// The part of `bytes` that only looks the same.
    pub alike: u64,
}

impl Sum {
    fn add(&mut self, f: &FileRow) {
        self.files += 1;
        self.bytes += f.bytes;
        self.alike += if f.alike { f.bytes } else { 0 };
    }

    /// How sure it is that these are the same.
    pub fn sure(&self) -> &'static str {
        match self.alike {
            0 => "Full match (SHA-256)",
            n if n == self.bytes => "Size and samples match",
            _ => "Partly certain",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSum {
    pub pair: usize,
    pub sum: Sum,
    /// The type most of it is.
    pub kind: FileKind,
    /// The file, if it is only one.
    pub only: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeSum {
    pub kind: FileKind,
    pub sum: Sum,
    /// The endings that take most.
    pub ends: Vec<(String, Sum)>,
}

/// What passes a [`Wish`].
#[derive(Debug, Clone, Default)]
pub struct Shown {
    /// Places in [`Found::rows`].
    pub files: Vec<u32>,
    pub sum: Sum,
    /// Every type there is, also of those that are hidden.
    pub kinds: HashMap<FileKind, u64>,
}

/// The files of one view.
#[derive(Debug, Default)]
pub struct Found {
    pub rows: Vec<FileRow>,
    pub kinds: Vec<FileKind>,
    pub pairs: Vec<Pair>,
    /// The folders whose copies stay, the one that counts most first.
    pub keeps: Vec<Place>,
    pair_of: Vec<u32>,
    /// Every folder that is in it: the volume, and the parts of its path.
    folders: Vec<Folder>,
    /// Of each row, its folder and that of the copy that stays.
    at: Vec<(u32, Option<u32>)>,
}

#[derive(Debug)]
struct Folder {
    also: Also,
    small: String,
}

fn parts(path: &str) -> usize {
    match path {
        "" => 0,
        path => path.split('/').count(),
    }
}

/// The hidden folder all shares of a Synology are in says nothing to the user.
fn least_parts(path: &str) -> usize {
    1 + usize::from(path.starts_with(crate::paths::HIDDEN))
}

fn above(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(above, _)| above)
}

/// The first level at which two folders are called differently, seen from below.
fn roots(a: &Also, b: &Also) -> (String, String) {
    let one_volume = a.volume_id == b.volume_id;
    let (mut x, mut y) = (a.path.as_str(), b.path.as_str());
    if one_volume && x == y {
        return (x.into(), y.into());
    }
    let name = |p: &str| p.rsplit('/').next().unwrap_or_default().to_string();
    while name(x) == name(y) && parts(x) > least_parts(x) && parts(y) > least_parts(y) {
        let (up, over) = (above(x), above(y));
        if one_volume && (is_in(up, over) || is_in(over, up)) {
            break;
        }
        (x, y) = (up, over);
    }
    (x.into(), y.into())
}

/// The folder all of them are in, if that says anything and does not hold `not` as well.
fn common(all: &[&Also], not: &Also) -> Option<String> {
    let mut out = all.first()?.path.as_str();
    for one in all {
        while !is_in(&one.path, out) {
            out = above(out);
        }
    }
    let near =
        all[0].volume_id == not.volume_id && (is_in(&not.path, out) || is_in(out, &not.path));
    (parts(out) >= least_parts(out) && !out.is_empty() && !near).then(|| out.to_string())
}

impl Found {
    /// These files, with the copies in `keeps` staying.
    pub fn of(mut rows: Vec<FileRow>, keeps: Vec<Place>) -> Self {
        prefer(&mut rows, &keeps);
        let mut out = Found {
            kinds: rows.iter().map(|f| FileKind::of(&f.name)).collect(),
            keeps,
            ..Found::default()
        };
        let mut known: HashMap<(String, Option<String>, String), u32> = HashMap::new();
        // Paths are shared between rows, so most are known by where they lie in memory.
        let mut quick: HashMap<(usize, usize), u32> = HashMap::new();
        let mut enter = |address: (usize, usize), also: &dyn Fn() -> Also| -> u32 {
            *quick.entry(address).or_insert_with(|| {
                let also = also();
                let key = (
                    also.volume_id.clone(),
                    also.computer.clone(),
                    also.path.clone(),
                );
                *known.entry(key).or_insert_with(|| {
                    let small = also.path.to_lowercase();
                    out.folders.push(Folder { also, small });
                    out.folders.len() as u32 - 1
                })
            })
        };
        for f in &rows {
            let address = (f.volume_id.as_ptr() as usize, f.folder.as_ptr() as usize);
            let own = enter(address, &|| Also {
                computer: None,
                volume_id: f.volume_id.to_string(),
                mount_point: None,
                filesystem: None,
                path: f.folder.to_string(),
            });
            let other = f.stays.as_ref().map(|s| {
                let address = (Arc::as_ptr(&s.folder) as usize, 0);
                enter(address, &|| Also::clone(&s.folder))
            });
            out.at.push((own, other));
        }
        out.rows = rows;
        out.pair_up();
        out
    }

    fn pair_up(&mut self) {
        let mut near: HashMap<u32, HashSet<u32>> = HashMap::new();
        for (own, other) in &self.at {
            if let Some(other) = other.filter(|o| o != own) {
                near.entry(*own).or_default().insert(other);
                near.entry(other).or_default().insert(*own);
            }
        }
        // Folders whose copies are spread over many others, and the folder those are in.
        let mut heaps: HashMap<u32, String> = HashMap::new();
        let last = |i: u32| self.folders[i as usize].small.rsplit('/').next();
        for (heap, others) in &near {
            // One of the same name mirrors it, such as in each of several backups.
            let others = others.iter().filter(|o| last(**o) != last(*heap));
            let others: Vec<u32> = others.copied().collect();
            let back: usize = others.iter().map(|o| near[o].len()).sum();
            if others.len() < SPREAD || back * 2 > others.len() * others.len() {
                continue;
            }
            let mut volumes: HashMap<&str, Vec<&Also>> = HashMap::new();
            for o in &others {
                let also = &self.folders[*o as usize].also;
                volumes.entry(&also.volume_id).or_default().push(also);
            }
            // The first by name of the largest, so that it is the same each time.
            let most = volumes.into_iter().max_by(|(a, x), (b, y)| {
                let n = x.len().cmp(&y.len());
                n.then_with(|| b.cmp(a))
            });
            let own = &self.folders[*heap as usize].also;
            if let Some(root) = most.and_then(|(_, all)| {
                let root = (all.len() >= SPREAD).then(|| common(&all, own))??;
                Some(format!("{}\n{root}", all[0].volume_id))
            }) {
                heaps.insert(*heap, root);
            }
        }
        let organized = |heap: u32, of: u32| -> Option<String> {
            let (volume, root) = heaps.get(&heap)?.split_once('\n')?;
            let also = &self.folders[of as usize].also;
            (also.volume_id == volume && is_in(&also.path, root)).then(|| root.to_string())
        };

        type Key = (String, String, Option<String>, String, String);
        let mut known: HashMap<Key, u32> = HashMap::new();
        let mut of_folders: HashMap<(u32, Option<u32>), u32> = HashMap::new();
        let mut within: Vec<[HashSet<u32>; 2]> = Vec::new();
        for at in &self.at {
            if let Some(pair) = of_folders.get(at) {
                self.pair_of.push(*pair);
                continue;
            }
            let (own, other) = *at;
            let a = &self.folders[own as usize].also;
            let b = other.map(|o| &self.folders[o as usize].also);
            // Which of the two, if one is, looks organized.
            let (x, y, neat) = match (b, other) {
                (Some(b), Some(o)) => {
                    if let Some(root) = organized(own, o) {
                        (a.path.clone(), root, [false, true])
                    } else if let Some(root) = organized(o, own) {
                        (root, b.path.clone(), [true, false])
                    } else {
                        let (x, y) = roots(a, b);
                        (x, y, [false; 2])
                    }
                }
                _ => (a.path.clone(), String::new(), [false; 2]),
            };
            let key = (
                a.volume_id.clone(),
                x.clone(),
                b.and_then(|b| b.computer.clone()),
                b.map_or(String::new(), |b| b.volume_id.clone()),
                y.clone(),
            );
            let pairs = &mut self.pairs;
            let pair = *known.entry(key).or_insert_with(|| {
                let side = |also: &Also, path: String, organized| Side {
                    at: Also {
                        path,
                        ..also.clone()
                    },
                    folders: 0,
                    organized,
                };
                pairs.push(Pair {
                    goes: side(a, x, neat[0]),
                    stays: b.map(|b| side(b, y, neat[1])),
                });
                within.push(Default::default());
                pairs.len() as u32 - 1
            });
            within[pair as usize][0].insert(own);
            within[pair as usize][1].extend(other);
            of_folders.insert(*at, pair);
            self.pair_of.push(pair);
        }
        for (pair, [goes, stays]) in self.pairs.iter_mut().zip(within) {
            pair.goes.folders = goes.len();
            if let Some(side) = &mut pair.stays {
                side.folders = stays.len();
            }
        }
    }

    pub fn pair_of(&self, row: usize) -> usize {
        self.pair_of[row] as usize
    }

    /// Which files to show. `names` gives the ways a folder is written, for whole
    /// paths among the patterns.
    pub fn shown(&self, wish: &Wish, names: &dyn Fn(&Also) -> [String; 2]) -> Shown {
        let words = wish.words.trim().to_lowercase();
        let pattern = words.contains(['*', '?']).then(|| Pattern::new(&words));
        let pattern = pattern.flatten();
        let all: Vec<&Pattern> = wish.out.iter().collect();
        // Every folder is looked at once, however many files it has.
        let left_out: Vec<Judged> = self.judge(&all, names);
        let wanted: Vec<Judged> = match &pattern {
            Some(p) => self.judge(&[p], names),
            None => Vec::new(),
        };
        let has = |folder: &str, i: u32| {
            let at = &self.folders[i as usize].also;
            at.computer.is_none() && is_in(&at.path, folder)
        };
        let mut out = Shown::default();
        for (i, f) in self.rows.iter().enumerate() {
            let (own, other) = self.at[i];
            if f.bytes < wish.least || wish.pair.is_some_and(|p| p != self.pair_of(i)) {
                continue;
            }
            if let Some((volume, folder)) = &wish.folder {
                if **volume != *f.volume_id || !has(folder, own) {
                    continue;
                }
            }
            let stays = f.stays.as_ref();
            let either = |judged: &[Judged]| {
                judged[own as usize].takes(&f.name)
                    || other.is_some_and(|o| {
                        judged[o as usize].takes(stays.map_or("", |s| s.name.as_str()))
                    })
            };
            if !all.is_empty() && either(&left_out) {
                continue;
            }
            let fits = match &pattern {
                Some(_) => either(&wanted),
                None => {
                    let folder = |i: u32| self.folders[i as usize].small.contains(&words);
                    words.is_empty()
                        || f.name.to_lowercase().contains(&words)
                        || folder(own)
                        || other.is_some_and(folder)
                }
            };
            if !fits {
                continue;
            }
            *out.kinds.entry(self.kinds[i]).or_default() += f.bytes;
            if !wish.hidden.contains(&self.kinds[i]) {
                out.files.push(i as u32);
                out.sum.add(f);
            }
        }
        out
    }

    fn judge<'a>(
        &self,
        all: &[&'a Pattern],
        names: &dyn Fn(&Also) -> [String; 2],
    ) -> Vec<Judged<'a>> {
        if all.is_empty() {
            return Vec::new();
        }
        let whole = all.iter().any(|p| p.whole);
        let of = |f: &Folder| {
            let split = |p: &str| -> Vec<String> {
                let p = p.replace('\\', "/").to_lowercase();
                p.split('/')
                    .filter(|p| !p.is_empty())
                    .map(Into::into)
                    .collect()
            };
            let mut ways = vec![split(&f.also.path)];
            if whole {
                ways.extend(names(&f.also).iter().map(|n| split(n)));
            }
            Judged::new(&ways, all)
        };
        self.folders.iter().map(of).collect()
    }

    /// What is shown, by pairs of folders, the largest first.
    pub fn folders(&self, shown: &[u32]) -> Vec<FolderSum> {
        let mut at: HashMap<usize, usize> = HashMap::new();
        let mut out: Vec<(FolderSum, HashMap<FileKind, u64>)> = Vec::new();
        for i in shown.iter().map(|i| *i as usize) {
            let pair = self.pair_of(i);
            let n = *at.entry(pair).or_insert_with(|| {
                let new = FolderSum {
                    pair,
                    sum: Sum::default(),
                    kind: self.kinds[i],
                    only: Some(i),
                };
                out.push((new, HashMap::new()));
                out.len() - 1
            });
            let (row, kinds) = &mut out[n];
            row.sum.add(&self.rows[i]);
            if row.sum.files > 1 {
                row.only = None;
            }
            *kinds.entry(self.kinds[i]).or_default() += self.rows[i].bytes;
        }
        let largest = |(mut row, kinds): (FolderSum, HashMap<FileKind, u64>)| {
            let size = |k: &FileKind| kinds.get(k).copied().unwrap_or(0);
            let mut all = FileKind::ALL.into_iter().rev();
            row.kind = all.by_ref().max_by_key(size).unwrap_or(row.kind);
            row
        };
        let mut out: Vec<FolderSum> = out.into_iter().map(largest).collect();
        out.sort_by_key(|f| std::cmp::Reverse(f.sum.bytes));
        out
    }

    /// What is shown, by type, the largest first.
    pub fn types(&self, shown: &[u32]) -> Vec<TypeSum> {
        let mut all: HashMap<FileKind, (Sum, HashMap<String, Sum>)> = HashMap::new();
        for i in shown.iter().map(|i| *i as usize) {
            let (sum, ends) = all.entry(self.kinds[i]).or_default();
            sum.add(&self.rows[i]);
            let end = ending(&self.rows[i].name);
            ends.entry(end).or_default().add(&self.rows[i]);
        }
        let of = |(kind, (sum, ends)): (FileKind, (Sum, HashMap<String, Sum>))| {
            let mut ends: Vec<(String, Sum)> = ends.into_iter().collect();
            ends.sort_by(|(a, x), (b, y)| y.bytes.cmp(&x.bytes).then_with(|| a.cmp(b)));
            ends.truncate(ENDINGS);
            TypeSum { kind, sum, ends }
        };
        let mut out: Vec<TypeSum> = all.into_iter().map(of).collect();
        out.sort_by_key(|t| (std::cmp::Reverse(t.sum.bytes), t.kind.title()));
        out
    }

    /// Files by name, folder, size or how sure it is; they come largest first.
    pub fn sort_files(&self, shown: &mut [u32], sort: Sort) {
        let row = |i: &u32| &self.rows[*i as usize];
        match sort.column {
            0 => shown.sort_by_cached_key(|i| row(i).name.to_lowercase()),
            1 => shown.sort_by(|a, b| {
                let key = |i| (&row(i).volume_id, &row(i).folder, &row(i).name);
                key(a).cmp(&key(b))
            }),
            2 => shown.sort_by_key(|i| row(i).bytes),
            _ => shown.sort_by_key(|i| row(i).alike),
        }
        if sort.descending {
            shown.reverse();
        }
    }

    /// By either folder, number, size or how sure it is, as the columns of the apps are.
    pub fn sort_folders(&self, all: &mut [FolderSum], sort: Sort) {
        let side = |f: &FolderSum, stays: bool| {
            let pair = &self.pairs[f.pair];
            match stays {
                false => Some(pair.goes.place()),
                true => pair.stays.as_ref().map(Side::place),
            }
        };
        match sort.column {
            0 => all.sort_by_cached_key(|f| side(f, false)),
            1 => all.sort_by_key(|f| f.sum.files),
            2 => all.sort_by_key(|f| f.sum.bytes),
            3 => all.sort_by_key(|f| f.sum.sure()),
            _ => all.sort_by_cached_key(|f| side(f, true)),
        }
        if sort.descending {
            all.reverse();
        }
    }
}

/// Of files that are the same, let the one stay that is in the first of these folders.
fn prefer(rows: &mut [FileRow], keeps: &[Place]) {
    if keeps.is_empty() {
        return;
    }
    let rank = |volume: &str, folder: &str| {
        let mut all = keeps.iter();
        let has = |k: &Place| k.0 == volume && is_in(folder, &k.1);
        all.position(has).unwrap_or(usize::MAX)
    };
    // Of each copy that stays: the best of those that go for it.
    let mut best: HashMap<i64, (usize, usize)> = HashMap::new();
    for (i, f) in rows.iter().enumerate() {
        let Some(Staying {
            entry_id: Some(id),
            folder,
            kept: false,
            ..
        }) = &f.stays
        else {
            continue;
        };
        let now = best
            .entry(*id)
            .or_insert_with(|| (rank(&folder.volume_id, &folder.path), usize::MAX));
        let mine = rank(&f.volume_id, &f.folder);
        if mine < now.0 {
            *now = (mine, i);
        }
    }
    best.retain(|_, (_, i)| *i != usize::MAX);
    // Whose place the others now go for, and whether it is only alike.
    let mut folders: HashMap<(Arc<str>, Arc<str>), Arc<Also>> = HashMap::new();
    let mut texts: HashMap<*const Also, (Arc<str>, Arc<str>)> = HashMap::new();
    let mut new: HashMap<i64, (Staying, bool)> = HashMap::new();
    for (id, (_, i)) in &best {
        let f = &rows[*i];
        let key = (f.volume_id.clone(), f.folder.clone());
        let folder = folders.entry(key).or_insert_with(|| {
            Arc::new(Also {
                computer: None,
                volume_id: f.volume_id.to_string(),
                mount_point: None,
                filesystem: None,
                path: f.folder.to_string(),
            })
        });
        let stays = Staying {
            entry_id: Some(f.entry_id),
            folder: folder.clone(),
            name: f.name.clone(),
            bytes: f.bytes,
            kept: false,
        };
        new.insert(*id, (stays, f.alike));
    }
    for (i, f) in rows.iter_mut().enumerate() {
        let Some(old) = f.stays.as_ref().and_then(|s| s.entry_id) else {
            continue;
        };
        let Some((stays, alike)) = new.get(&old) else {
            continue;
        };
        if best[&old].1 == i {
            // It stays, and the one that would have goes in its place.
            if let Some(was) = f.stays.take() {
                let at = texts.entry(Arc::as_ptr(&was.folder)).or_insert_with(|| {
                    (
                        was.folder.volume_id.as_str().into(),
                        was.folder.path.as_str().into(),
                    )
                });
                (f.volume_id, f.folder) = at.clone();
                (f.entry_id, f.name, f.bytes) = (old, was.name, was.bytes);
            }
        } else {
            f.alike |= alike;
        }
        f.stays = Some(stays.clone());
    }
    rows.sort_by_key(|f| std::cmp::Reverse(f.bytes));
}

/// Files or folders to leave out: a name such as `@eaDir`, an ending such as `*.nfo`, a folder in
/// another such as `Photos/Old`, or a whole path. With a slash at its end it is only ever a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    parts: Vec<String>,
    whole: bool,
    folder: bool,
}

impl Pattern {
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim().replace('\\', "/").to_lowercase();
        let parts: Vec<String> = text
            .split('/')
            .filter(|p| !p.is_empty())
            .map(Into::into)
            .collect();
        let drive = parts.first().is_some_and(|p| p.ends_with(':'));
        (!parts.is_empty()).then(|| Pattern {
            whole: text.starts_with('/') || drive,
            folder: text.ends_with('/'),
            parts,
        })
    }

    /// One on each line.
    pub fn all(text: &str) -> Vec<Self> {
        text.lines().filter_map(Self::new).collect()
    }

    fn fits_at(&self, path: &[String], from: usize, many: usize) -> bool {
        let there = path.get(from..from + many);
        there.is_some_and(|p| p.iter().zip(&self.parts).all(|(name, p)| like(p, name)))
    }

    /// Whether it takes this folder or one it is in.
    fn takes(&self, path: &[String]) -> bool {
        let n = self.parts.len();
        let last = if self.whole { 0 } else { path.len() };
        (0..=last).any(|from| self.fits_at(path, from, n))
    }

    /// Whether it takes files of this folder, when their name fits its last part too.
    fn waits(&self, path: &[String]) -> bool {
        let n = self.parts.len() - 1;
        let ends = path.len() >= n && self.fits_at(path, path.len() - n, n);
        !self.folder && ends && (!self.whole || path.len() == n)
    }
}

/// `*` stands for any letters, `?` for one.
fn like(pattern: &str, name: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern == name;
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    // The last star, and how much it takes so far.
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if p.get(i) == Some(&'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == '?' || *c == n[j]) {
            (i, j) = (i + 1, j + 1);
        } else if let Some((at, taken)) = &mut star {
            *taken += 1;
            (i, j) = (*at + 1, *taken);
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// What the patterns say of one folder.
struct Judged<'a> {
    all: bool,
    /// What the names of its files are to be compared with.
    names: Vec<&'a str>,
}

impl<'a> Judged<'a> {
    fn new(ways: &[Vec<String>], all: &[&'a Pattern]) -> Self {
        let taken = |p: &&&Pattern| ways.iter().any(|w| p.takes(w));
        let waits = |p: &&&'a Pattern| ways.iter().any(|w| p.waits(w));
        let last = |p: &&'a Pattern| p.parts.last().map(String::as_str);
        Judged {
            all: all.iter().any(|p| taken(&p)),
            names: all.iter().filter(waits).filter_map(last).collect(),
        }
    }

    fn takes(&self, name: &str) -> bool {
        self.all
            || (!self.names.is_empty() && {
                let name = name.to_lowercase();
                self.names.iter().any(|p| like(p, &name))
            })
    }
}

/// What the user chose for a view, and every list of what is left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub keeps: Vec<Place>,
    pub outs: Vec<LeaveOut>,
}

/// Where those choices are stored.
pub struct Choices {
    db: PathBuf,
}

impl Choices {
    pub fn new(db: &Path) -> Self {
        Choices { db: db.into() }
    }

    pub fn of(&self, view: &str) -> Result<Chosen, Failure> {
        let db = Db::open(&self.db)?;
        Ok(Chosen {
            keeps: views::keeps(&db, view)?,
            outs: views::leave_outs(&db)?,
        })
    }

    pub fn keep(&self, view: &str, folder: &Place, over: Option<&Place>) -> Result<(), Failure> {
        Ok(views::keep(&mut Db::open(&self.db)?, view, folder, over)?)
    }

    pub fn forget(&self, view: &str, folder: &Place) -> Result<(), Failure> {
        Ok(views::forget(&Db::open(&self.db)?, view, folder)?)
    }

    pub fn save(&self, list: &LeaveOut) -> Result<i64, Failure> {
        Ok(views::save(&Db::open(&self.db)?, list)?)
    }

    pub fn remove(&self, list: i64) -> Result<(), Failure> {
        Ok(views::remove(&Db::open(&self.db)?, list)?)
    }

    /// Leave out one thing more: on this list, else on the one made for that. Gives its number.
    pub fn leave_out(&self, list: Option<i64>, pattern: &str) -> Result<i64, Failure> {
        let db = Db::open(&self.db)?;
        let mut all = views::leave_outs(&db)?.into_iter();
        let all: Vec<LeaveOut> = all.by_ref().collect();
        let mut one = list_for(&all, list);
        add_pattern(&mut one.patterns, pattern);
        Ok(views::save(&db, &one)?)
    }
}

/// The list in use, else the one that buttons fill, else a new one of that name.
pub fn list_for(all: &[LeaveOut], used: Option<i64>) -> LeaveOut {
    const USUAL: &str = "Left out";
    let in_use = all.iter().find(|l| Some(l.list_id) == used);
    let known = in_use.or_else(|| all.iter().find(|l| l.name == USUAL));
    known.cloned().unwrap_or_else(|| LeaveOut {
        name: USUAL.into(),
        ..LeaveOut::default()
    })
}

/// Add a line to a list, unless it has it.
pub fn add_pattern(list: &mut String, pattern: &str) {
    if !list.lines().any(|l| l.trim() == pattern) {
        let kept = list.trim_end().len();
        list.truncate(kept);
        if !list.is_empty() {
            list.push('\n');
        }
        list.push_str(pattern);
    }
}

/// Files listed for the web pages, which are asked for one page after another. Read once, until the
/// index says something else.
#[derive(Default)]
pub struct Shelf {
    held: Mutex<Vec<Held>>,
}

struct Held {
    /// The index, when it was worked out, and which files.
    key: (PathBuf, i64, Which),
    job: Option<Job<(), Option<Vec<FileRow>>>>,
    got: Option<Result<Option<Arc<Found>>, Failure>>,
    raw: Vec<FileRow>,
}

/// Views kept at a time.
const HELD: usize = 2;

pub enum Ready {
    /// Ask again in a moment.
    Reading,
    /// The index does not have it before the next check has ended.
    NotYet,
    Here(Arc<Found>),
}

impl Shelf {
    /// The lists are others now, though no check has ended.
    pub fn clear(&self) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.clear();
    }

    /// The files of a view, with these copies staying.
    pub fn get(
        &self,
        index: &Path,
        made_at: i64,
        which: &Which,
        keeps: &[Place],
    ) -> Result<Ready, Failure> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (index.to_path_buf(), made_at, which.clone());
        if !held.iter().any(|h| h.key == key) {
            // An older one of the same view goes, or else the one that was not asked for longest.
            held.retain(|h| h.key.2 != key.2);
            held.truncate(HELD - 1);
            let (index, which) = (index.to_path_buf(), which.clone());
            let job = Job::start("found", Arc::new(NoNotify), move |_| {
                let db = Db::open(&index)?;
                let machine = which.machine.as_deref();
                let files = whereabouts::files_of(&db, machine, which.group, crate::files::MOST)?;
                Ok(match which.machine {
                    None if which.group == Group::Elsewhere => files.map(once),
                    _ => files,
                })
            });
            held.push(Held {
                key: key.clone(),
                job: Some(job),
                got: None,
                raw: Vec::new(),
            });
        }
        let at = held.iter().position(|h| h.key == key).unwrap_or(0);
        let mut one = held.remove(at);
        if let Some(done) = one.job.as_ref().and_then(|j| j.take_outcome()) {
            one.job = None;
            one.got = Some(done.map(|rows| {
                one.raw = rows?;
                Some(Arc::new(Found::of(one.raw.clone(), keeps.to_vec())))
            }));
        }
        let ready = match &mut one.got {
            None => Ready::Reading,
            Some(Ok(None)) => Ready::NotYet,
            Some(Ok(Some(found))) => {
                if found.keeps != keeps {
                    *found = Arc::new(Found::of(one.raw.clone(), keeps.to_vec()));
                }
                Ready::Here(found.clone())
            }
            // Said once; the next look tries again.
            Some(Err(_)) => match one.got.take() {
                Some(Err(f)) => return Err(f),
                _ => Ready::Reading,
            },
        };
        held.insert(0, one);
        Ok(ready)
    }
}

/// Of files on several computers, each group once.
fn once(mut rows: Vec<FileRow>) -> Vec<FileRow> {
    let mut seen = HashSet::new();
    rows.retain(|f| seen.insert(f.same));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: i64, path: &str, bytes: u64, stays: (i64, &str)) -> FileRow {
        let split = |p: &str| {
            let (folder, name) = p.rsplit_once('/').unwrap();
            (folder.to_string(), name.to_string())
        };
        let (folder, name) = split(path);
        let (there, other) = split(stays.1);
        FileRow {
            entry_id: id,
            volume_id: "v".into(),
            folder: folder.as_str().into(),
            name,
            bytes,
            alike: false,
            same: stays.0,
            stays: Some(Staying {
                entry_id: Some(stays.0),
                folder: Arc::new(Also {
                    computer: None,
                    volume_id: "v".into(),
                    mount_point: None,
                    filesystem: None,
                    path: there,
                }),
                name: other,
                bytes,
                kept: false,
            }),
        }
    }

    fn plain(a: &Also) -> [String; 2] {
        [format!("/volume1/{}", a.path), format!(r"\\nas\{}", a.path)]
    }

    fn names(found: &Found, wish: &Wish) -> Vec<String> {
        let shown = found.shown(wish, &plain).files;
        shown
            .iter()
            .map(|i| found.rows[*i as usize].path())
            .collect()
    }

    /// The paths of a pair, and which of the two looks organized.
    fn sides(p: &Pair) -> (&str, &str, [bool; 2]) {
        let stays = p.stays.as_ref().unwrap();
        (
            &p.goes.at.path,
            &stays.at.path,
            [p.goes.organized, stays.organized],
        )
    }

    // Folders that mirror each other are one row, however many are in them.
    #[test]
    fn folders_that_mirror_each_other_are_one_pair() {
        let found = Found::of(
            vec![
                file(1, "Backup/Photos/2019/a.jpg", 9, (11, "Photos/2019/a.jpg")),
                file(2, "Backup/Photos/2020/b.jpg", 5, (12, "Photos/2020/b.jpg")),
                file(3, "Music/x (1).mp3", 4, (13, "Music/x.mp3")),
            ],
            Vec::new(),
        );
        let all: Vec<_> = found.pairs.iter().map(sides).collect();
        assert_eq!(
            all,
            [
                ("Backup/Photos", "Photos", [false; 2]),
                ("Music", "Music", [false; 2])
            ]
        );
        assert_eq!(found.pairs[0].goes.folders, 2);
        assert!(found.pairs[1].is_one_folder());
        let shown = found.shown(&Wish::default(), &plain);
        let rows = found.folders(&shown.files);
        assert_eq!((rows[0].sum.files, rows[0].sum.bytes), (2, 14));
        assert_eq!((rows[1].only, rows[1].kind), (Some(2), FileKind::Music));
        // And the files of one pair alone.
        let one = Wish {
            pair: Some(1),
            ..Wish::default()
        };
        assert_eq!(names(&found, &one), ["Music/x (1).mp3"]);
    }

    fn heap() -> Vec<FileRow> {
        (0..6)
            .map(|n| {
                let there = format!("Photos/2019/{}/IMG_{n}.jpg", n / 2);
                file(n, &format!("Phone/IMG_{n}.jpg"), 10, (100 + n, &there))
            })
            .collect()
    }

    // A heap of files, and the same ones sorted into folders: it is said which is which, and with one
    // choice the organized ones stay, or go.
    #[test]
    fn the_side_with_folders_looks_organized_and_either_can_stay() {
        let found = Found::of(heap(), Vec::new());
        let all: Vec<_> = found.pairs.iter().map(sides).collect();
        assert_eq!(all, [("Phone", "Photos/2019", [false, true])]);
        assert_eq!(found.pairs[0].stays.as_ref().unwrap().folders, 3);

        let keep = vec![("v".to_string(), "Phone".to_string())];
        let found = Found::of(heap(), keep);
        let all: Vec<_> = found.pairs.iter().map(sides).collect();
        assert_eq!(all, [("Photos/2019", "Phone", [true, false])]);
        let mut paths = names(&found, &Wish::default());
        paths.sort();
        assert_eq!(paths[0], "Photos/2019/0/IMG_0.jpg");
        assert_eq!(found.rows.len(), 6);
    }

    // Parts of one folder in several backups are backups, and no order somebody made.
    #[test]
    fn several_backups_do_not_look_organized() {
        let rows = (0..8).map(|n| {
            let there = format!("Photos/{}/IMG_{n}.jpg", n / 4);
            let here = format!("Backup/disk{}/{there}", n % 4);
            file(n, &here, 10, (100 + n, &there))
        });
        let found = Found::of(rows.collect(), Vec::new());
        assert_eq!(found.pairs.len(), 4);
        for p in &found.pairs {
            let (goes, stays, neat) = sides(p);
            assert!(
                goes.starts_with("Backup/disk") && goes.ends_with("/Photos"),
                "{goes}"
            );
            assert_eq!((stays, neat), ("Photos", [false; 2]));
        }
    }

    // Whatever is chosen, one of the copies stays and all others go for that one.
    #[test]
    fn one_copy_stays_whichever_is_chosen() {
        let rows = || {
            vec![
                file(2, "B/x", 5, (1, "A/x")),
                file(3, "C/x", 5, (1, "A/x")),
                file(4, "D/x", 5, (1, "A/x")),
            ]
        };
        for (keeps, stays) in [
            (vec!["C"], "C"),
            (vec!["D", "B"], "D"),
            (vec!["A", "B"], "A"),
            (vec!["E"], "A"),
        ] {
            let of = |k: &&str| ("v".to_string(), k.to_string());
            let found = Found::of(rows(), keeps.iter().map(of).collect());
            let mut there: HashSet<i64> = found.rows.iter().map(|f| f.entry_id).collect();
            assert_eq!(there.len(), 3);
            for f in &found.rows {
                let other = f.stays.as_ref().unwrap();
                assert_eq!(other.folder.path, stays);
                assert!(!there.contains(&other.entry_id.unwrap()));
            }
            there.extend(found.rows[0].stays.as_ref().unwrap().entry_id);
            assert_eq!(there, HashSet::from([1, 2, 3, 4]));
        }
        // What is wanted in both places never goes for another one.
        let mut rows = rows();
        for f in &mut rows {
            f.stays.as_mut().unwrap().kept = true;
        }
        let found = Found::of(rows, vec![("v".into(), "C".into())]);
        let mut all = found.rows.iter();
        assert!(all.all(|f| f.stays.as_ref().unwrap().folder.path == "A"));
    }

    // What is left out is shown at no level, whichever of the two copies it is.
    #[test]
    fn patterns_leave_out_names_endings_and_folders() {
        let rows = || {
            vec![
                file(1, "Share/@eaDir/thumb.jpg", 9, (11, "Share/a/thumb.jpg")),
                file(2, "Share/Films/one.nfo", 8, (12, "Share/Old/Films/one.nfo")),
                file(3, "Share/Films/one.MKV", 7, (13, "Share/b/one.mkv")),
                file(4, "Share/backup", 6, (14, "Share/c/backup")),
            ]
        };
        let found = Found::of(rows(), Vec::new());
        let without = |text: &str| {
            let wish = Wish {
                out: Pattern::all(text),
                ..Wish::default()
            };
            let left = names(&found, &wish);
            let ids = ["thumb.jpg", "one.nfo", "one.MKV", "backup"];
            let is = |n: &&str| left.iter().any(|l| l.ends_with(n));
            ids.iter().filter(|n| is(n)).count()
        };
        assert_eq!(without(""), 4);
        assert_eq!(without("@eadir"), 3);
        assert_eq!(without("*.nfo\n*.mkv"), 2);
        assert_eq!(without(" *.nfo \r\n\n@eaDir"), 2);
        // The folder of the copy that stays counts as well.
        assert_eq!(without("Old/Films"), 3);
        assert_eq!(without("backup"), 3);
        assert_eq!(without("backup/"), 4);
        // A whole path, however it is written, and only where it begins.
        assert_eq!(without("/volume1/Share/Films"), 2);
        assert_eq!(without(r"\\nas\Share\Films\"), 2);
        assert_eq!(without("/Films"), 4);
        assert_eq!(without("/Share/Films/one.nfo"), 3);

        let words = |w: &str| {
            let wish = Wish {
                words: w.into(),
                ..Wish::default()
            };
            names(&found, &wish).len()
        };
        assert_eq!((words("films"), words("*.mkv"), words("o?e.*")), (2, 1, 2));
        let shown = found.shown(&Wish::default(), &plain).files;
        let types = found.types(&shown);
        assert_eq!((types[0].kind, types[0].sum.bytes), (FileKind::Other, 14));
        let films = types.iter().find(|t| t.kind == FileKind::Videos).unwrap();
        assert_eq!(films.ends[0].0, "mkv");
    }

    #[test]
    fn stars_and_marks() {
        for (p, n, fits) in [
            ("*", "", true),
            ("a*b*c", "axxbyyc", true),
            ("a*b*c", "axxbyy", false),
            ("?.txt", "é.txt", true),
            ("*.tar.*", "x.tar.gz", true),
            ("img_*", "img", false),
        ] {
            assert_eq!(like(p, n), fits, "{p} {n}");
        }
    }

    // What is on two computers and not on the hub is there once, not once for each of them.
    #[test]
    fn what_is_on_two_computers_is_listed_once() {
        let rows = vec![
            file(1, "a/x", 5, (2, "b/x")),
            FileRow {
                same: 2,
                ..file(2, "b/x", 5, (1, "a/x"))
            },
        ];
        assert_eq!(once(rows).len(), 1);
    }
}
