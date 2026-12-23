//! Looking through the files of one line of the home screen: filters, which types take how much,
//! where each file's copies are, what is wanted twice, and picking files for a cleanup list.
//!
//! There may be hundreds of thousands, so a shell asks for a row when it draws it
//! ([`AppController::file_row`]) and nothing is made for the others.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use nasdedup_core::cleanup::Place;

use super::home::{first, line, press, Act, Control, Screen, Step};
use super::{counted, left, right, text, AppController, AppEffect, Listing, Question};
use crate::compare::CompareAction;
use crate::files::{FilesAction, FilesEffect, MOST};
use crate::link::LinkAction;
use crate::table::{format_size, Cell, Row, Table};
use crate::{
    ending, paths, CleanupItem, CleanupList, Controller, FileCopy, FileRow, Group, Kept, Obstacle,
    PathNaming, PathStyle, VolumeState, VolumeStatus,
};

/// What kind of file something is, by its ending. The first few by size get a colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    Photos,
    Videos,
    Music,
    Documents,
    Archives,
    Images,
    Programs,
    Other,
}

impl FileKind {
    pub const ALL: [FileKind; 8] = [
        FileKind::Photos,
        FileKind::Videos,
        FileKind::Music,
        FileKind::Documents,
        FileKind::Archives,
        FileKind::Images,
        FileKind::Programs,
        FileKind::Other,
    ];

    pub fn title(self) -> &'static str {
        match self {
            FileKind::Photos => "Photos",
            FileKind::Videos => "Videos",
            FileKind::Music => "Music",
            FileKind::Documents => "Documents",
            FileKind::Archives => "Archives",
            FileKind::Images => "Disk images",
            FileKind::Programs => "Programs",
            FileKind::Other => "Other",
        }
    }

    /// Red, green and blue; each can be told from the others on light and dark.
    pub fn color(self) -> (u8, u8, u8) {
        match self {
            FileKind::Photos => (0x7f, 0x77, 0xdd),
            FileKind::Videos => (0x1d, 0x9e, 0x75),
            FileKind::Music => (0xba, 0x75, 0x17),
            FileKind::Documents => (0xd8, 0x5a, 0x30),
            FileKind::Archives => (0xd4, 0x53, 0x7e),
            FileKind::Images => (0x37, 0x8a, 0xdd),
            FileKind::Programs => (0x63, 0x99, 0x22),
            FileKind::Other => (0x87, 0x87, 0x87),
        }
    }

    pub fn of(name: &str) -> Self {
        const KINDS: [(FileKind, &str); 7] = [
            (
                FileKind::Photos,
                " jpg jpeg png gif heic heif webp tif tiff bmp raw cr2 cr3 nef arw dng orf psd svg ",
            ),
            (
                FileKind::Videos,
                " mp4 mkv mov avi m4v wmv webm mpg mpeg ts m2ts vob flv 3gp ",
            ),
            (
                FileKind::Music,
                " mp3 flac m4a aac wav ogg opus wma aiff aif alac mid midi ",
            ),
            (
                FileKind::Documents,
                " pdf doc docx xls xlsx ppt pptx odt ods odp txt md rtf csv epub mobi html htm pages numbers key ",
            ),
            (
                FileKind::Archives,
                " zip 7z rar tar gz tgz bz2 xz zst lha lzh cab arj sit sitx jar ",
            ),
            (
                FileKind::Images,
                " iso chd bin cue img ima dsk hda vhd vhdx vmdk vdi qcow2 dmg toast nrg mdf ",
            ),
            (
                FileKind::Programs,
                " exe dll msi msix sys app pkg deb rpm apk so dylib lib obj o ",
            ),
        ];
        let end = format!(" {} ", ending(name));
        let mut all = KINDS.into_iter();
        let kind = all.find(|(_, ends)| end.len() > 2 && ends.contains(&end));
        kind.map_or(FileKind::Other, |(kind, _)| kind)
    }
}

/// A type in the bar above the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindSum {
    pub kind: FileKind,
    pub bytes: u64,
    pub label: String,
    /// Its files are listed.
    pub shown: bool,
}

/// The sizes the filter offers.
pub const SIZES: [(&str, u64); 4] = [
    ("Any size", 0),
    ("Over 1 MB", 1 << 20),
    ("Over 10 MB", 10 << 20),
    ("Over 100 MB", 100 << 20),
];

