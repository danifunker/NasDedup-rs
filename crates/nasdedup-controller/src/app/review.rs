//! Looking through the files of one line of the home screen: filters, which types take how much,
//! where each file's copies are, what is wanted twice, and picking files for a cleanup list.
//!
//! They are listed one by one, as pairs of folders or by type ([`Level`]); what is behind a row of
//! folders or of a type is every file of it that passes the filters. [`crate::found`] does the
//! counting, and the web pages use it too.
//!
//! There may be hundreds of thousands, so a shell asks for a row when it draws it
//! ([`AppController::file_row`]) and nothing is made for the others.

use std::collections::HashSet;
use std::path::PathBuf;

use nasdedup_core::cleanup::Place;

use super::home::{first, line, press, Act, Control, Screen, Step};
use super::{counted, left, right, text, AppController, AppEffect, Listing, Question};
use crate::compare::CompareAction;
use crate::files::{places_of, seen_words, FilesAction, FilesEffect, MOST};
use crate::found::{FolderSum, Found, Level, Pair, Pattern, Shown, Side, TypeSum, Which, Wish};
use crate::link::LinkAction;
use crate::table::{format_size, Cell, Row, Table};
use crate::{
    ending, paths, Also, CleanupItem, CleanupList, Controller, FileCopy, FileRow, Group, Kept,
    LeaveOut, Obstacle, PathNaming, PathStyle, VolumeState, VolumeStatus,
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
    /// See whether the files of a row are still there.
    Look(usize),
    /// Let the copies in this folder stay rather than those in the other.
    Prefer(Place, Option<Place>),
    Forget(Place),
    /// The files behind a row.
    Files(usize),
    /// Show everything, or use this list of what is left out.
    UseOuts(Option<i64>),
    NewOuts,
    EditOuts,
    /// Leave out this too.
    Pattern(String),
}