/// Everything around the list of files. The rows themselves are asked for one by one.
#[derive(Debug, Clone, PartialEq)]
pub struct FilesView {
    pub count: usize,
    /// Another number when any row may read otherwise now.
    pub version: u64,
    pub kinds: Vec<KindSum>,
    pub filter: String,
    /// In [`SIZES`].
    pub least: usize,
    pub full_paths: bool,
    /// Files can be picked for a cleanup.
    pub can_pick: bool,
    pub selected: Option<usize>,
    pub copies: Table,
    pub copy: Option<usize>,
}

/// One row, made when it is drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct FileCells {
    pub kind: FileKind,
    pub picked: bool,
    pub cells: Vec<Cell>,
}

/// A line of a pop-up menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    pub(super) what: Chosen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Chosen {
    Open(PathBuf),
    Reveal(PathBuf),
    CopyText(String),
    Keep(Kept),
    OnlyFolder(String, String),
    Pick(usize),
    Compare,
}

#[derive(Default)]
pub(super) struct Review {
    group: Option<Group>,
    rows: Vec<FileRow>,
    kinds: Vec<FileKind>,
    shown: Vec<u32>,
    version: u64,
    filter: String,
    least: usize,
    full_paths: bool,
    hidden: HashSet<FileKind>,
    /// Only this folder and those in it.
    folder: Option<(String, String)>,
    /// The volume and folder all rows are in.
    base: Option<(String, String)>,
    selected: Option<i64>,
    copies: Vec<FileCopy>,
    copy: usize,
    pub(super) menu: Vec<MenuItem>,
    /// The list files are picked for, and what is on it.
    list: Option<CleanupList>,
    picked: HashSet<Place>,
    pub(super) lists: Vec<CleanupList>,
    items: Vec<CleanupItem>,
    /// What the name field of a list says.
    name: String,
    pub(super) kept: Vec<Kept>,
    loading: bool,
}

/// Finds files from here: on this computer's drives, and on the hub's shares.
#[derive(Clone)]
struct Reach {
    volumes: Vec<VolumeStatus>,
    host: String,
}

impl Reach {
    fn path(&self, c: &FileCopy) -> Option<String> {
        let Some(also) = &c.also else {
            let mut all = self.volumes.iter();
            let v = all.find(|v| v.volume_id == c.volume_id && v.computer.is_none())?;
            let mount = v.mount_point.as_deref()?;
            if v.state != VolumeState::Connected {
                return None;
            }
            let whole = format!("{}/{}", mount.trim_end_matches('/'), c.path);
            return Some(super::native(&whole));
        };
        if !c.on_hub || self.host.is_empty() {
            return None;
        }
        let naming = PathNaming {
            style: match cfg!(windows) {
                true => PathStyle::Windows,
                false => PathStyle::Mac,
            },
            server: self.host.clone(),
        };
        paths::named(&naming, None, &also.path)
    }
}

/// Opening one of these would run it.
fn runs(name: &str) -> bool {
    const THESE: &str =
        " exe com bat cmd ps1 msi scr pif lnk js jse vbs vbe wsf hta reg cpl jar sh \
                         command app url ";
    THESE.contains(&format!(" {} ", ending(name)))
}

fn sure(alike: bool) -> &'static str {
    match alike {
        true => "Size and samples match",
        false => "Full match (SHA-256)",
    }
}

/// The folder all of them are in.
fn common(rows: &[FileRow]) -> Option<(String, String)> {
    let first = rows.first()?;
    let mut base: &str = &first.folder;
    for r in rows {
        if r.volume_id != first.volume_id {
            return None;
        }
        while !(r.folder.starts_with(base)
            && (base.is_empty()
                || r.folder.len() == base.len()
                || r.folder.as_bytes()[base.len()] == b'/'))
        {
            base = base.rsplit_once('/').map_or("", |(above, _)| above);
        }
    }
    Some((first.volume_id.clone(), base.to_string()))
}

impl Review {
    /// Which rows pass the filters, in order.
    fn sift(&mut self, sort: Option<crate::table::Sort>) {
        let words = self.filter.trim().to_lowercase();
        let least = SIZES[self.least].1;
        let passes = |(i, r): &(usize, &FileRow)| {
            let in_folder = self.folder.as_ref().is_none_or(|(volume, folder)| {
                let inside = r.folder.strip_prefix(folder.as_str());
                let below =
                    |rest: &str| rest.is_empty() || folder.is_empty() || rest.starts_with('/');
                *volume == r.volume_id && inside.is_some_and(below)
            });
            in_folder
                && r.bytes >= least
                && !self.hidden.contains(&self.kinds[*i])
                && (words.is_empty()
                    || r.name.to_lowercase().contains(&words)
                    || r.folder.to_lowercase().contains(&words))
        };
        let shown = self.rows.iter().enumerate().filter(passes);
        let mut shown: Vec<u32> = shown.map(|(i, _)| i as u32).collect();
        // They come largest first.
        if let Some(sort) = sort {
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
        self.shown = shown;
        self.version += 1;
    }

    fn at(&self, row: usize) -> Option<&FileRow> {
        self.rows.get(*self.shown.get(row)? as usize)
    }

    fn selected_row(&self) -> Option<&FileRow> {
        let id = self.selected?;
        self.rows.iter().find(|r| r.entry_id == id)
    }
}

fn place(r: &FileRow) -> Place {
    (r.volume_id.clone(), r.path())
}

impl AppController {
    // --- the files of a group ---------------------------------------------

    pub(super) fn open_review(&mut self, group: Group) {
        self.home.step = Step::Review(group);
        let old = std::mem::take(&mut self.review);
        // How the user likes to look at things stays.
        self.review = Review {
            group: Some(group),
            full_paths: old.full_paths,
            version: old.version + 1,
            list: old.list,
            loading: true,
            ..Review::default()
        };
        self.files.apply(FilesAction::List(group));
        self.read_list();
    }

    fn read_list(&mut self) {
        let list = self.review.list.as_ref().map(|l| l.list_id);
        self.files.apply(FilesAction::Items(list));
    }

    pub(super) fn review_screen(&self, group: Group) -> Screen {
        let (title, about) = super::home::group_words(group);
        let r = &self.review;
        let mut about = about.to_string();
        if let (Some((volume, base)), false) = (&r.base, r.full_paths) {
            about = format!("{about} Folders are inside {}.", self.whole(volume, base));
        }
        if let Some((volume, folder)) = &r.folder {
            about = format!("Only {}.", self.whole(volume, folder));
        }
        let can_pick = group != Group::Only;
        let mut buttons = vec![press("Back", Act::Home)];
        if r.folder.is_some() {
            buttons.push(press("All folders", Act::AllFolders));
        }
        if can_pick {
            let mut compare = press("Compare fully", Act::CompareFully);
            let some = r.at_least_one_alike();
            compare.enabled = some && !self.working();
            buttons.push(compare);
            let mut keep = press("Keep both...", Act::KeepBoth);
            keep.enabled = r.selected.is_some();
            buttons.push(keep);
            buttons.push(first("Open cleanup list", Act::OpenList(None)));
        }
        Screen {
            title: title.into(),
            about,
            table: true,
            buttons,
            ..Screen::default()
        }
    }

    pub(super) fn files_view(&self) -> Option<FilesView> {
        let Listing::Review(group) = self.listing() else {
            return None;
        };
        let r = &self.review;
        let mut sums: HashMap<FileKind, u64> = HashMap::new();
        for (row, kind) in r.rows.iter().zip(&r.kinds) {
            *sums.entry(*kind).or_default() += row.bytes;
        }
        let of = |kind| {
            let bytes = *sums.get(&kind)?;
            Some(KindSum {
                kind,
                bytes,
                label: format!("{} {}", kind.title(), format_size(bytes)),
                shown: !r.hidden.contains(&kind),
            })
        };
        let place_of = |c: &FileCopy| match (&c.also, c.on_hub) {
            (None, _) => "This computer".to_string(),
            (_, true) => "Your NAS".to_string(),
            (Some(a), _) => a.computer.clone().unwrap_or_default(),
        };
        let own = r.copies.first();
        let copy = |(i, c): (usize, &FileCopy)| {
            let how = match own {
                _ if i == 0 => "",
                Some(own) if own.hash.is_some() && own.hash == c.hash => sure(false),
                _ => sure(true),
            };
            let path = self.reach().path(c);
            let path = path.unwrap_or_else(|| match &c.also {
                Some(a) => self.also(a),
                None => self.whole(&c.volume_id, &c.path),
            });
            Row {
                key: i.to_string(),
                cells: vec![text(place_of(c)), text(path), text(how)],
            }
        };
        let selected = r.selected.and_then(|id| {
            let mut shown = r.shown.iter();
            shown.position(|i| r.rows[*i as usize].entry_id == id)
        });
        Some(FilesView {
            count: r.shown.len(),
            version: r.version,
            kinds: FileKind::ALL.into_iter().filter_map(of).collect(),
            filter: r.filter.clone(),
            least: r.least,
            full_paths: r.full_paths,
            can_pick: group != Group::Only,
            selected,
            copies: Table {
                columns: vec![
                    left("Where", 16),
                    left("Every copy", 90),
                    left("Compared by", 24),
                ],
                rows: r.copies.iter().enumerate().map(copy).collect(),
            },
            copy: (!r.copies.is_empty()).then_some(r.copy),
        })
    }