#[derive(Default)]
pub(super) struct Review {
    group: Option<Group>,
    found: Found,
    pub(super) level: Level,
    shown: Shown,
    folders: Vec<FolderSum>,
    types: Vec<TypeSum>,
    /// Of each row of folders or types, whether all its files are on the cleanup list.
    whole: Vec<bool>,
    version: u64,
    filter: String,
    least: usize,
    full_paths: bool,
    hidden: HashSet<FileKind>,
    /// Only this folder and those in it.
    folder: Option<Place>,
    /// Only files that are in one of these two folders and have a copy in the other.
    only: Option<[Place; 2]>,
    /// The selected row of the folders or types.
    row: Option<usize>,
    /// The lists of what is not shown, and the one in use.
    outs: Vec<LeaveOut>,
    out: Option<i64>,
    /// The volume and folder all rows are in.
    base: Option<(String, String)>,
    selected: Option<i64>,
    copies: Vec<FileCopy>,
    copy: usize,
    pub(super) menu: Vec<MenuItem>,
    /// The list files are picked for, and what is on it.
    pub(super) list: Option<CleanupList>,
    picked: HashSet<Place>,
    pub(super) lists: Vec<CleanupList>,
    pub(super) items: Vec<CleanupItem>,
    /// What the name field of a list says.
    name: String,
    /// What a folder is called where a script runs, as it is typed.
    pub(super) prefix: String,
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
pub(super) fn runs(name: &str) -> bool {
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

/// The folder all of them are in, and all copies that stay on the same drive.
fn common(rows: &[FileRow]) -> Option<(String, String)> {
    let first = rows.first()?;
    let mut base: &str = &first.folder;
    let mut rise = |folder: &str| {
        while !nasdedup_core::views::is_in(folder, base) {
            base = base.rsplit_once('/').map_or("", |(above, _)| above);
        }
    };
    for r in rows {
        if r.volume_id != first.volume_id {
            return None;
        }
        rise(&r.folder);
        let near = r.stays.as_ref().map(|s| &s.folder);
        let near = near.filter(|f| f.computer.is_none() && *f.volume_id == *first.volume_id);
        if let Some(f) = near {
            rise(&f.path);
        }
    }
    Some((first.volume_id.to_string(), base.to_string()))
}

impl Review {
    /// Which files pass the filters, and the rows of them.
    fn sift(&mut self, sort: Option<crate::table::Sort>, ways: &dyn Fn(&Also) -> [String; 2]) {
        let out = self.outs.iter().find(|l| Some(l.list_id) == self.out);
        let pair = self.only.as_ref().map(|only| {
            let mut all = self.found.pairs.iter();
            let same = |p: &Pair| {
                let stays = p.stays.as_ref().map(Side::place);
                let both = (Some(p.goes.place()), stays);
                let [a, b] = [Some(only[0].clone()), Some(only[1].clone())];
                both == (a.clone(), b.clone()) || both == (b, a)
            };
            all.position(same).unwrap_or(usize::MAX)
        });
        let wish = Wish {
            words: self.filter.clone(),
            out: out.map_or(Vec::new(), |l| Pattern::all(&l.patterns)),
            hidden: self.hidden.clone(),
            least: SIZES[self.least].1,
            pair,
            folder: self.folder.clone(),
        };
        self.shown = self.found.shown(&wish, ways);
        (self.folders, self.types) = (Vec::new(), Vec::new());
        match self.level {
            Level::Files => {
                if let Some(sort) = sort {
                    self.found.sort_files(&mut self.shown.files, sort);
                }
            }
            Level::Folders => {
                self.folders = self.found.folders(&self.shown.files);
                if let Some(sort) = sort {
                    self.found.sort_folders(&mut self.folders, sort);
                }
            }
            Level::Types => {
                self.types = self.found.types(&self.shown.files);
                if let Some(sort) = sort {
                    match sort.column {
                        0 => self.types.sort_by_key(|t| t.kind.title()),
                        1 => self.types.sort_by_key(|t| t.sum.files),
                        _ => self.types.sort_by_key(|t| t.sum.bytes),
                    }
                    if sort.descending {
                        self.types.reverse();
                    }
                }
            }
        }
        self.version += 1;
        self.row = None;
        self.see_picked();
        // What is not listed is not selected either, nor are its copies shown.
        let listed = self.level == Level::Files;
        let mut ids = self.shown.files.iter();
        let mut ids = ids.by_ref().map(|i| self.found.rows[*i as usize].entry_id);
        if self
            .selected
            .is_some_and(|id| !listed || !ids.any(|l| l == id))
        {
            self.selected = None;
            self.copies.clear();
        }
    }

    /// See which rows have all their files on the list; once, and not for each that is drawn.
    fn see_picked(&mut self) {
        self.whole = vec![!self.picked.is_empty(); self.count()];
        if self.level == Level::Files || self.picked.is_empty() {
            return;
        }
        let rows: std::collections::HashMap<usize, usize> = match self.level {
            Level::Folders => self
                .folders
                .iter()
                .enumerate()
                .map(|(i, f)| (f.pair, i))
                .collect(),
            _ => self
                .types
                .iter()
                .enumerate()
                .map(|(i, t)| (t.kind as usize, i))
                .collect(),
        };
        for i in self.shown.files.iter().map(|i| *i as usize) {
            let key = match self.level {
                Level::Folders => self.found.pair_of(i),
                _ => self.found.kinds[i] as usize,
            };
            let row = rows[&key];
            if self.whole[row] && !self.picked.contains(&place(&self.found.rows[i])) {
                self.whole[row] = false;
            }
        }
    }

    fn count(&self) -> usize {
        match self.level {
            Level::Files => self.shown.files.len(),
            Level::Folders => self.folders.len(),
            Level::Types => self.types.len(),
        }
    }

    fn at(&self, row: usize) -> Option<&FileRow> {
        self.found.rows.get(*self.shown.files.get(row)? as usize)
    }

    /// Every file behind a row, whichever way they are listed.
    fn behind(&self, row: usize) -> Vec<&FileRow> {
        let all = || self.shown.files.iter().map(|i| *i as usize);
        let file = |i: usize| &self.found.rows[i];
        match self.level {
            Level::Files => self.at(row).into_iter().collect(),
            Level::Folders => match self.folders.get(row) {
                Some(f) => all()
                    .filter(|i| self.found.pair_of(*i) == f.pair)
                    .map(file)
                    .collect(),
                None => Vec::new(),
            },
            Level::Types => match self.types.get(row) {
                Some(t) => all()
                    .filter(|i| self.found.kinds[*i] == t.kind)
                    .map(file)
                    .collect(),
                None => Vec::new(),
            },
        }
    }

    /// The pair of folders the selected row is about, and its number of files.
    fn selected_pair(&self) -> Option<&Pair> {
        match self.level {
            Level::Folders => {
                let f = self.folders.get(self.row?)?;
                self.found.pairs.get(f.pair)
            }
            Level::Files => {
                let id = self.selected?;
                let at = self.found.rows.iter().position(|r| r.entry_id == id)?;
                self.found.pairs.get(self.found.pair_of(at))
            }
            Level::Types => None,
        }
    }

    fn out_list(&self) -> Option<&LeaveOut> {
        self.outs.iter().find(|l| Some(l.list_id) == self.out)
    }

    fn selected_row(&self) -> Option<&FileRow> {
        let id = self.selected?;
        self.found.rows.iter().find(|r| r.entry_id == id)
    }
}

fn look_choice(row: usize) -> MenuItem {
    MenuItem {
        label: "Quick refresh files".into(),
        what: Chosen::Look(row),
    }
}

fn place(r: &FileRow) -> Place {
    (r.volume_id.to_string(), r.path())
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
            level: old.level,
            outs: old.outs,
            out: old.out,
            loading: true,
            ..Review::default()
        };
        self.files.apply(FilesAction::LeaveOuts(None));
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
        if let Some([a, b]) = &r.only {
            let (a, b) = (self.whole(&a.0, &a.1), self.whole(&b.0, &b.1));
            about = format!("Only what is in both {a} and {b}.");
        }
        if let Some(list) = r.out_list() {
            about = format!("Without \"{}\". {about}", list.name);
        }
        let can_pick = group != Group::Only;
        let mut buttons = vec![press("Back", Act::Home)];
        if r.folder.is_some() || r.only.is_some() {
            buttons.push(press("All folders", Act::AllFolders));
        } else if r.level != Level::Folders {
            buttons.push(press("Folders", Act::Show(Level::Folders)));
        }
        if r.level != Level::Files {
            buttons.push(press("Files", Act::Show(Level::Files)));
        }
        if r.level != Level::Types {
            buttons.push(press("File types", Act::Show(Level::Types)));
        }
        buttons.push(press("Leave out...", Act::LeaveOuts));
        if can_pick {
            let mut stays = press("Which stays...", Act::WhichStays);
            stays.enabled = r.selected.is_some()
                || !r.found.keeps.is_empty()
                || !self.prefer_choices().is_empty();
            buttons.push(stays);
            let mut compare = press("Compare fully", Act::CompareFully);
            let some = r.at_least_one_alike();
            compare.enabled = some && !self.working();
            buttons.push(compare);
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
        let Listing::Review(group, level) = self.listing() else {
            return None;
        };
        let r = &self.review;
        let of = |kind| {
            let bytes = *r.shown.kinds.get(&kind)?;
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
        let selected = match level {
            Level::Files => r.selected.and_then(|id| {
                let mut shown = r.shown.files.iter();
                shown.position(|i| r.found.rows[*i as usize].entry_id == id)
            }),
            _ => r.row,
        };
        let (columns, rows) = match level {
            Level::Folders => (
                vec![
                    left("Which", 16),
                    left("The two folders", 90),
                    left("How they look", 40),
                ],
                r.selected_pair().map_or(Vec::new(), |p| self.two_sides(p)),
            ),
            Level::Types => (
                vec![left("Ending", 16), right("Files", 10), right("Size", 12)],
                self.endings(),
            ),
            Level::Files => (
                vec![
                    left("Where", 16),
                    left("Every copy", 90),
                    left("Compared by", 24),
                ],
                r.copies.iter().enumerate().map(copy).collect(),
            ),
        };
        let has_copies = level == Level::Files && !r.copies.is_empty();
        Some(FilesView {
            count: r.count(),
            version: r.version,
            kinds: FileKind::ALL.into_iter().filter_map(of).collect(),
            filter: r.filter.clone(),
            least: r.least,
            full_paths: r.full_paths,
            can_pick: group != Group::Only,
            selected,
            copies: Table { columns, rows },
            copy: has_copies.then_some(r.copy),
        })
    }

    /// The folder whose files may go and the one whose files stay.
    fn two_sides(&self, pair: &Pair) -> Vec<Row> {
        let row = |which: &str, s: &Side| {
            let mut how = counted(s.folders as u64, "folder");
            if s.organized {
                how.push_str(", looks organized");
            }
            Row {
                key: which.into(),
                cells: vec![text(which), text(self.also(&s.at)), text(how)],
            }
        };
        let (goes, stays) = match self.review.group {
            Some(Group::Only) => ("Here", ""),
            _ => ("Extra copies", "These stay"),
        };
        let mut out = vec![row(goes, &pair.goes)];
        out.extend(pair.stays.as_ref().map(|s| row(stays, s)));
        out
    }

    /// The endings of the selected type.
    fn endings(&self) -> Vec<Row> {
        let r = &self.review;
        let kind = r.row.and_then(|i| r.types.get(i));
        let of = |(end, sum): &(String, crate::found::Sum)| Row {
            key: end.clone(),
            cells: vec![
                text(match end.as_str() {
                    "" => "No ending".to_string(),
                    end => format!(".{end}"),
                }),
                Cell::Count(sum.files),
                Cell::Size(Some(sum.bytes)),
            ],
        };
        kind.map_or(Vec::new(), |t| t.ends.iter().map(of).collect())
    }

    /// The columns of the list of files.
    pub(super) fn files_columns(&self, group: Group, level: Level) -> Table {
        let certain = || left("Compared by", 24);
        let mut columns = match level {
            Level::Files => vec![left("Name", 40), left("Folder", 60), right("Size", 11)],
            Level::Folders => vec![left("Folder", 50), right("Files", 9), right("Size", 11)],
            Level::Types => vec![left("Type", 30), right("Files", 10), right("Size", 12)],
        };
        if group != Group::Only {
            columns.push(certain());
            if level == Level::Folders {
                columns.push(left("The copies that stay are in", 56));
            }
        }
        Table {
            columns,
            rows: Vec::new(),
        }
    }

    /// One row of the list of files, for a shell that draws it now.
    pub fn file_row(&self, row: usize) -> Option<FileCells> {
        let r = &self.review;
        match r.level {
            Level::Folders => return self.folder_row(row),
            Level::Types => {
                let t = r.types.get(row)?;
                let mut cells = vec![
                    text(t.kind.title()),
                    Cell::Count(t.sum.files),
                    Cell::Size(Some(t.sum.bytes)),
                ];
                if r.group != Some(Group::Only) {
                    cells.push(text(t.sum.sure()));
                }
                return Some(FileCells {
                    kind: t.kind,
                    picked: self.all_picked(row),
                    cells,
                });
            }
            Level::Files => {}
        }
        let f = r.at(row)?;
        let folder = self.inside(&f.volume_id, &f.folder);
        let folder = folder.unwrap_or_else(|| self.whole(&f.volume_id, &f.folder));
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

    /// A path without the folder all of them are in, unless the user wants whole ones.
    fn inside(&self, volume: &str, path: &str) -> Option<String> {
        let r = &self.review;
        let (of, base) = r.base.as_ref().filter(|_| !r.full_paths)?;
        if of != volume || !nasdedup_core::views::is_in(path, base) {
            return None;
        }
        let rest = path[base.len()..].trim_start_matches('/');
        Some(super::native(if rest.is_empty() { "." } else { rest }))
    }

    fn all_picked(&self, row: usize) -> bool {
        self.review.whole.get(row) == Some(&true)
    }

    fn folder_row(&self, row: usize) -> Option<FileCells> {
        let r = &self.review;
        let f = r.folders.get(row)?;
        let pair = &r.found.pairs[f.pair];
        // One file is named, since there is nothing else to say of its folder.
        let only = f.only.map(|i| &r.found.rows[i]);
        let whole = |at: &Also, name: Option<&str>| {
            let path = match name {
                Some(name) => format!("{}/{name}", at.path),
                None => at.path.clone(),
            };
            let near = self.inside(&at.volume_id, &path);
            let near = near.filter(|_| at.computer.is_none());
            near.unwrap_or_else(|| self.also(&Also { path, ..at.clone() }))
        };
        let neat = |side: &Side| match side.organized {
            true => " (looks organized)",
            false => "",
        };
        let goes = match only {
            Some(f) => whole(&pair.goes.at_folder(&f.folder), Some(&f.name)),
            None => whole(&pair.goes.at, None),
        };
        let goes = format!("{goes}{}", neat(&pair.goes));
        let mut cells = vec![
            text(goes),
            Cell::Count(f.sum.files),
            Cell::Size(Some(f.sum.bytes)),
        ];
        if r.group != Some(Group::Only) {
            cells.push(text(f.sum.sure()));
            let mut stays = match (only.and_then(|f| f.stays.as_ref()), &pair.stays) {
                (Some(s), _) => whole(&s.folder, Some(&s.name)),
                (None, Some(s)) => whole(&s.at, None),
                _ => String::new(),
            };
            stays.push_str(pair.stays.as_ref().map_or("", neat));
            cells.push(text(stays));
        }
        Some(FileCells {
            kind: f.kind,
            picked: self.all_picked(row),
            cells,
        })
    }

    pub(super) fn review_status(&self) -> String {
        let r = &self.review;
        if r.loading {
            return "Reading the list...".into();
        }
        let many = r.shown.files.len();
        let mut out = format!(
            "{}, {}",
            counted(many as u64, "file"),
            format_size(r.shown.sum.bytes)
        );
        if many < r.found.rows.len() {
            out.push_str(&format!(" of {}", r.found.rows.len()));
        }
        if r.found.rows.len() >= MOST {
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
        let mut review = std::mem::take(&mut self.review);
        review.sift(sort, &|a| self.ways(a));
        self.review = review;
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
        if r.level != Level::Files {
            r.row = row.filter(|i| *i < r.count());
            return;
        }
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
        let places: Vec<Place> = rows.iter().flat_map(|i| r.behind(*i)).map(place).collect();
        let on = !places.iter().all(|p| r.picked.contains(p));
        for p in &places {
            if on {
                r.picked.insert(p.clone());
            } else {
                r.picked.remove(p);
            }
        }
        r.version += 1;
        r.see_picked();
        self.files.apply(FilesAction::Pick { list, places, on });
    }

    pub(super) fn pick_all(&mut self) {
        self.pick((0..self.review.count()).collect());
    }

    fn keep_choices(&self) -> Vec<MenuItem> {
        let Some(f) = self.review.selected_row() else {
            return Vec::new();
        };
        let volume_id = f.volume_id.to_string();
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

    /// Which copies stay, from now on in this list: said of a pair of folders, never of one file.
    fn prefer_choices(&self) -> Vec<MenuItem> {
        let r = &self.review;
        let which = Which {
            machine: None,
            group: r.group.unwrap_or(Group::Only),
        };
        let mut out = Vec::new();
        if !which.can_choose() {
            return out;
        }
        if let Some(pair) = r.selected_pair().filter(|p| !p.is_one_folder()) {
            let sides = [Some(&pair.goes), pair.stays.as_ref()];
            for (side, other) in [(sides[0], sides[1]), (sides[1], sides[0])] {
                let (Some(side), Some(other)) = (side, other) else {
                    continue;
                };
                let neat = if side.organized {
                    " (looks organized)"
                } else {
                    ""
                };
                out.push(MenuItem {
                    label: format!("Keep the copies in {}{neat}", self.also(&side.at)),
                    what: Chosen::Prefer(side.place(), Some(other.place())),
                });
            }
        }
        out
    }

    /// "Which stays": one of the two folders, both, or no choice any more.
    pub(super) fn which_stays(&mut self) -> Vec<AppEffect> {
        let mut menu = self.prefer_choices();
        if self.review.level == Level::Files {
            menu.extend(self.keep_choices());
        }
        for (volume, path) in &self.review.found.keeps {
            menu.push(MenuItem {
                label: format!("No longer prefer {}", self.whole(volume, path)),
                what: Chosen::Forget((volume.clone(), path.clone())),
            });
        }
        self.pop_up(menu)
    }

    fn leave_out_choice(&self, folder: &Also) -> MenuItem {
        let [shown, own] = self.ways(folder);
        MenuItem {
            label: format!("Leave out {shown}"),
            what: Chosen::Pattern(own),
        }
    }

    /// The right mouse button on a row of folders or of a type.
    fn row_context(&mut self) -> Vec<AppEffect> {
        let r = &self.review;
        let Some(row) = r.row else {
            return Vec::new();
        };
        let mut menu = vec![MenuItem {
            label: "Show the files".into(),
            what: Chosen::Files(row),
        }];
        menu.push(look_choice(row));
        if r.group != Some(Group::Only) {
            menu.push(MenuItem {
                label: match self.all_picked(row) {
                    true => "Take all of them off the cleanup list".into(),
                    false => "Put all extra copies on the cleanup list".into(),
                },
                what: Chosen::Pick(row),
            });
        }
        menu.extend(self.prefer_choices());
        if let Some(pair) = r.selected_pair() {
            menu.push(self.leave_out_choice(&pair.goes.at));
            let other = pair.stays.as_ref().filter(|_| !pair.is_one_folder());
            menu.extend(other.map(|s| self.leave_out_choice(&s.at)));
        }
        self.pop_up(menu)
    }

    /// A double click or Enter: the files behind a row, or where a file is.
    pub(super) fn open_row(&mut self) -> Vec<AppEffect> {
        match (self.review.level, self.review.row) {
            (Level::Files, _) => self.reveal(false),
            (_, Some(row)) => {
                self.open_files(row);
                vec![AppEffect::Redraw]
            }
            _ => Vec::new(),
        }
    }

    fn open_files(&mut self, row: usize) {
        let r = &mut self.review;
        match r.level {
            Level::Folders => {
                let Some(pair) = r.folders.get(row).map(|f| &r.found.pairs[f.pair]) else {
                    return;
                };
                let goes = pair.goes.place();
                match &pair.stays {
                    Some(s) => r.only = Some([goes, s.place()]),
                    None => r.folder = Some(goes),
                }
            }
            Level::Types => {
                let Some(kind) = r.types.get(row).map(|t| t.kind) else {
                    return;
                };
                let others = FileKind::ALL.into_iter().filter(|k| *k != kind);
                r.hidden = others.collect();
            }
            Level::Files => return,
        }
        self.show_level(Level::Files);
    }

    pub(super) fn show_level(&mut self, level: Level) {
        // Every type is what one wants to see there, not only the one looked at last.
        if level == Level::Types {
            self.review.hidden.clear();
        }
        self.review.level = level;
        self.sift();
    }

    // --- what is left out -------------------------------------------------

    pub(super) fn choose_outs(&mut self) -> Vec<AppEffect> {
        let r = &self.review;
        let item = |label: String, what| MenuItem { label, what };
        let mut menu = Vec::new();
        if r.out.is_some() {
            menu.push(item("Show everything".into(), Chosen::UseOuts(None)));
        }
        for list in r.outs.iter().filter(|l| Some(l.list_id) != r.out) {
            let label = format!("Leave out \"{}\"", list.name);
            menu.push(item(label, Chosen::UseOuts(Some(list.list_id))));
        }
        if let Some(list) = r.out_list() {
            menu.push(item(format!("Edit \"{}\"...", list.name), Chosen::EditOuts));
        }
        menu.push(item("New list...".into(), Chosen::NewOuts));
        self.pop_up(menu)
    }

    pub(super) fn outs_screen(&self) -> Screen {
        let r = &self.review;
        let list = r.out_list();
        let mut lines = vec![super::home::Line {
            control: Control::Field(r.prefix.clone()),
            ..line(
                "Leave out also",
                "Such as *.nfo, @eaDir, Photos/Old or a whole path.",
            )
        }];
        let patterns = list.map_or("", |l| l.patterns.as_str()).lines();
        lines.extend(
            patterns
                .enumerate()
                .map(|(i, p)| line(p, "").with(Control::Button("Remove"), Act::DropPattern(i))),
        );
        let name = list.map_or("", |l| l.name.as_str());
        Screen {
            title: format!("What \"{name}\" leaves out"),
            about: "Only hidden in these lists. The files stay where they are.".into(),
            lines,
            buttons: vec![
                first("Add", Act::AddPattern),
                press("Rename...", Act::RenameOuts),
                press("Delete list", Act::RemoveOuts),
                press("Back", Act::ToFiles),
            ],
            ..Screen::default()
        }
    }

    pub(super) fn outs_name_screen(&self) -> Screen {
        Screen {
            title: "What is this list called?".into(),
            about: "You can choose it wherever files are listed.".into(),
            lines: vec![super::home::Line {
                control: Control::Field(self.review.prefix.clone()),
                ..line("Name", "")
            }],
            buttons: vec![first("Save", Act::NameOuts), press("Cancel", Act::ToFiles)],
            ..Screen::default()
        }
    }

    fn change_outs(&mut self, change: impl FnOnce(&mut LeaveOut)) {
        let mut list = crate::found::list_for(&self.review.outs, self.review.out);
        change(&mut list);
        self.files.apply(FilesAction::LeaveOuts(Some(list)));
    }

    pub(super) fn add_typed(&mut self) {
        let typed = std::mem::take(&mut self.review.prefix);
        if Pattern::new(&typed).is_some() {
            self.change_outs(|l| crate::found::add_pattern(&mut l.patterns, typed.trim()));
        }
    }

    pub(super) fn drop_pattern(&mut self, at: usize) {
        self.change_outs(|l| {
            let kept = l.patterns.lines().enumerate().filter(|(i, _)| *i != at);
            let kept: Vec<&str> = kept.map(|(_, p)| p).collect();
            l.patterns = kept.join("\n");
        });
    }

    pub(super) fn rename_outs(&mut self) {
        let name = self.review.out_list().map(|l| l.name.clone());
        self.review.prefix = name.unwrap_or_default();
        self.home.step = Step::OutsName(self.review.group.unwrap_or(Group::Twice));
    }

    pub(super) fn name_outs(&mut self) {
        let name = std::mem::take(&mut self.review.prefix).trim().to_string();
        if !name.is_empty() {
            let new = self.review.out.is_none();
            self.change_outs(|l| {
                if new {
                    *l = LeaveOut::default();
                }
                l.name = name;
            });
            self.home.step = Step::Outs(self.review.group.unwrap_or(Group::Twice));
        }
    }

    pub(super) fn remove_outs(&mut self) {
        if let Some(id) = self.review.out.take() {
            self.files.apply(FilesAction::RemoveLeaveOut(id));
        }
        self.back_to_files();
    }

    pub(super) fn back_to_files(&mut self) {
        self.review.prefix.clear();
        self.home.step = Step::Review(self.review.group.unwrap_or(Group::Twice));
        self.sift();
    }

    /// The right mouse button on a file, or on one of its copies.
    pub(super) fn context(&mut self, on_copy: bool) -> Vec<AppEffect> {
        let r = &self.review;
        if r.level != Level::Files {
            return if on_copy {
                Vec::new()
            } else {
                self.row_context()
            };
        }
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
                what: Chosen::OnlyFolder(f.volume_id.to_string(), f.folder.to_string()),
            });
            menu.push(self.leave_out_choice(&Also {
                computer: None,
                volume_id: f.volume_id.to_string(),
                mount_point: None,
                filesystem: None,
                path: f.folder.to_string(),
            }));
            let at = r.shown.files.iter();
            let mut at = at.map(|i| r.found.rows[*i as usize].entry_id);
            let row = at.position(|id| id == f.entry_id);
            menu.extend(row.map(look_choice));
            if r.group != Some(Group::Only) {
                if let Some(row) = row {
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
                menu.extend(self.prefer_choices());
                menu.extend(self.keep_choices());
            }
        }
        self.pop_up(menu)
    }

    /// A double click: show the file where it is.
    pub(super) fn reveal(&self, on_copy: bool) -> Vec<AppEffect> {
        let r = &self.review;
        if r.level != Level::Files {
            return Vec::new();
        }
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
            Chosen::Look(row) => {
                let behind = self.review.behind(row);
                let places = behind.into_iter().flat_map(places_of).collect();
                self.files.apply(FilesAction::Look(places));
            }
            Chosen::Prefer(folder, over) => {
                if let Some(group) = self.review.group {
                    let choice = FilesAction::Prefer(group, folder, over);
                    self.files.apply(choice);
                }
            }
            Chosen::Forget(folder) => {
                if let Some(group) = self.review.group {
                    self.files.apply(FilesAction::Forget(group, folder));
                }
            }
            Chosen::Files(row) => self.open_files(row),
            Chosen::UseOuts(which) => {
                self.review.out = which;
                self.sift();
            }
            Chosen::NewOuts => {
                self.review.out = None;
                self.rename_outs();
            }
            Chosen::EditOuts => {
                self.review.prefix.clear();
                self.home.step = Step::Outs(self.review.group.unwrap_or(Group::Twice));
            }
            Chosen::Pattern(pattern) => {
                self.change_outs(|l| crate::found::add_pattern(&mut l.patterns, &pattern));
            }
        }
        vec![AppEffect::Redraw]
    }

    pub(super) fn all_folders(&mut self) {
        self.review.folder = None;
        if self.review.only.take().is_some() {
            self.review.level = Level::Folders;
        }
        self.sift();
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
                let picked = r.found.rows.iter().filter(|f| f.alike);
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
        let ready = r.items.iter().filter(|i| i.go.is_ok());
        let bytes: u64 = ready.clone().map(|i| i.bytes).sum();
        let ready = ready.count();
        let unsure = |i: &&CleanupItem| i.go.as_ref().err() == Some(&Obstacle::NotCertain);
        let unsure = r.items.iter().filter(unsure).count();
        let mut script = first("Create script...", Act::CreateScript);
        script.enabled = ready > 0;
        let mut compare = press("Compare fully", Act::CompareFully);
        compare.enabled = unsure > 0 && !self.working();
        let mut off = press("Take off the list", Act::TakeOff);
        off.enabled = self.selected.contains_key(&Listing::Cleanup);
        let mut about = format!(
            "{} ready, {}. Nothing is removed until you run the script.",
            counted(ready as u64, "item"),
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

    // --- answers ----------------------------------------------------------

    pub(super) fn files_effects(&mut self, effects: Vec<FilesEffect>) -> Vec<AppEffect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                FilesEffect::Listed(group, found) if self.review.group == Some(group) => {
                    let r = &mut self.review;
                    r.base = common(&found.rows);
                    r.found = *found;
                    r.loading = false;
                    if r.selected_row().is_none() {
                        r.selected = None;
                        r.copies.clear();
                    }
                    self.sift();
                }
                FilesEffect::Listed(..) => {}
                FilesEffect::LeaveOuts(all, stored) => {
                    let r = &mut self.review;
                    r.out = stored.or(r.out);
                    r.out = r.out.filter(|id| all.iter().any(|l| l.list_id == *id));
                    r.outs = all;
                    self.sift();
                }
                FilesEffect::Copies(id, copies) if self.review.selected == Some(id) => {
                    self.review.copy = 1.min(copies.len().saturating_sub(1));
                    self.review.copies = copies;
                }
                FilesEffect::Copies(..) => {}
                FilesEffect::Looked(seen) => {
                    self.last_result = seen_words(&seen);
                    self.files_changed();
                    self.ask(crate::show::ShowAction::Whereabouts);
                }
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
                    r.see_picked();
                    r.version += 1;
                }
                FilesEffect::Added { list, files } => {
                    self.last_result =
                        format!("{} put on the cleanup list", counted(files as u64, "item"));
                    let new = self.review.list.as_ref().map(|l| l.list_id) != Some(list);
                    self.files.apply(FilesAction::Items(Some(list)));
                    if new {
                        self.files.apply(FilesAction::Lists);
                    }
                }
                FilesEffect::Written {
                    path,
                    files,
                    left_out,
                } => {
                    let how = match path.extension().is_some_and(|e| e == "ps1") {
                        true => "Right-click it and choose \"Run with PowerShell\".",
                        false => "Run it with bash, followed by its name.",
                    };
                    let mut text = format!(
                        "It has {}. {how} It lists what it will do and asks before it begins, checks \
                         each file again, uses the recycle bin, and writes a log beside itself.",
                        counted(files as u64, "item")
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
                wait: false,
            }),
            false => Vec::new(),
        }
    }
}

impl Review {
    fn at_least_one_alike(&self) -> bool {
        let picked = |f: &&FileRow| self.picked.contains(&place(f));
        let selected = self.selected_row().is_some_and(|f| f.alike);
        selected
            || self
                .found
                .rows
                .iter()
                .filter(|f| f.alike)
                .any(|f| picked(&f))
    }
}