    /// The columns of the list of files.
    pub(super) fn files_columns(&self, group: Group) -> Table {
        let mut columns = vec![left("Name", 40), left("Folder", 60), right("Size", 11)];
        if group != Group::Only {
            columns.push(left("Compared by", 24));
        }
        Table {
            columns,
            rows: Vec::new(),
        }
    }

    /// One row of the list of files, for a shell that draws it now.
    pub fn file_row(&self, row: usize) -> Option<FileCells> {
        let r = &self.review;
        let f = r.at(row)?;
        let folder = match (&r.base, r.full_paths) {
            (Some((_, base)), false) => {
                let rest = f.folder.strip_prefix(base.as_str()).unwrap_or(&f.folder);
                super::native(rest.trim_start_matches('/'))
            }
            _ => self.whole(&f.volume_id, &f.folder),
        };
        let mut cells = vec![
            text(f.name.clone()),
            text(folder),
            Cell::Size(Some(f.bytes)),
        ];
        if r.group != Some(Group::Only) {
            cells.push(text(sure(f.alike)));
        }
        Some(FileCells {
            kind: FileKind::of(&f.name),
            picked: r.picked.contains(&place(f)),
            cells,
        })
    }

    pub(super) fn review_status(&self) -> String {
        let r = &self.review;
        if r.loading {
            return "Reading the list...".into();
        }
        let shown: u64 = r.shown.iter().map(|i| r.rows[*i as usize].bytes).sum();
        let mut out = format!(
            "{}, {}",
            counted(r.shown.len() as u64, "file"),
            format_size(shown)
        );
        if r.shown.len() < r.rows.len() {
            out.push_str(&format!(" of {}", r.rows.len()));
        }
        if r.rows.len() >= MOST {
            out.push_str(", the largest ones");
        }
        if let (Some(list), false) = (&r.list, r.picked.is_empty()) {
            let files = counted(r.picked.len() as u64, "file");
            out.push_str(&format!(". {files} on the list \"{}\"", list.name));
        }
        out
    }

    pub(super) fn sift(&mut self) {
        let sort = self.sorts.get(&self.listing()).copied();
        self.review.sift(sort);
    }

    fn reach(&self) -> Reach {
        let host = self.hub.as_deref().unwrap_or_default();
        Reach {
            volumes: self.data.volumes.clone(),
            host: host.rsplit_once(':').map_or(host, |(h, _)| h).to_string(),
        }
    }

    // --- what the user does there -----------------------------------------

    pub(super) fn select_file(&mut self, row: Option<usize>) {
        let r = &mut self.review;
        let id = row.and_then(|i| r.at(i)).map(|f| f.entry_id);
        if id != r.selected {
            r.selected = id;
            r.copies.clear();
            if let Some(id) = id {
                self.files.apply(FilesAction::Copies(id));
            }
        }
    }

    pub(super) fn select_copy(&mut self, row: Option<usize>) {
        if let Some(row) = row.filter(|r| *r < self.review.copies.len()) {
            self.review.copy = row;
        }
    }

    pub(super) fn filter(&mut self, words: String) {
        self.review.filter = words;
        self.sift();
    }

    pub(super) fn least_size(&mut self, which: usize) {
        self.review.least = which.min(SIZES.len() - 1);
        self.sift();
    }

    pub(super) fn show_kind(&mut self, which: usize) {
        let kinds = self.files_view().map(|v| v.kinds).unwrap_or_default();
        if let Some(k) = kinds.get(which) {
            if !self.review.hidden.remove(&k.kind) {
                self.review.hidden.insert(k.kind);
            }
            self.sift();
        }
    }

    pub(super) fn full_paths(&mut self) {
        self.review.full_paths = !self.review.full_paths;
        self.review.version += 1;
    }

    /// Put these rows on the cleanup list, or take them off it when all of them are.
    pub(super) fn pick(&mut self, rows: Vec<usize>) {
        let r = &mut self.review;
        let Some(list) = r.list.as_ref().map(|l| l.list_id) else {
            return;
        };
        if r.group == Some(Group::Only) {
            return;
        }
        let places: Vec<Place> = rows.iter().filter_map(|i| r.at(*i)).map(place).collect();
        let on = !places.iter().all(|p| r.picked.contains(p));
        for p in &places {
            if on {
                r.picked.insert(p.clone());
            } else {
                r.picked.remove(p);
            }
        }
        r.version += 1;
        self.files.apply(FilesAction::Pick { list, places, on });
    }

    pub(super) fn pick_all(&mut self) {
        self.pick((0..self.review.shown.len()).collect());
    }

    fn keep_choices(&self) -> Vec<MenuItem> {
        let Some(f) = self.review.selected_row() else {
            return Vec::new();
        };
        let volume_id = f.volume_id.clone();
        let folder = f.folder.rsplit('/').next().unwrap_or_default();
        let mut out = vec![
            MenuItem {
                label: format!("Keep both of {}", f.name),
                what: Chosen::Keep(Kept::File {
                    volume_id: volume_id.clone(),
                    path: f.path(),
                }),
            },
            MenuItem {
                label: format!("Keep both of everything in {folder}"),
                what: Chosen::Keep(Kept::Folder {
                    volume_id,
                    path: f.folder.to_string(),
                }),
            },
        ];
        let end = ending(&f.name);
        if !end.is_empty() {
            out.push(MenuItem {
                label: format!("Keep both of all .{end} files"),
                what: Chosen::Keep(Kept::Type(end)),
            });
        }
        out
    }

    fn pop_up(&mut self, menu: Vec<MenuItem>) -> Vec<AppEffect> {
        if menu.is_empty() {
            return Vec::new();
        }
        let labels = menu.iter().map(|m| m.label.clone()).collect();
        self.review.menu = menu;
        vec![AppEffect::Menu(labels)]
    }

    /// The right mouse button on a file, or on one of its copies.
    pub(super) fn context(&mut self, on_copy: bool) -> Vec<AppEffect> {
        let r = &self.review;
        let Some(f) = r.selected_row() else {
            return Vec::new();
        };
        let c = match on_copy {
            true => r.copies.get(r.copy),
            false => r.copies.first(),
        };
        let mut menu = Vec::new();
        if let Some(path) = c.and_then(|c| self.reach().path(c)) {
            let item = |label: &str, what| MenuItem {
                label: label.into(),
                what,
            };
            if !runs(&path) {
                menu.push(item("Open", Chosen::Open(path.clone().into())));
            }
            menu.push(item("Show in folder", Chosen::Reveal(path.clone().into())));
            menu.push(item("Copy path", Chosen::CopyText(path)));
        }
        if !on_copy {
            menu.push(MenuItem {
                label: "List only this folder".into(),
                what: Chosen::OnlyFolder(f.volume_id.clone(), f.folder.to_string()),
            });
            if r.group != Some(Group::Only) {
                let at = r.shown.iter();
                let mut at = at.map(|i| r.rows[*i as usize].entry_id);
                if let Some(row) = at.position(|id| id == f.entry_id) {
                    menu.push(MenuItem {
                        label: match r.picked.contains(&place(f)) {
                            true => "Take off the cleanup list".into(),
                            false => "Put on the cleanup list".into(),
                        },
                        what: Chosen::Pick(row),
                    });
                }
                if f.alike && !self.working() {
                    menu.push(MenuItem {
                        label: "Compare fully".into(),
                        what: Chosen::Compare,
                    });
                }
                menu.extend(self.keep_choices());
            }
        }
        self.pop_up(menu)
    }

    /// A double click: show the file where it is.
    pub(super) fn reveal(&self, on_copy: bool) -> Vec<AppEffect> {
        let r = &self.review;
        let c = match on_copy {
            true => r.copies.get(r.copy),
            false => r.copies.first(),
        };
        let path = c.and_then(|c| self.reach().path(c));
        path.map(|p| AppEffect::Reveal(p.into()))
            .into_iter()
            .collect()
    }

    pub(super) fn chosen(&mut self, which: Option<usize>) -> Vec<AppEffect> {
        let menu = std::mem::take(&mut self.review.menu);
        let Some(item) = which.and_then(|i| menu.into_iter().nth(i)) else {
            return Vec::new();
        };
        match item.what {
            Chosen::Open(path) => return vec![AppEffect::OpenFile(path)],
            Chosen::Reveal(path) => return vec![AppEffect::Reveal(path)],
            Chosen::CopyText(text) => return vec![AppEffect::CopyText(text)],
            Chosen::Keep(what) => {
                self.files.apply(FilesAction::Keep {
                    which: vec![what],
                    on: true,
                });
            }
            Chosen::OnlyFolder(volume, folder) => {
                self.review.folder = Some((volume, folder));
                self.sift();
            }
            Chosen::Pick(row) => self.pick(vec![row]),
            Chosen::Compare => return self.compare_fully(true),
        }
        vec![AppEffect::Redraw]
    }

    pub(super) fn all_folders(&mut self) {
        self.review.folder = None;
        self.sift();
    }

    pub(super) fn keep_both(&mut self) -> Vec<AppEffect> {
        let menu = self.keep_choices();
        self.pop_up(menu)
    }

    pub(super) fn unkeep(&mut self, which: usize) {
        if let Some(what) = self.review.kept.get(which).cloned() {
            self.files.apply(FilesAction::Keep {
                which: vec![what],
                on: false,
            });
        }
    }

    /// Read files in full here, and have the hub do so with its copies. The picked ones that are
    /// only alike, else the selected one.
    pub(super) fn compare_fully(&mut self, only_selected: bool) -> Vec<AppEffect> {
        let r = &self.review;
        let mut entries: Vec<i64> = match self.home.step {
            Step::List => {
                let left = r.items.iter();
                let left = left.filter(|i| i.go.as_ref().err() == Some(&Obstacle::NotCertain));
                left.filter_map(|i| i.entry_id).collect()
            }
            _ if only_selected => Vec::new(),
            _ => {
                let picked = r.rows.iter().filter(|f| f.alike);
                let picked = picked.filter(|f| r.picked.contains(&place(f)));
                picked.map(|f| f.entry_id).collect()
            }
        };
        if entries.is_empty() {
            entries.extend(r.selected_row().filter(|f| f.alike).map(|f| f.entry_id));
        }
        if entries.is_empty() || self.working() {
            return Vec::new();
        }
        self.confirm = entries.clone();
        self.leave_waiting();
        let effects = self.compare.apply(CompareAction::ReadInFull {
            db: self.db.clone(),
            entries,
            full_speed: self.home.at_full_speed(),
        });
        let mut out = self.compare_effects(effects);
        out.push(AppEffect::Redraw);
        out
    }

    // --- cleanup lists ----------------------------------------------------

    pub(super) fn open_lists(&mut self) {
        self.home.step = Step::Lists;
        self.files.apply(FilesAction::Lists);
    }

    pub(super) fn open_list(&mut self, which: Option<i64>) {
        if let Some(id) = which {
            let mut all = self.review.lists.iter();
            self.review.list = all.find(|l| l.list_id == id).cloned();
        }
        if let Some(list) = &self.review.list {
            self.review.name = list.name.clone();
        }
        self.home.step = Step::List;
        self.review.loading = true;
        self.read_list();
    }

    pub(super) fn new_list(&mut self) {
        let n = self.review.lists.len() + 1;
        self.files
            .apply(FilesAction::Create(format!("Cleanup {n}")));
    }

    pub(super) fn lists_screen(&self) -> Screen {
        let lines = self.review.lists.iter().map(|l| {
            let mut one = line(l.name.clone(), counted(l.files, "file"));
            one.amount = format_size(l.bytes);
            one.with(Control::Button("Open"), Act::OpenList(Some(l.list_id)))
        });
        Screen {
            title: "Cleanup lists".into(),
            about: "Files you picked to be rid of. Each list becomes a script that you run.".into(),
            lines: lines.collect(),
            buttons: vec![first("New list", Act::NewList), press("Back", Act::Home)],
            ..Screen::default()
        }
    }

    pub(super) fn list_screen(&self) -> Screen {
        let r = &self.review;
        let reach = self.reach();
        let can_go = |i: &&CleanupItem| {
            let stays = i.go.as_ref().map_or(&[][..], |pair| &pair.1);
            stays.iter().any(|c| reach.path(c).is_some())
        };
        let ready = r.items.iter().filter(can_go);
        let bytes: u64 = ready.clone().map(|i| i.bytes).sum();
        let ready = ready.count();
        let unsure = |i: &&CleanupItem| i.go.as_ref().err() == Some(&Obstacle::NotCertain);
        let unsure = r.items.iter().filter(unsure).count();
        let mut script = first("Create script", Act::CreateScript);
        script.enabled = ready > 0;
        let mut compare = press("Compare fully", Act::CompareFully);
        compare.enabled = unsure > 0 && !self.working();
        let mut off = press("Take off the list", Act::TakeOff);
        off.enabled = self.selected.contains_key(&Listing::Cleanup);
        let mut about = format!(
            "{} ready, {}. Nothing is removed until you run the script.",
            counted(ready as u64, "file"),
            format_size(bytes)
        );
        if unsure > 0 {
            let files = counted(unsure as u64, "file");
            about = format!("{about} {files} have to be compared fully first.");
        }
        Screen {
            title: "Cleanup list".into(),
            about,
            table: true,
            lines: vec![super::home::Line {
                control: Control::Field(r.name.clone()),
                ..line("Name", "")
            }],
            buttons: vec![
                script,
                compare,
                off,
                press("Delete list", Act::DeleteList),
                press("Back", Act::Lists),
            ],
            ..Screen::default()
        }
    }

    pub(super) fn list_table(&self) -> Table {
        let row = |i: &CleanupItem| {
            let (state, stays) = match &i.go {
                Ok(pair) => {
                    let reach = self.reach();
                    match pair.1.iter().find_map(|c| reach.path(c)) {
                        Some(path) => ("Ready", path),
                        None => ("Other copy out of reach", String::new()),
                    }
                }
                Err(Obstacle::NotCertain) => ("Compare fully first", String::new()),
                Err(Obstacle::LastCopy) => ("All copies are on the list", String::new()),
                Err(Obstacle::Gone) => ("Has no copy any more", String::new()),
            };
            Row {
                key: format!("{}|{}", i.volume_id, i.path),
                cells: vec![
                    text(self.whole(&i.volume_id, &i.path)),
                    Cell::Size(Some(i.bytes)),
                    text(state),
                    text(stays),
                ],
            }
        };
        Table {
            columns: vec![
                left("File", 62),
                right("Size", 11),
                left("State", 26),
                left("Copy that stays", 62),
            ],
            rows: self.review.items.iter().map(row).collect(),
        }
    }

    pub(super) fn list_name(&mut self, name: String) {
        self.review.name = name;
    }

    /// Store the name if it was changed.
    pub(super) fn store_name(&mut self) {
        let name = self.review.name.trim().to_string();
        if let Some(list) = &mut self.review.list {
            if !name.is_empty() && name != list.name {
                list.name = name.clone();
                self.files.apply(FilesAction::Rename(list.list_id, name));
            }
        }
    }

    pub(super) fn take_off(&mut self) {
        let key = self.selected.remove(&Listing::Cleanup);
        let list = self.review.list.as_ref().map(|l| l.list_id);
        if let (Some(key), Some(list)) = (key, list) {
            if let Some((volume, path)) = key.split_once('|') {
                let places = vec![(volume.to_string(), path.to_string())];
                let on = false;
                self.files.apply(FilesAction::Pick { list, places, on });
                self.read_list();
            }
        }
    }

    pub(super) fn delete_list(&mut self) -> Vec<AppEffect> {
        let Some(list) = &self.review.list else {
            return Vec::new();
        };
        let text = "The files on it stay where they are. A script you made from it stays too.";
        let title = format!("Delete the list \"{}\"?", list.name);
        let question = Question::DeleteList(list.list_id);
        let choices = vec!["Delete list", "Cancel"];
        self.ask_user(question, &title, text.into(), choices, 1)
    }

    pub(super) fn list_deleted(&mut self, list: i64) {
        self.review.list = None;
        self.review.picked.clear();
        self.files.apply(FilesAction::Remove(list));
        self.open_lists();
    }

    pub(super) fn create_script(&mut self) -> Vec<AppEffect> {
        if !cfg!(windows) {
            return vec![AppEffect::Alert {
                title: "Not on this system yet".into(),
                text: "Scripts are made for Windows so far.".into(),
            }];
        }
        self.store_name();
        if let Some(list) = self.review.list.clone() {
            let reach = self.reach();
            let whole = Box::new(move |c: &FileCopy| reach.path(c));
            self.files.apply(FilesAction::Script { list, whole });
        }
        Vec::new()
    }

    // --- answers ----------------------------------------------------------

    pub(super) fn files_effects(&mut self, effects: Vec<FilesEffect>) -> Vec<AppEffect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                FilesEffect::Listed(group, rows) if self.review.group == Some(group) => {
                    let r = &mut self.review;
                    r.base = common(&rows);
                    r.kinds = rows.iter().map(|f| FileKind::of(&f.name)).collect();
                    r.rows = rows;
                    r.loading = false;
                    if r.selected_row().is_none() {
                        r.selected = None;
                        r.copies.clear();
                    }
                    self.sift();
                }
                FilesEffect::Listed(..) => {}
                FilesEffect::Copies(id, copies) if self.review.selected == Some(id) => {
                    self.review.copy = 1.min(copies.len().saturating_sub(1));
                    self.review.copies = copies;
                }
                FilesEffect::Copies(..) => {}
                FilesEffect::Kept(all) => self.review.kept = all,
                FilesEffect::Changed => {
                    self.files.apply(FilesAction::Kept);
                    self.files_changed();
                    self.ask(crate::show::ShowAction::Whereabouts);
                }
                FilesEffect::Lists(lists) => {
                    if let Some(current) = &mut self.review.list {
                        let mut all = lists.iter();
                        if let Some(now) = all.find(|l| l.list_id == current.list_id) {
                            *current = now.clone();
                        }
                    }
                    self.review.lists = lists;
                }
                FilesEffect::Items { list, items } => {
                    let r = &mut self.review;
                    let place = |i: &CleanupItem| (i.volume_id.clone(), i.path.clone());
                    r.picked = items.iter().map(place).collect();
                    r.items = items;
                    if r.list.as_ref().map(|l| l.list_id) != list.as_ref().map(|l| l.list_id)
                        || r.name.is_empty()
                    {
                        r.name = list.as_ref().map_or(String::new(), |l| l.name.clone());
                    }
                    r.list = list;
                    if self.home.step == Step::List {
                        r.loading = false;
                    }
                    r.version += 1;
                }
                FilesEffect::Written {
                    path,
                    files,
                    left_out,
                } => {
                    let mut text = format!(
                        "It has {}. Right-click it and choose \"Run with PowerShell\". It lists what \
                         it will do and asks before it begins, checks each file again, and moves it \
                         to the Recycle Bin.",
                        counted(files as u64, "file")
                    );
                    if left_out > 0 {
                        let files = counted(left_out as u64, "file");
                        text.push_str(&format!(
                            "\n\nLeft out: {files} that cannot go now. The list says why."
                        ));
                    }
                    let choices = vec!["Show in folder", "Close"];
                    let title = "The script is ready";
                    let question = Question::Script(path);
                    out.extend(self.ask_user(question, title, text, choices, 0));
                }
                FilesEffect::Failed(f) => {
                    self.review.loading = false;
                    out.push(AppEffect::Alert {
                        title: "That did not work".into(),
                        text: f.message,
                    });
                }
            }
            out.push(AppEffect::Redraw);
        }
        out
    }

    /// The groups are others now: read again what is on the screen.
    pub(super) fn files_changed(&mut self) {
        match self.home.step {
            Step::Review(group) => {
                self.files.apply(FilesAction::List(group));
                if let Some(id) = self.review.selected {
                    self.files.apply(FilesAction::Copies(id));
                }
            }
            Step::List => self.read_list(),
            _ => {}
        }
        self.files.apply(FilesAction::Lists);
    }

    /// The hub was asked about these; it answers with the next sync.
    pub(super) fn ask_hub_to_confirm(&mut self) -> Vec<AppEffect> {
        let confirm = std::mem::take(&mut self.confirm);
        match self.hub.is_some() && !confirm.is_empty() && !self.working() {
            true => self.talk(LinkAction::Sync {
                compare: true,
                confirm,
            }),
            false => Vec::new(),
        }
    }
}

impl Review {
    fn at_least_one_alike(&self) -> bool {
        let picked = |f: &&FileRow| self.picked.contains(&place(f));
        let selected = self.selected_row().is_some_and(|f| f.alike);
        selected || self.rows.iter().filter(|f| f.alike).any(|f| picked(&f))
    }
}
