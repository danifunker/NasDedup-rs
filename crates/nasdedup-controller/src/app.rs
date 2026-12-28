//! The desktop app: which page is open, what its table holds, which commands
//! can be used now, and the scan that runs behind it. Every desktop shell is a
//! view over this one controller (docs/PLAN.md, "Shells").
//!
//! A shell draws [`AppController::view`], sends an [`AppAction`] for each thing
//! the user does, and carries out the [`AppEffect`]s. It decides nothing: labels,
//! order, which commands are enabled and what a key does all come from here.
//! The app is read-only for scanned files, as everything is before phase 3.
//!
//! The user meets the short setup and the home screen first ([`Screen`], in `home`); the pages here
//! are behind Advanced.
//!
//! [`AppController::viewer`] is the same app with nothing to press: the web
//! console, which shows the index and sees none of the disks.

mod alike;
pub mod beside;
mod cleaning;
mod everywhere;
pub mod finding;
mod home;
mod review;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nasdedup_core::figures::Figures;
use nasdedup_core::platform;

use crate::compare::{CompareAction, CompareController, CompareEffect};
use crate::files::{FilesAction, FilesController};
pub use crate::found::Level;
use crate::link::{LinkAction, LinkController, LinkEffect};
use crate::paths;
use crate::scan::{RulesChoice, ScanAction, ScanController, ScanEffect, ScanRequest};
use crate::show::{ShowAction, ShowController, ShowEffect, Sorted};

use crate::table::{format_size, Cell, Column, Row, Sort, Table};
use crate::volumes::{VolumesAction, VolumesController, VolumesEffect};
use crate::{
    CompareOptions, CompareReport, Controller, CopyRow, DamagedFile, DocumentReport, DuplicateItem,
    DuplicateReport, ErrorRow, ExtractedRow, FlagRow, Found, Group, ItemKind, JunkReport, Mark,
    Notify, OnlyReport, Overview, PathNaming, PathStyle, PhotoReport, ReferenceItem,
    ReferenceReport, Role, ScanReport, ScanRow, SenderRow, SiblingReport, SiblingRow, Side,
    SongReport, SpaceReport, Standing, SyncMarks, UsageRow, Verify, VideoReport, VolumeFigures,
    VolumeState, VolumeStatus,
};
pub use home::{Act, Control, Line, Press, Screen};
use home::{Home, Step};
use review::Review;
pub use review::{FileCells, FileKind, FilesView, KindSum, SIZES};

/// How many past scans the app lists.
const SCANS_SHOWN: u32 = 500;

/// How many duplicates the app lists; the status line has the total of all.
const DUPLICATES_SHOWN: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Volumes,
    Space,
    Usage,
    Folders,
    Duplicates,
    Reference,
    Extracted,
    Siblings,
    Songs,
    SongVersions,
    Videos,
    VideoVersions,
    Photos,
    PhotoVersions,
    MediaFolders,
    SortOut,
    Documents,
    Junk,
    /// What is on one disk only.
    Only,
    /// What the disk damaged.
    Damaged,
    Scans,
    Problems,
}

impl Page {
    /// In the order the navigation lists them.
    pub const ALL: [Page; 22] = [
        Page::Volumes,
        Page::Space,
        Page::Usage,
        Page::Folders,
        Page::Duplicates,
        Page::Reference,
        Page::Extracted,
        Page::Siblings,
        Page::Songs,
        Page::SongVersions,
        Page::Videos,
        Page::VideoVersions,
        Page::Photos,
        Page::PhotoVersions,
        Page::MediaFolders,
        Page::SortOut,
        Page::Documents,
        Page::Junk,
        Page::Only,
        Page::Damaged,
        Page::Scans,
        Page::Problems,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::Volumes => "Drives",
            Page::Space => "Space",
            Page::Usage => "Usage",
            Page::Folders => "Large folders",
            Page::Duplicates => "Duplicates",
            Page::Reference => "On the reference",
            Page::Extracted => "Unpacked archives",
            Page::Siblings => "Nearly the same",
            Page::Songs => "Same songs",
            Page::Videos => "Same videos",
            Page::VideoVersions => "Video versions",
            Page::Photos => "Same pictures",
            Page::PhotoVersions => "Picture versions",
            Page::SongVersions => "Song versions",
            Page::SortOut => "Sort out folders",
            Page::MediaFolders => "Media folders",
            Page::Documents => "Similar documents",
            Page::Junk => "Potential cleanup",
            Page::Only => "On one disk only",
            Page::Damaged => "Damaged files",
            Page::Scans => "Scans",
            Page::Problems => "Problems",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Page::Volumes => "Every drive and share in the index, connected or not.",
            Page::Space => "Where each volume's space went, from its last scan as a whole.",
            Page::Usage => "What each account owns and each home folder holds.",
            Page::Folders => {
                "Folders counted as a whole that are large, or have grown since the last scan."
            }
            Page::Duplicates => {
                "Files and folders that are there more than once. Copies on another volume may be backups."
            }
            Page::Reference => {
                "What a reference volume has already. Mark one, such as your NAS, on the Drives page."
            }
            Page::Extracted => "Archives and compressed disc images whose contents all lie on disk as well.",
            Page::Siblings => {
                "Archives, disk images and folders that hold mostly the same files as another. They are not copies."
            }
            Page::Songs => {
                "The same recording in several files, whatever their format, quality or tags. The best comes first."
            }
            Page::MediaFolders => {
                "What each folder has that the rest does not. With nothing \"Only here\" or \"Only worse elsewhere\", nothing would be lost with it. Choose folders to sort out, and those to compare them with."
            }
            Page::Videos => {
                "One film or episode in several files, by what they show and not by their names. The best comes first. An extra copy is one that another file replaces, languages included."
            }
            Page::Photos => {
                "One picture in several files: smaller, saved again, in another format, or sent by a messenger. The best comes first. An extra copy is one that another file replaces, with when and where it was taken."
            }
            Page::PhotoVersions => {
                "The same shot with other colours or cut to another shape, shots taken within seconds of each other, and what is not certain. None of them counts as a copy. Where it is not certain, you can say: your answer counts from the next check on."
            }
            Page::VideoVersions => {
                "Videos that have much in common and are not of one length, or not certain. Where it is not certain, you can say: your answer counts from the next check on."
            }
            Page::SongVersions => {
                "Cuts, remixes and other versions, which are not counted as the same song. Where that is not certain, you can say: your answer counts from the next check on."
            }
            Page::SortOut => {
                "Every song, video and picture of the folders you sort out, and whether the ones you compare with have it: as good, better, or not at all. Choose them on the page Media folders."
            }
            Page::Documents => {
                "Drafts and other documents with much the same text, whatever their format. For keeping order: they are not copies."
            }
            Page::Junk => {
                "Build output, caches, logs and the like, by their names. Put what you do not need on a cleanup list; a script you run then removes it."
            }
            Page::Damaged => {
                "Files whose contents changed on the disk though nobody wrote to them, or that cannot be read any more. Nothing is repaired: copy the good one back yourself, or look for it in a snapshot or backup."
            }
            Page::Only => {
                "Files whose copies are all on one disk, so they would be gone with it. This is what to back up. Junk is left out, and another version of a song or picture does not count as a copy."
            }
            Page::Scans => "Past scans, newest first.",
            Page::Problems => "What a scan could not read. Nothing there was marked deleted.",
        }
    }

    fn when_empty(self) -> &'static str {
        match self {
            Page::Volumes => "Nothing has been scanned yet. Choose Scan folder to begin.",
            Page::Space => "No volume has been scanned as a whole yet.",
            Page::Usage => "Nothing has been scanned yet.",
            Page::Folders => "No folder stands out.",
            Page::Duplicates => "No duplicates among the files whose contents were read.",
            Page::Reference => "Nothing outside a reference volume is known to be on one.",
            Page::Extracted => "No archive or disc image has all of its contents on disk as well.",
            Page::Siblings => "No archive, disk image or folder is much like another.",
            Page::Songs => "No song in several versions among the music that was read in full.",
            Page::MediaFolders => "No music, video or picture was read in full yet.",
            Page::Videos => "No video in several files among those that were read in full.",
            Page::Photos => "No picture in several files among those that were read in full.",
            Page::PhotoVersions => "No other versions among the pictures that were read in full.",
            Page::VideoVersions => "No other versions among the videos that were read in full.",
            Page::SongVersions => "No other versions among the music that was read in full.",
            Page::SortOut => "Choose a folder to sort out on the page Media folders.",
            Page::Documents => "No documents much alike among those that were read in full.",
            Page::Damaged => "No damaged file was found among those that were read again.",
            Page::Only => "Every file that was found is on two disks at least.",
            Page::Junk => "Nothing that looks like it could be tidied up.",
            Page::Scans => "Nothing has been scanned yet.",
            Page::Problems => "The scan read everything it visited.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    ScanFolder,
    /// Stops whatever runs: a scan or a comparison.
    Stop,
    ScanVolume,
    /// Permanent if the selected volume is removable, and the other way round.
    ToggleMark,
    /// Make the selected volume a reference volume, or an ordinary one again.
    ToggleReference,
    ScanAgain,
    ShowProblems,
    Refresh,
    /// Sample the files that have the size of another one.
    FindCopies,
    /// Read the likely copies in full.
    ConfirmCopies,
    SyncHub,
    /// Leave these pages for the home screen.
    Home,
    /// Sort the selected music folder out, or no longer.
    SortOut,
    /// Compare with the selected music folder, or no longer.
    CompareWith,
    /// What the user says about the two songs, videos or pictures of a row.
    SameSong,
    OtherSong,
    /// Look at the files of the selected row beside each other.
    Look,
    /// Put the selected row on the cleanup list, or all that are clearly not needed.
    PutOnList,
    PutAllOnList,
    OpenList,
    /// A tick box: show the files of the NAS and of every computer, not only of this one.
    Everywhere,
    /// A tick box: scan names, sizes and dates only.
    Quick,
    /// A tick box: scan without giving way to other programs.
    FullSpeed,
}

impl Command {
    /// A stable name for UI automation; never shown.
    pub fn id(self) -> &'static str {
        match self {
            Command::ScanFolder => "scan-folder",
            Command::Stop => "stop",
            Command::ScanVolume => "scan-volume",
            Command::ToggleMark => "toggle-mark",
            Command::ToggleReference => "toggle-reference",
            Command::ScanAgain => "scan-again",
            Command::ShowProblems => "show-problems",
            Command::Refresh => "refresh",
            Command::FindCopies => "find-copies",
            Command::ConfirmCopies => "confirm-copies",
            Command::SyncHub => "sync-hub",
            Command::Home => "home",
            Command::SortOut => "sort-out",
            Command::CompareWith => "compare-with",
            Command::SameSong => "same-song",
            Command::OtherSong => "other-song",
            Command::Look => "look",
            Command::PutOnList => "put-on-list",
            Command::PutAllOnList => "put-all-on-list",
            Command::OpenList => "open-list",
            Command::Everywhere => "everywhere",
            Command::Quick => "quick",
            Command::FullSpeed => "full-speed",
        }
    }
}

/// A key a shell reports. `Primary` is Ctrl, or Cmd on a Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Primary(char),
    F5,
    Escape,
}

/// Every shortcut. The only place one is decided.
pub const KEYS: &[(Key, Command)] = &[
    (Key::Primary('N'), Command::ScanFolder),
    (Key::Primary('R'), Command::Refresh),
    (Key::F5, Command::Refresh),
    (Key::Escape, Command::Stop),
];

/// One command as it stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub command: Command,
    pub label: &'static str,
    pub enabled: bool,
    /// `Some` for a tick box.
    pub ticked: Option<bool>,
}

/// What the table of a view lists: another one has other columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Listing {
    Page(Page),
    /// Its rows are asked for one by one.
    Review(Group, Level),
    /// What is on a cleanup list.
    Cleanup,
    /// What a search found.
    Search,
}

/// Everything a shell draws.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// Shown instead of the page and all that is around it, but for the status line.
    pub screen: Option<Screen>,
    pub page: Page,
    pub listing: Listing,
    pub about: &'static str,
    pub buttons: Vec<Button>,
    pub table: Table,
    /// The list of files, on the screens that have one.
    pub files: Option<FilesView>,
    pub sort: Option<Sort>,
    /// The selected row of `table`.
    pub selected: Option<usize>,
    /// Shown in place of an empty table; empty while it is still being read.
    pub empty: &'static str,
    pub status: String,
    /// Something is running whose end is not known.
    pub busy: bool,
}

/// One of the places something is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPlace {
    /// What the figures assume of it.
    pub role: &'static str,
    /// Its path in every way to write it, each with what it is for; one if there is but one.
    pub ways: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone)]
pub enum AppAction {
    Open(Page),
    Command(Command),
    Key(Key),
    Select(Option<usize>),
    /// A click on a column title.
    Sort(usize),
    /// A double click or Enter on a row.
    Activate,
    /// The answer to [`AppEffect::PickFolder`].
    FolderPicked(Option<PathBuf>),
    /// The control of a line of the screen, by its place.
    Line(usize),
    /// A button below the screen.
    Press(usize),
    /// What is in the screen's field now.
    Typed(String),
    /// Tick or untick a file, or all that are listed.
    Pick(usize),
    PickAll,
    /// A row of the list of a file's copies.
    SelectCopy(Option<usize>),
    /// What the files' names or folders have to contain.
    Filter(String),
    /// One of [`SIZES`].
    LeastSize(usize),
    /// Show or hide the files of a type, by its place in [`FilesView::kinds`].
    Kind(usize),
    FullPaths,
    /// The right mouse button, on a file or on one of its copies.
    Context {
        copy: bool,
    },
    /// The answer to [`AppEffect::Menu`].
    Menu(Option<usize>),
    /// A double click on a copy.
    ActivateCopy,
    /// The answer to [`AppEffect::Ask`]: the place of the button, `None` when it was dismissed.
    Answer(Option<usize>),
    /// What was pressed where two files were shown.
    Looked(beside::Looked),
    /// The user wants the window closed.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEffect {
    /// Draw [`AppController::view`] again.
    Redraw,
    /// Ask for a folder to scan; answer with [`AppAction::FolderPicked`].
    PickFolder {
        title: &'static str,
    },
    /// Show a menu at the mouse; answer with [`AppAction::Menu`].
    Menu(Vec<String>),
    /// Show two files beside each other; answer with [`AppAction::Looked`].
    Look(beside::Look),
    /// Open a file with the program for it. Never one that would run.
    OpenFile(PathBuf),
    /// Show a file in its folder.
    Reveal(PathBuf),
    /// Put a text on the clipboard.
    CopyText(String),
    /// Open a web page in the user's browser. Always `http://` or `https://`.
    OpenPage(String),
    /// Show where the user can let this program read everything. Only a Mac has that.
    AllowAccess,
    /// Tell the user something went wrong.
    Alert {
        title: String,
        text: String,
    },
    /// Ask a question with a button for each choice; answer with [`AppAction::Answer`].
    Ask {
        title: String,
        text: String,
        choices: Vec<&'static str>,
        /// The button Enter presses: never one that starts something long or loses anything.
        default: usize,
    },
    Quit,
}

#[derive(Default)]
struct Data {
    volumes: Vec<VolumeStatus>,
    scans: Vec<ScanRow>,
    space: Vec<SpaceReport>,
    usage: Vec<UsageRow>,
    folders: Vec<FlagRow>,
    duplicates: DuplicateReport,
    reference: ReferenceReport,
    extracted: Vec<ExtractedRow>,
    siblings: SiblingReport,
    songs: SongReport,
    videos: VideoReport,
    photos: PhotoReport,
    sorted: Sorted,
    documents: DocumentReport,
    junk: JunkReport,
    only: OnlyReport,
    damaged: Vec<DamagedFile>,
    computers: Vec<SenderRow>,
    known: Overview,
    /// Whether `known` was read at all.
    known_read: bool,
    /// Whether duplicates, unpacked archives and the reference set were ever counted.
    counted: bool,
    /// The scan whose problems are listed, and the list.
    problems: Option<(i64, Vec<ErrorRow>)>,
}

/// What the open question is about.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Question {
    /// A full scan of a folder on another machine.
    NetworkScan(PathBuf),
    ConfirmCopies,
    LeaveHub,
    /// Where the script is that was made.
    Script(PathBuf),
    DeleteList(i64),
    /// Put all that a page clearly does not need on the list.
    PutAll,
    /// Read every file in full.
    FullCheck,
    /// Check though the system keeps some folders closed.
    Access,
    Close,
}

pub struct AppController {
    db: PathBuf,
    version: String,
    /// Shows what is in the index and starts nothing.
    viewer: bool,
    naming: PathNaming,
    scan: ScanController,
    compare: CompareController,
    show: ShowController,
    marks: VolumesController,
    link: LinkController,
    files: FilesController,
    review: Review,
    /// Entries to ask the hub about once they were read here.
    confirm: Vec<i64>,
    /// The hub this computer has.
    hub: Option<String>,
    /// The copy of the hub's index, while the pages show all computers.
    everywhere: Option<PathBuf>,
    /// A line to the hub is held, or will be soon.
    watching: bool,
    home: Home,
    /// Pairing or a sync is under way.
    linking: bool,
    page: Page,
    data: Data,
    sorting: alike::Sorting,
    /// What is searched for, whether in archives too, and what was found.
    wanted: String,
    inside: bool,
    found: Option<Found>,
    /// The scan to list the problems of; the newest one with any until the user picks.
    problems_of: Option<i64>,
    selected: HashMap<Listing, String>,
    sorts: HashMap<Listing, Sort>,
    full_speed: bool,
    quick: bool,
    question: Option<Question>,
    /// Queries not answered yet.
    loading: usize,
    /// Something changed while they ran, so what they bring is old already.
    reload_after: bool,
    last_result: String,
    closing: bool,
}

impl AppController {
    /// The controller and the effects of its first load.
    pub fn new(notify: Arc<dyn Notify>, db: PathBuf, version: &str) -> Self {
        Self::start(notify, db, version, false)
    }

    /// One that has no commands and does not ask which disks are connected.
    pub fn viewer(notify: Arc<dyn Notify>, db: PathBuf, version: &str) -> Self {
        Self::start(notify, db, version, true)
    }

    fn start(notify: Arc<dyn Notify>, db: PathBuf, version: &str, viewer: bool) -> Self {
        let mut app = AppController {
            viewer,
            naming: PathNaming::default(),
            scan: ScanController::new(Arc::clone(&notify)),
            compare: CompareController::new(Arc::clone(&notify)),
            show: match (
                viewer,
                ShowController::new(Arc::clone(&notify), db.clone(), version),
            ) {
                (true, show) => show.looking_on(),
                (false, show) => show,
            },
            marks: VolumesController::new(Arc::clone(&notify), db.clone(), version),
            link: LinkController::new(Arc::clone(&notify), db.clone(), version),
            files: FilesController::new(notify, db.clone()),
            review: Review::default(),
            confirm: Vec::new(),
            hub: None,
            everywhere: None,
            watching: false,
            home: Home::new(&db, viewer),
            linking: false,
            db,
            version: version.to_string(),
            page: Page::Volumes,
            data: Data::default(),
            sorting: alike::Sorting::default(),
            wanted: String::new(),
            inside: false,
            found: None,
            problems_of: None,
            selected: HashMap::new(),
            sorts: HashMap::new(),
            full_speed: false,
            quick: false,
            question: None,
            loading: 0,
            reload_after: false,
            last_result: String::new(),
            closing: false,
        };
        if !viewer {
            app.link.apply(LinkAction::Status);
        }
        app.reload();
        app
    }

    pub fn view(&self) -> View {
        let table = self.table();
        let selected = self.selected.get(&self.listing());
        View {
            screen: self.screen(),
            listing: self.listing(),
            files: self.files_view(),
            page: self.page,
            about: match self.page {
                Page::Volumes if self.viewer => "Every drive and share in the index.",
                Page::Reference if self.viewer => {
                    "What a reference volume has already. Mark one with the mark command."
                }
                page => page.about(),
            },
            buttons: self.buttons(),
            sort: self.sorts.get(&self.listing()).copied(),
            selected: selected.and_then(|key| table.rows.iter().position(|r| r.key == *key)),
            empty: if self.loading > 0 {
                ""
            } else if self.listing() == Listing::Cleanup {
                "Nothing is on this list. Pick files where they are listed."
            } else if self.listing() == Listing::Search {
                "What is found will be here."
            } else if matches!(self.listing(), Listing::Review(..)) {
                "No file passes the filters."
            } else if self.viewer && self.page == Page::Volumes {
                Page::Usage.when_empty()
            } else if !self.data.counted
                && matches!(
                    self.page,
                    Page::Duplicates | Page::Reference | Page::Extracted
                )
            {
                "This is counted when a check ends, and was not yet."
            } else {
                self.page.when_empty()
            },
            table,
            status: self.status(),
            busy: self.working(),
        }
    }

    /// [`Self::view`] of a page, sorted as asked, for a shell that keeps neither itself.
    pub fn view_of(&mut self, page: Page, sort: Option<Sort>) -> View {
        self.page = page;
        match sort {
            Some(sort) if self.is_list() => self.sorts.insert(Listing::Page(page), sort),
            _ => self.sorts.remove(&Listing::Page(page)),
        };
        self.view()
    }

    /// How to write the paths of files on a NAS from now on.
    pub fn name_paths(&mut self, naming: PathNaming) {
        self.naming = naming;
    }

    /// Whether the index is being read.
    pub fn loading(&self) -> bool {
        self.loading > 0
    }

    /// Whether what the first page shows is still to come. The rest takes much longer.
    pub fn overview_loading(&self) -> bool {
        self.loading() && !self.data.known_read
    }

    /// Read the index again.
    pub fn refresh(&mut self) {
        self.reload();
    }

    /// The other computers whose files are in the index.
    pub fn computers(&self) -> &[SenderRow] {
        &self.data.computers
    }

    /// The folder being scanned now, by whichever program.
    pub fn scanning(&self) -> Option<String> {
        let newest = self.data.scans.first().filter(|s| s.status == "running")?;
        Some(if newest.root_path.is_empty() {
            self.volume_name(&newest.volume_id)
        } else {
            self.path(&newest.volume_id, &newest.root_path)
        })
    }

    /// The figures to begin with, each with what it says.
    pub fn overview(&self) -> Vec<(&'static str, String)> {
        let d = &self.data.duplicates;
        // Account and profile rows count the same files twice; accounts cover them all.
        let accounts = || self.data.usage.iter().filter(|u| u.by != "profile");
        let unpacked = &self.data.extracted;
        let mut out = vec![
            ("Extra copies, certain", size_range(d.low, d.high)),
            ("Extra copies, likely", format_size(d.likely)),
            (
                "Found more than once",
                format!(
                    "{}, {}",
                    counted(d.folder_groups, "folder"),
                    counted(d.file_groups, "file")
                ),
            ),
            (
                "Archives that are unpacked as well",
                format!(
                    "{}, {}",
                    unpacked.len(),
                    format_size(unpacked.iter().map(|e| e.high).sum())
                ),
            ),
            (
                "In the index",
                format!(
                    "{}, {}",
                    counted(accounts().map(|u| u.files).sum(), "file"),
                    format_size(accounts().map(|u| u.bytes).sum())
                ),
            ),
        ];
        if d.not_compared_files > 0 {
            out.push((
                "Same size as another, not compared yet",
                counted(d.not_compared_files, "file"),
            ));
        }
        out
    }

    /// Every place of one row of the duplicates page, in every way to write it, and what the
    /// figures assume of it.
    pub fn places(&self, key: &str) -> Vec<CopyPlace> {
        let mut items = self.data.duplicates.items.iter();
        let Some(item) = items.find(|i| copies_key(i) == key) else {
            return Vec::new();
        };
        let place = |c: &CopyRow| {
            let role = match (c.role, c.reference) {
                (_, true) => "On the reference",
                (Role::Kept, _) => "Counted as the one that stays",
                (Role::Extra, _) => "Extra",
                (Role::OtherVolume, _) => "The only one on its volume",
            };
            let volume = self.volume(&c.volume_id);
            let ways = PathStyle::ALL.into_iter().filter_map(|style| {
                let server = self.naming.server.clone();
                let written = paths::named(&PathNaming { style, server }, volume, &c.path)?;
                Some((style.title(), written))
            });
            let mut ways: Vec<_> = ways.collect();
            if ways.is_empty() {
                ways.push(("Path", self.place(&c.volume_id, &c.path)));
            }
            CopyPlace { role, ways }
        };
        item.paths.iter().map(place).collect()
    }

    /// Whether a row can be selected and sorted: the space report is read as a whole.
    fn is_list(&self) -> bool {
        self.listing() != Listing::Page(Page::Space)
    }

    /// Whether a scan or a comparison runs. Only one does at a time.
    pub fn working(&self) -> bool {
        self.scan.progress().is_some() || self.compare.progress().is_some() || self.linking
    }

    fn status(&self) -> String {
        if self.closing && self.working() {
            return "Stopping...".into();
        }
        if let Some(p) = self.compare.progress() {
            return format!(
                "Comparing files of the same size - {}, {} read",
                counted(p.files, "file"),
                format_size(p.hashed_bytes)
            );
        }
        if let Some(p) = self.scan.progress() {
            // It has no name before the first one is done.
            let folder = match p.folder.is_empty() {
                true => String::new(),
                false => format!(" {}", native(&p.folder)),
            };
            return format!(
                "Scanning{folder} - {}, {} read",
                counted(p.counts.files + p.counts.rollup_files, "file"),
                format_size(p.counts.hashed_bytes)
            );
        }
        if self.link.approval().is_some() {
            return "Waiting for you to approve this computer".into();
        }
        if self.linking {
            return "Talking to your NAS...".into();
        }
        if self.loading > 0 {
            return "Reading the index...".into();
        }
        if matches!(self.listing(), Listing::Review(..)) {
            return self.review_status();
        }
        if !self.home.advanced {
            return self.last_result.clone();
        }
        let d = &self.data.duplicates;
        if self.page == Page::Duplicates && !d.items.is_empty() {
            let mut out = format!(
                "{} in extra copies, {} more on other volumes",
                size_range(d.low, d.high),
                format_size(d.other_volumes)
            );
            if d.likely > 0 {
                out.push_str(&format!("; {} more likely", format_size(d.likely)));
            }
            if d.not_compared_files > 0 {
                let files = counted(d.not_compared_files, "file");
                out.push_str(&format!("; {files} not compared"));
            }
            return out;
        }
        let r = &self.data.reference;
        if self.page == Page::Reference && !r.volumes.is_empty() {
            let sum = |of: fn(&VolumeFigures) -> u64| r.volumes.iter().map(of).sum::<u64>();
            return format!(
                "{} there, {} likely there, {} not known, {} not there",
                format_size(sum(|v| v.there.bytes)),
                format_size(sum(|v| v.likely.bytes)),
                format_size(sum(|v| v.not_known.bytes)),
                format_size(sum(|v| v.not_there.bytes))
            );
        }
        self.alike_status()
            .unwrap_or_else(|| self.last_result.clone())
    }

    fn selected_volume(&self) -> Option<&VolumeStatus> {
        let key = self.selected.get(&Listing::Page(Page::Volumes))?;
        self.data.volumes.iter().find(|v| v.volume_id == *key)
    }

    fn selected_scan(&self) -> Option<&ScanRow> {
        let key = self.selected.get(&Listing::Page(Page::Scans))?;
        self.data
            .scans
            .iter()
            .find(|s| s.scan_id.to_string() == *key)
    }

    // Where a past scan's folder is now, if its volume is connected.
    fn folder_of(&self, scan: &ScanRow) -> Option<PathBuf> {
        let v = self
            .data
            .volumes
            .iter()
            .find(|v| v.volume_id == scan.volume_id)?;
        let mount = v.mount_point.as_ref()?;
        (v.state == VolumeState::Connected).then(|| Path::new(mount).join(&scan.root_path))
    }

    fn buttons(&self) -> Vec<Button> {
        if self.viewer {
            return Vec::new();
        }
        let idle = !self.working();
        let button = |command, label, enabled| Button {
            command,
            label,
            enabled,
            ticked: None,
        };
        let mut out = vec![if idle {
            button(Command::ScanFolder, "Scan folder...", true)
        } else {
            button(Command::Stop, "Stop", !self.closing)
        }];
        out.insert(0, button(Command::Home, "Home", true));
        match self.page {
            Page::Volumes => {
                let v = self.selected_volume();
                let here = v.is_some_and(|v| v.state == VolumeState::Connected);
                out.push(button(Command::ScanVolume, "Scan volume", idle && here));
                let label = match v {
                    Some(v) if v.permanent => "Mark as removable",
                    _ => "Mark as permanent",
                };
                let own = v.is_some() && self.everywhere.is_none();
                out.push(button(Command::ToggleMark, label, own));
                let label = match v {
                    Some(v) if v.reference => "Not a reference",
                    _ => "Use as reference",
                };
                out.push(button(Command::ToggleReference, label, own));
                if self.hub.is_some() {
                    out.push(button(Command::SyncHub, "Sync", idle));
                }
            }
            Page::Scans => {
                let s = self.selected_scan();
                let again = idle && s.is_some_and(|s| self.folder_of(s).is_some());
                out.push(button(Command::ScanAgain, "Scan again", again));
                let problems = s.is_some_and(|s| s.error_count > 0);
                out.push(button(Command::ShowProblems, "Show problems", problems));
            }
            Page::Duplicates | Page::Reference => {
                let d = &self.data.duplicates;
                let known = idle && self.loading == 0 && self.everywhere.is_none();
                let find = known && d.not_compared_files > 0;
                out.push(button(Command::FindCopies, "Find likely copies", find));
                let confirm = known && d.unconfirmed_files > 0;
                out.push(button(Command::ConfirmCopies, "Confirm...", confirm));
            }
            Page::MediaFolders => {
                let one = self.loading == 0 && self.chosen_folder().is_some();
                out.push(button(Command::SortOut, "Sort out", one));
                out.push(button(Command::CompareWith, "Compare with", one));
            }
            Page::SongVersions | Page::VideoVersions | Page::PhotoVersions => {
                // Of other computers' files the hub is told, on its own pages.
                let own = self.everywhere.is_none();
                let one = own && self.loading == 0 && self.chosen_pair().is_some();
                out.push(button(Command::SameSong, "The same", one));
                out.push(button(Command::OtherSong, "Not the same", one));
            }
            Page::Space
            | Page::Usage
            | Page::Folders
            | Page::Extracted
            | Page::Siblings
            | Page::Songs
            | Page::Videos
            | Page::Photos
            | Page::SortOut
            | Page::Documents
            | Page::Junk
            | Page::Only
            | Page::Damaged
            | Page::Problems => {}
        }
        if self.can_look() {
            let ready = self.loading == 0 && self.selected.contains_key(&self.listing());
            out.push(button(Command::Look, "Compare...", ready));
        }
        let cleaning = self.cleaning_buttons().into_iter();
        out.extend(cleaning.map(|(command, label, enabled)| button(command, label, enabled)));
        out.push(button(Command::Refresh, "Refresh", self.loading == 0));
        if self.everywhere.is_some() || self.has_copy() {
            out.push(Button {
                command: Command::Everywhere,
                label: "All computers",
                enabled: self.loading == 0,
                ticked: Some(self.everywhere.is_some()),
            });
        }
        for (command, label, ticked) in [
            (Command::Quick, "Quick scan", self.quick),
            (Command::FullSpeed, "Full speed", self.full_speed),
        ] {
            out.push(Button {
                command,
                label,
                enabled: idle,
                ticked: Some(ticked),
            });
        }
        out
    }

    // --- tables -----------------------------------------------------------

    fn volume(&self, id: &str) -> Option<&VolumeStatus> {
        self.data.volumes.iter().find(|v| v.volume_id == id)
    }

    /// A stored path as the user knows it.
    fn path(&self, volume: &str, path: &str) -> String {
        let v = self.volume(volume);
        let there = v.filter(|v| v.computer.is_some());
        there
            .and_then(|v| paths::elsewhere(v, path))
            .or_else(|| paths::named(&self.naming, v, path))
            .unwrap_or_else(|| native(path))
    }

    /// The same, and which volume it is on where the path does not say so itself.
    fn place(&self, volume: &str, path: &str) -> String {
        let v = self.volume(volume);
        if let Some((v, computer)) = v.and_then(|v| Some((v, v.computer.as_ref()?))) {
            if let Some(whole) = paths::elsewhere(v, path) {
                return format!("{whole} on {computer}");
            }
        }
        // A Mac has no letter to tell a drive by, but a whole path that says it.
        let is_mac =
            |v: &&VolumeStatus| v.mount_point.as_deref().is_some_and(|m| m.starts_with('/'));
        paths::named(&self.naming, v, path)
            .or_else(|| paths::elsewhere(v.filter(is_mac)?, path))
            .unwrap_or_else(|| format!("{} ({})", native(path), self.volume_name(volume)))
    }

    /// What to call a volume in a table: its label, else where it is, else its ID, and the
    /// computer it is on if that is another one.
    fn volume_name(&self, id: &str) -> String {
        let Some(v) = self.volume(id) else {
            return id.to_string();
        };
        let mount = v.mount_point.as_deref();
        let name = v.label.clone().or_else(|| match &v.computer {
            Some(_) => mount.map(paths::drive),
            // Not the one share that was scanned last.
            None => mount.map(|m| native(&paths::drive(paths::nas_volume(m).unwrap_or(m)))),
        });
        let name = name.unwrap_or_else(|| id.to_string());
        match &v.computer {
            Some(computer) => format!("{name} on {computer}"),
            None => name,
        }
    }

    fn table(&self) -> Table {
        let of_page = || match self.page {
            Page::Volumes => self.volumes_table(),
            Page::Space => self.space_table(),
            Page::Usage => self.usage_table(),
            Page::Folders => self.folders_table(),
            Page::Duplicates => self.duplicates_table(),
            Page::Reference => self.reference_table(),
            Page::Extracted => self.extracted_table(),
            Page::Siblings => self.siblings_table(),
            Page::Songs => self.songs_table(),
            Page::MediaFolders => self.media_folders_table(),
            Page::SongVersions => self.song_versions_table(),
            Page::Videos => self.videos_table(),
            Page::VideoVersions => self.video_versions_table(),
            Page::Photos => self.photos_table(),
            Page::PhotoVersions => self.photo_versions_table(),
            Page::SortOut => self.sorted_table(),
            Page::Documents => self.documents_table(),
            Page::Junk => self.junk_table(),
            Page::Only => self.only_table(),
            Page::Damaged => self.damaged_table(),
            Page::Scans => self.scans_table(),
            Page::Problems => self.problems_table(),
        };
        let mut table = match self.listing() {
            Listing::Review(group, level) => self.files_columns(group, level),
            Listing::Cleanup => self.cleanup_table(&self.review.items),
            Listing::Search => self.search_table(self.found.as_ref().unwrap_or(&Found::default())),
            Listing::Page(_) => of_page(),
        };
        if let Some(sort) = self.sorts.get(&self.listing()) {
            table.sort(*sort);
        }
        table
    }

    fn volumes_table(&self) -> Table {
        let row = |v: &VolumeStatus| Row {
            key: v.volume_id.clone(),
            cells: vec![
                text(self.volume_name(&v.volume_id)),
                text(match v.state {
                    VolumeState::Connected => "Connected",
                    VolumeState::NotConnected => "Not connected",
                    VolumeState::Missing => "Missing",
                }),
                text(if v.permanent {
                    "Permanent"
                } else {
                    "Removable"
                }),
                text(match (v.reference, v.marked_folders.is_empty()) {
                    (true, true) => "Yes",
                    (true, false) => "In part",
                    (false, true) => "",
                    (false, false) => "Folders on it",
                }),
                Cell::Size(v.capacity),
                Cell::Size(v.free),
                Cell::Time(v.last_seen_at),
                text(native(v.mount_point.as_deref().unwrap_or_default())),
                text(v.volume_id.clone()),
            ],
        };
        let mut table = Table {
            columns: vec![
                left("Name", 18),
                left("State", 14),
                left("Kind", 12),
                left("Reference", 12),
                right("Capacity", 11),
                right("Free", 11),
                left("Last seen", 18),
                left("Location", 16),
                left("Volume ID", 28),
            ],
            rows: self.data.volumes.iter().map(row).collect(),
        };
        if self.viewer {
            // It sees no disk, so it cannot say which are connected.
            table.columns.remove(1);
            for row in &mut table.rows {
                row.cells.remove(1);
            }
        }
        table
    }

    fn space_table(&self) -> Table {
        let mut rows = Vec::new();
        for r in &self.data.space {
            let volume = self.volume_name(&r.volume_id);
            let mut line = |what: &str, size: Cell, note: String| {
                rows.push(Row {
                    key: format!("{}/{}", r.volume_id, rows.len()),
                    cells: vec![text(volume.clone()), text(what), size, text(note)],
                });
            };
            line("Capacity", Cell::Size(r.capacity), String::new());
            line("Used", Cell::Size(r.used), String::new());
            line("Free", Cell::Size(r.free), String::new());
            let logical = format!(
                "{} before compression and gaps",
                format_size(r.scanned_bytes)
            );
            line("Scanned", Cell::Size(Some(r.scanned_allocated)), logical);
            for i in &r.items {
                let mut note = i.detail.clone();
                if i.in_scan {
                    note.push_str(", part of the scanned figure");
                }
                note.push_str(&format!(" ({})", i.method));
                line(space_kind(&i.kind), Cell::Size(i.bytes), note);
            }
            match r.unexplained {
                Some(b) if b < 0 => line(
                    "Counted twice",
                    Cell::Size(Some(b.unsigned_abs())),
                    "files that share the same blocks".into(),
                ),
                Some(b) => line(
                    "Not explained",
                    Cell::Size(Some(b as u64)),
                    "the file system itself, and anything the scan could not see".into(),
                ),
                None => {}
            }
        }
        Table {
            columns: vec![
                left("Volume", 18),
                left("What", 18),
                right("On disk", 12),
                left("Details", 70),
            ],
            rows,
        }
    }

    fn usage_table(&self) -> Table {
        let row = |u: &UsageRow| Row {
            key: format!("{}/{}/{}", u.volume_id, u.by, u.name),
            cells: vec![
                text(u.name.clone()),
                text(if u.by == "profile" {
                    "Home folder"
                } else {
                    "Account"
                }),
                Cell::Size(Some(u.allocated)),
                Cell::Size(Some(u.bytes)),
                Cell::Count(u.files),
                text(self.volume_name(&u.volume_id)),
            ],
        };
        Table {
            columns: vec![
                left("Name", 32),
                left("Kind", 13),
                right("On disk", 12),
                right("Size", 12),
                right("Files", 12),
                left("Volume", 18),
            ],
            rows: self.data.usage.iter().map(row).collect(),
        }
    }

    fn folders_table(&self) -> Table {
        let row = |f: &FlagRow| Row {
            key: format!("{}/{}", f.volume_id, f.path),
            cells: vec![
                text(self.path(&f.volume_id, &f.path)),
                Cell::Size(Some(f.bytes)),
                Cell::Count(f.files),
                text(f.reasons.join(", ")),
                text(self.volume_name(&f.volume_id)),
            ],
        };
        Table {
            columns: vec![
                left("Folder", 48),
                right("Size", 12),
                right("Files", 12),
                left("Why", 44),
                left("Volume", 18),
            ],
            rows: self.data.folders.iter().map(row).collect(),
        }
    }

    fn duplicates_table(&self) -> Table {
        let row = |i: &DuplicateItem| {
            let place = |c: &CopyRow| self.place(&c.volume_id, &c.path);
            let others: Vec<String> = i.paths.iter().skip(1).take(5).map(place).collect();
            let mut others = others.join("; ");
            if i.copies > 6 {
                others.push_str(&format!("; and {} more", i.copies - 6));
            }
            Row {
                key: copies_key(i),
                cells: vec![
                    text(name_of(&i.paths[0].path)),
                    Cell::Size(Some(i.high)),
                    Cell::Size(Some(i.low)),
                    Cell::Size(Some(i.other_volumes)),
                    text(match (i.kind, i.confirmed) {
                        (ItemKind::Folder, true) => "Folder",
                        (ItemKind::Folder, false) => "Folder, likely",
                        (ItemKind::File, true) => "File",
                        (ItemKind::File, false) => "File, likely",
                    }),
                    Cell::Count(i.copies),
                    text(place(&i.paths[0])),
                    text(others),
                ],
            }
        };
        Table {
            columns: vec![
                left("Name", 26),
                right("Extra copies", 12),
                right("At least", 11),
                right("Other volumes", 13),
                left("Kind", 13),
                right("Copies", 8),
                left("One copy", 46),
                left("The others", 90),
            ],
            rows: self.data.duplicates.items.iter().map(row).collect(),
        }
    }

    fn reference_table(&self) -> Table {
        let row = |i: &ReferenceItem| Row {
            key: format!("{}/{}", i.volume_id, i.path),
            cells: vec![
                text(match name_of(&i.path) {
                    "" => "Whole volume",
                    name => name,
                }),
                Cell::Size(Some(i.bytes)),
                text(match i.standing {
                    Standing::There => "Yes",
                    Standing::Likely => "Likely",
                    Standing::NotKnown => "Not known",
                    Standing::NotThere => "No",
                }),
                text(match i.kind {
                    ItemKind::Folder => "Folder",
                    ItemKind::File => "File",
                }),
                Cell::Count(i.files),
                text(self.path(&i.volume_id, &i.path)),
                text(self.volume_name(&i.volume_id)),
                text(
                    i.example
                        .as_ref()
                        .map_or(String::new(), |e| self.place(&e.volume_id, &e.path)),
                ),
            ],
        };
        Table {
            columns: vec![
                left("Name", 26),
                right("Size", 11),
                left("There", 10),
                left("Kind", 8),
                right("Files", 9),
                left("Path", 46),
                left("Volume", 18),
                left("Copy of its largest file", 60),
            ],
            rows: self.data.reference.items.iter().map(row).collect(),
        }
    }

    fn extracted_table(&self) -> Table {
        let row = |e: &ExtractedRow| Row {
            key: format!("{}/{}", e.volume_id, e.path),
            cells: vec![
                text(name_of(&e.path)),
                Cell::Size(Some(e.high)),
                Cell::Size(Some(e.low)),
                Cell::Count(e.files),
                Cell::Size(Some(e.unpacked_bytes)),
                text(match &e.extracted_to {
                    Some(p) => self.place(&p.volume_id, &p.path),
                    None => "In more than one place".to_string(),
                }),
                text(self.path(&e.volume_id, &e.path)),
                text(self.volume_name(&e.volume_id)),
            ],
        };
        Table {
            columns: vec![
                left("Name", 26),
                right("Archive", 11),
                right("At least", 11),
                right("Files", 9),
                right("Unpacked", 11),
                left("Unpacked in", 48),
                left("Archive's path", 48),
                left("Volume", 18),
            ],
            rows: self.data.extracted.iter().map(row).collect(),
        }
    }

    fn siblings_table(&self) -> Table {
        let place = |s: &Side| {
            let file = self.place(&s.volume_id, &s.path);
            match &s.inside {
                Some(inside) => format!("{inside}, in {file}"),
                None => file,
            }
        };
        let row = |s: &SiblingRow| Row {
            key: format!("{}|{}", side_key(&s.one), side_key(&s.other)),
            cells: vec![
                text(name_of(s.one.inside.as_deref().unwrap_or(&s.one.path))),
                Cell::Count(s.percent as u64),
                Cell::Count(s.same),
                Cell::Count(s.changed),
                Cell::Count(s.missing),
                Cell::Count(s.added),
                text(place(&s.other)),
                text(place(&s.one)),
                text(differences_of(s)),
                text(dates_of(s)),
                Cell::Time(s.unpacked_at),
            ],
        };
        let mut table = Table {
            columns: vec![
                left("Name", 26),
                right("Same, %", 9),
                right("Same files", 11),
                right("Changed", 9),
                right("Not there", 10),
                right("Added there", 12),
                left("Much like", 48),
                left("Its path", 48),
                left("What differs", 40),
                left("Dates", 40),
                left("Unpacked", 18),
            ],
            rows: self.data.siblings.rows.iter().map(row).collect(),
        };
        // "Never" would be wrong: it is not known, or nothing was unpacked.
        for row in &mut table.rows {
            if let Some(cell @ Cell::Time(None)) = row.cells.last_mut() {
                *cell = text("");
            }
        }
        table
    }

    fn scans_table(&self) -> Table {
        let row = |s: &ScanRow| {
            let stat = |name: &str| {
                let n = s.stats.as_ref().and_then(|v| v.get(name)?.as_u64());
                n.unwrap_or(0)
            };
            Row {
                key: s.scan_id.to_string(),
                cells: vec![
                    Cell::Count(s.scan_id as u64),
                    Cell::Time(Some(s.started_at)),
                    text(match s.status.as_str() {
                        "completed" => "Finished",
                        "interrupted" => "Stopped early",
                        "running" => "Running",
                        _ => "Failed",
                    }),
                    text(self.volume_name(&s.volume_id)),
                    text(if s.root_path.is_empty() {
                        "Whole volume".to_string()
                    } else {
                        self.path(&s.volume_id, &s.root_path)
                    }),
                    Cell::Count(stat("files") + stat("rollup_files")),
                    Cell::Count(stat("new") + stat("changed")),
                    Cell::Count(stat("deleted")),
                    Cell::Count(s.error_count.max(0) as u64),
                ],
            }
        };
        Table {
            columns: vec![
                right("Scan", 6),
                left("Started", 18),
                left("Result", 14),
                left("Volume", 16),
                left("Folder", 30),
                right("Files", 11),
                right("New or changed", 14),
                right("Deleted", 9),
                right("Problems", 10),
            ],
            rows: self.data.scans.iter().map(row).collect(),
        }
    }

    fn problems_table(&self) -> Table {
        let list = self.data.problems.iter().flat_map(|(_, list)| list);
        let of = self.data.problems.as_ref().map(|(scan, _)| *scan);
        let scan = self.data.scans.iter().find(|s| Some(s.scan_id) == of);
        let volume = scan.map_or("", |s| s.volume_id.as_str());
        let row = |(i, e): (usize, &ErrorRow)| Row {
            key: i.to_string(),
            cells: vec![
                text(self.path(volume, &e.path)),
                text(match e.kind.as_str() {
                    "read-dir" => "Folder could not be listed",
                    "stat" => "Details could not be read",
                    "read" => "Contents could not be read",
                    "silent-change" => "Changed without a new date",
                    "volume" => "Volume was disconnected",
                    _ => "Problem",
                }),
                text(e.message.clone()),
            ],
        };
        Table {
            columns: vec![
                left("Path", 60),
                left("What happened", 28),
                left("Reason", 50),
            ],
            rows: list.enumerate().map(row).collect(),
        }
    }

    // --- doing ------------------------------------------------------------

    fn ask(&mut self, action: ShowAction) {
        self.loading += 1;
        let answered = self.show.apply(action);
        debug_assert!(
            answered.is_empty(),
            "every query the app makes runs as a job"
        );
    }

    fn reload(&mut self) {
        // No database yet is an empty app, not a failure.
        if !self.db.exists() {
            return;
        }
        if self.loading > 0 {
            self.reload_after = true;
            return;
        }
        self.ask(if self.viewer {
            ShowAction::KnownVolumes
        } else {
            ShowAction::Volumes
        });
        self.ask(ShowAction::Scans { limit: SCANS_SHOWN });
        self.ask(ShowAction::Space { scan: None });
        self.ask(ShowAction::Usage);
        self.ask(ShowAction::Flags);
        self.ask(ShowAction::Computers);
        self.ask(ShowAction::Whereabouts);
        if !self.viewer {
            self.files.apply(FilesAction::Lists);
            self.files.apply(FilesAction::Kept);
        }
        self.ask(ShowAction::Siblings {
            limit: DUPLICATES_SHOWN,
        });
        self.ask(ShowAction::Songs);
        self.ask(ShowAction::Videos);
        self.ask(ShowAction::Photos);
        self.ask_to_sort();
        self.ask(ShowAction::Documents);
        self.ask(ShowAction::Junk);
        self.ask(ShowAction::Only);
        self.ask(ShowAction::Damaged);
        self.ask_about_copies();
    }

    fn ask_about_copies(&mut self) {
        self.ask(ShowAction::Figures);
    }

    // The scans are known: list the problems of the chosen one, else of the newest with any.
    fn load_problems(&mut self) {
        let newest = || {
            let mut scans = self.data.scans.iter();
            scans.find(|s| s.error_count > 0).map(|s| s.scan_id)
        };
        match self.problems_of.or_else(newest) {
            Some(scan) => self.ask(ShowAction::Errors { scan }),
            None => self.data.problems = None,
        }
    }

    fn ask_user(
        &mut self,
        question: Question,
        title: &str,
        text: String,
        choices: Vec<&'static str>,
        default: usize,
    ) -> Vec<AppEffect> {
        self.question = Some(question);
        vec![AppEffect::Ask {
            title: title.to_string(),
            text,
            choices,
            default,
        }]
    }

    /// Scan a folder, after a question if that would read all of a network share.
    fn scan_or_ask(&mut self, path: PathBuf) -> Vec<AppEffect> {
        if self.quick || !platform::is_network(&path) {
            return self.start_scan(path, self.quick);
        }
        let text = format!(
            "{} is on another machine. A full scan reads every new file there over the network, \
             which can take days for a large one. A quick scan reads names, sizes and dates; \
             Find likely copies then reads a little of the files that may be copies.",
            path.display()
        );
        self.ask_user(
            Question::NetworkScan(path),
            "Read everything, or scan quickly?",
            text,
            vec!["Quick scan", "Read everything", "Cancel"],
            0,
        )
    }

    fn start_compare(&mut self, confirm: bool) -> Vec<AppEffect> {
        self.last_result.clear();
        let effects = self.compare.apply(CompareAction::Start {
            db: self.db.clone(),
            options: CompareOptions {
                confirm,
                low_priority: !self.full_speed,
                ..CompareOptions::default()
            },
        });
        self.compare_effects(effects)
    }

    fn compare_effects(&mut self, effects: Vec<CompareEffect>) -> Vec<AppEffect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                CompareEffect::Finished(r) => {
                    self.last_result = compared(&r);
                    self.reload();
                    if !self.home.checking() && !self.confirm.is_empty() {
                        out.extend(not_compared(&r));
                        self.files_changed();
                        out.extend(self.ask_hub_to_confirm());
                    } else if !self.home.checking() {
                        out.extend(not_compared(&r));
                    } else if r.completed {
                        out.extend(self.check_done());
                    } else {
                        self.check_stopped();
                    }
                }
                CompareEffect::Failed(f) => {
                    self.check_stopped();
                    out.push(AppEffect::Alert {
                        title: "The files could not be compared".into(),
                        text: f.message,
                    });
                }
                // The app does not start one.
                CompareEffect::AlreadyRunning | CompareEffect::Rechecked(_) => {}
            }
            if self.closing && !self.working() {
                return vec![AppEffect::Quit];
            }
            out.push(AppEffect::Redraw);
        }
        out
    }

    fn answer(&mut self, button: Option<usize>) -> Vec<AppEffect> {
        match (self.question.take(), button) {
            (Some(Question::NetworkScan(path)), Some(0)) => self.start_scan(path, true),
            (Some(Question::NetworkScan(path)), Some(1)) => self.start_scan(path, false),
            (Some(Question::ConfirmCopies), Some(0)) => self.start_compare(true),
            (Some(Question::LeaveHub), Some(0)) => self.talk(LinkAction::Leave),
            (Some(Question::Script(path)), Some(0)) => vec![AppEffect::Reveal(path)],
            (Some(Question::DeleteList(list)), Some(0)) => {
                self.list_deleted(list);
                vec![AppEffect::Redraw]
            }
            (Some(Question::PutAll), Some(0)) => {
                self.put_all();
                vec![AppEffect::Redraw]
            }
            (Some(Question::FullCheck), Some(0)) => self.check(true),
            (Some(Question::Access), Some(0)) => vec![AppEffect::AllowAccess],
            (Some(Question::Access), Some(1)) => self.check_without_access(),
            (Some(Question::Close), Some(0)) => {
                if !self.working() {
                    return vec![AppEffect::Quit];
                }
                self.closing = true;
                self.stop();
                vec![AppEffect::Redraw]
            }
            _ => Vec::new(),
        }
    }

    fn stop(&mut self) {
        self.scan.apply(ScanAction::Cancel);
        self.compare.apply(CompareAction::Cancel);
        self.link.apply(LinkAction::Cancel);
    }

    /// The hub was to be asked again later; whatever comes now does it anyway.
    fn leave_waiting(&mut self) {
        if std::mem::take(&mut self.home.soon) {
            self.link.apply(LinkAction::Cancel);
        }
    }

    /// Have something done with the hub.
    fn talk(&mut self, action: LinkAction) -> Vec<AppEffect> {
        self.leave_waiting();
        self.linking = true;
        let effects = self.link.apply(action);
        self.link_effects(effects)
    }

    /// Send the hub what changed, if there is one.
    fn sync(&mut self) -> Vec<AppEffect> {
        if self.hub.is_none() || self.working() || self.closing {
            return Vec::new();
        }
        let confirm = std::mem::take(&mut self.confirm);
        self.talk(LinkAction::Sync {
            compare: true,
            confirm,
            wait: false,
        })
    }

    fn link_effects(&mut self, effects: Vec<LinkEffect>) -> Vec<AppEffect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                LinkEffect::Approve(_) => {
                    self.home.step = Step::LetIn;
                    out.push(AppEffect::Redraw);
                    continue;
                }
                LinkEffect::Watched(w) => {
                    out.extend(self.copy_came(w));
                    continue;
                }
                LinkEffect::Status(s) => {
                    self.hub = s.address;
                    self.keep_watch(0);
                    if self.home.step == Step::Hub && self.hub.is_some() {
                        self.let_in();
                    }
                    out.push(AppEffect::Redraw);
                    continue;
                }
                LinkEffect::Paired(s) => {
                    self.linking = false;
                    self.last_result = "This computer is connected".into();
                    self.hub = s.address;
                    self.keep_watch(5);
                    self.let_in();
                    out.extend(self.sync());
                }
                LinkEffect::Left(_) => {
                    (self.linking, self.hub) = (false, None);
                    self.show_everywhere(false);
                    self.last_result = "Disconnected from your NAS".into();
                    self.reload();
                }
                LinkEffect::Synced(r) => {
                    self.linking = false;
                    self.hub_answered(r.more_soon);
                    self.files_changed();
                    self.last_result = match r.folders {
                        0 if r.busy => "Your NAS is still working out what is where".into(),
                        0 => "The comparison with your NAS is up to date".into(),
                        n => format!("Sent your NAS {} that changed", counted(n, "folder")),
                    };
                    if let Some((volume, why)) = r.refused.first() {
                        let name = self.volume_name(volume);
                        self.last_result = format!("Your NAS did not take {name}: {why}");
                    }
                    self.reload();
                }
                LinkEffect::Failed(f) => {
                    self.linking = false;
                    if self.home.step == Step::LetIn {
                        self.home.step = Step::Hub;
                    }
                    let expected = std::mem::take(&mut self.home.gave_up);
                    // One that was to be asked again is asked after the next check.
                    if !std::mem::take(&mut self.home.soon) && !expected {
                        out.push(AppEffect::Alert {
                            title: "Your NAS".into(),
                            text: f.message,
                        });
                    }
                }
            }
            if self.closing && !self.working() {
                return vec![AppEffect::Quit];
            }
            out.push(AppEffect::Redraw);
        }
        out
    }

    fn start_scan(&mut self, path: PathBuf, quick: bool) -> Vec<AppEffect> {
        self.scan_with(path, quick, self.full_speed, Vec::new(), SyncMarks::Label)
    }

    fn scan_with(
        &mut self,
        path: PathBuf,
        quick: bool,
        full_speed: bool,
        exclude: Vec<String>,
        marks: SyncMarks,
    ) -> Vec<AppEffect> {
        self.leave_waiting();
        let request = ScanRequest {
            path,
            db: self.db.clone(),
            rules: RulesChoice::Builtin,
            exclude,
            own_folders: Vec::new(),
            marks,
            verify: Verify::None,
            threads: 0,
            full_speed,
            quick,
            volume_id: None,
            agent_version: self.version.clone(),
        };
        self.last_result.clear();
        let effects = self.scan.apply(ScanAction::Start(Box::new(request)));
        self.scan_effects(effects)
    }

    fn command(&mut self, command: Command) -> Vec<AppEffect> {
        // A key can name a command that is greyed out or not on this page.
        let button = self.buttons().into_iter().find(|b| b.command == command);
        if !button.is_some_and(|b| b.enabled) {
            return Vec::new();
        }
        match command {
            Command::ScanFolder => {
                return vec![AppEffect::PickFolder {
                    title: "Choose a folder to scan",
                }]
            }
            Command::Stop => self.stop(),
            Command::SortOut => self.choose_folder(true),
            Command::CompareWith => self.choose_folder(false),
            Command::SameSong => self.answer_songs(true),
            Command::OtherSong => self.answer_songs(false),
            Command::Look => return self.look().map(AppEffect::Look).into_iter().collect(),
            Command::PutOnList => return self.put_on_list(false),
            Command::PutAllOnList => return self.put_on_list(true),
            Command::OpenList => return self.show_list(),
            Command::ScanVolume => {
                if let Some(mount) = self.selected_volume().and_then(|v| v.mount_point.clone()) {
                    return self.scan_or_ask(mount.into());
                }
            }
            Command::ToggleMark => {
                if let Some(v) = self.selected_volume() {
                    let mark = if v.permanent {
                        Mark::Removable
                    } else {
                        Mark::Permanent
                    };
                    let target = v.volume_id.clone();
                    self.marks.apply(VolumesAction::Mark { target, mark });
                }
            }
            Command::ToggleReference => {
                if let Some(v) = self.selected_volume() {
                    let mark = if v.reference {
                        Mark::NotReference
                    } else {
                        Mark::Reference
                    };
                    let target = v.volume_id.clone();
                    self.marks.apply(VolumesAction::Mark { target, mark });
                }
            }
            Command::ScanAgain => {
                if let Some(path) = self.selected_scan().and_then(|s| self.folder_of(s)) {
                    return self.scan_or_ask(path);
                }
            }
            Command::FindCopies => return self.start_compare(false),
            Command::ConfirmCopies => {
                let d = &self.data.duplicates;
                let text = format!(
                    "{} in {} will be read in full, the largest first. You can stop at any time: \
                     what was read is kept.",
                    format_size(d.unconfirmed_bytes),
                    counted(d.unconfirmed_files, "file")
                );
                let choices = vec!["Read them", "Cancel"];
                let title = "Confirm the likely copies?";
                return self.ask_user(Question::ConfirmCopies, title, text, choices, 1);
            }
            Command::Everywhere => self.show_everywhere(self.everywhere.is_none()),
            Command::Quick => self.quick = !self.quick,
            Command::SyncHub => return self.sync(),
            Command::Home => return self.press(Act::Home),
            Command::ShowProblems => {
                self.problems_of = self.selected_scan().map(|s| s.scan_id);
                self.page = Page::Problems;
                self.load_problems();
            }
            Command::Refresh => self.reload(),
            Command::FullSpeed => self.full_speed = !self.full_speed,
        }
        vec![AppEffect::Redraw]
    }

    fn scan_effects(&mut self, effects: Vec<ScanEffect>) -> Vec<AppEffect> {
        let mut out = Vec::new();
        let mut scanned = false;
        for effect in effects {
            match effect {
                ScanEffect::Finished(report) => {
                    self.last_result = summary(&report);
                    self.problems_of = None;
                    self.found_synced(&report.sync_roots);
                    match (self.home.checking(), report.completed) {
                        (true, true) => out.extend(self.next_folder()),
                        (true, false) => {
                            self.check_stopped();
                            self.reload();
                        }
                        (false, _) => {
                            self.reload();
                            scanned = true;
                        }
                    }
                }
                ScanEffect::Failed(f) => {
                    out.push(AppEffect::Alert {
                        title: "The scan could not be done".into(),
                        text: f.message,
                    });
                    // A drive that is not there must not keep the other folders out.
                    out.extend(self.next_folder());
                }
                ScanEffect::AlreadyRunning => {}
            }
            if self.closing && !self.working() {
                return vec![AppEffect::Quit];
            }
        }
        if scanned {
            out.extend(self.sync());
        }
        out.push(AppEffect::Redraw);
        out
    }

    fn show_effect(&mut self, effect: ShowEffect) -> Option<AppEffect> {
        self.loading = self.loading.saturating_sub(1);
        match effect {
            ShowEffect::Volumes(rows) => self.data.volumes = rows,
            ShowEffect::Scans(rows) => {
                self.data.scans = rows;
                self.load_problems();
            }
            ShowEffect::Space(rows) => self.data.space = rows,
            ShowEffect::Usage(rows) => self.data.usage = rows,
            ShowEffect::Flags(rows) => self.data.folders = rows,
            ShowEffect::Figures(found) => {
                self.data.counted = found.is_some();
                let found = found.map_or_else(Figures::default, |f| *f);
                self.data.duplicates = found.duplicates;
                self.data.reference = found.reference;
                self.data.extracted = found.extracted;
            }
            ShowEffect::Siblings(report) => self.data.siblings = report,
            ShowEffect::Songs(report) => self.data.songs = report,
            ShowEffect::SortedOut(rows) => self.data.sorted = rows,
            ShowEffect::Videos(report) => self.data.videos = report,
            ShowEffect::Photos(report) => self.data.photos = report,
            ShowEffect::Answered => {
                self.ask(ShowAction::Songs);
                self.ask(ShowAction::Videos);
                self.ask(ShowAction::Photos);
            }
            ShowEffect::Documents(report) => self.data.documents = report,
            ShowEffect::Junk(report) => self.data.junk = report,
            ShowEffect::Only(report) => self.data.only = report,
            ShowEffect::Damaged(all) => self.data.damaged = all,
            ShowEffect::Found(found) => self.found = Some(found),
            ShowEffect::Computers(rows) => self.data.computers = rows,
            ShowEffect::Whereabouts(known) => {
                self.data.known = known;
                self.data.known_read = true;
            }
            ShowEffect::Errors { scan, rows } => self.data.problems = Some((scan, rows)),
            // Nothing the app asks for yet.
            ShowEffect::Duplicates(_)
            | ShowEffect::Reference(_)
            | ShowEffect::Extracted(_)
            | ShowEffect::Rules(_)
            | ShowEffect::Version(_)
            | ShowEffect::Containers(_)
            | ShowEffect::Contents(_) => {}
            ShowEffect::Failed(f) => {
                return Some(AppEffect::Alert {
                    title: "The index could not be read".into(),
                    text: f.message,
                })
            }
        }
        None
    }
}

impl Controller for AppController {
    type Action = AppAction;
    type Effect = AppEffect;

    fn apply(&mut self, action: AppAction) -> Vec<AppEffect> {
        match action {
            AppAction::Open(page) => self.page = page,
            AppAction::Command(command) => return self.command(command),
            AppAction::Line(at) => {
                let line = self.screen().and_then(|s| s.lines.into_iter().nth(at));
                return line
                    .and_then(|l| l.act)
                    .map_or(Vec::new(), |act| self.press(act));
            }
            AppAction::Press(at) => {
                let button = self.screen().and_then(|s| s.buttons.into_iter().nth(at));
                let button = button.filter(|b| b.enabled);
                return button.map_or(Vec::new(), |b| self.press(b.act));
            }
            // The shell shows it already.
            AppAction::Typed(text) => {
                match self.home.step {
                    Step::List => self.list_name(text),
                    Step::Prefix(_) | Step::Outs(_) | Step::OutsName(_) => {
                        self.review.prefix = text
                    }
                    Step::Search => self.wanted = text,
                    _ => self.typed(text),
                }
                return Vec::new();
            }
            AppAction::Pick(row) => self.pick(vec![row]),
            AppAction::PickAll => self.pick_all(),
            AppAction::SelectCopy(row) => self.select_copy(row),
            AppAction::Filter(words) => self.filter(words),
            AppAction::LeastSize(which) => self.least_size(which),
            AppAction::Kind(which) => self.show_kind(which),
            AppAction::FullPaths => self.full_paths(),
            AppAction::Context { copy } => return self.context(copy),
            AppAction::Menu(which) => return self.chosen(which),
            AppAction::ActivateCopy => return self.reveal(true),
            AppAction::Key(key) => {
                let everywhere = [Command::Refresh, Command::Stop];
                let here = |c: &Command| self.home.advanced || everywhere.contains(c);
                let bound = KEYS.iter().find(|(k, c)| *k == key && here(c));
                return bound.map_or(Vec::new(), |(_, command)| self.command(*command));
            }
            AppAction::Select(row) if matches!(self.listing(), Listing::Review(..)) => {
                self.select_file(row);
            }
            AppAction::Select(row) => {
                let key = row
                    .filter(|_| self.is_list())
                    .and_then(|i| self.table().rows.get(i).map(|r| r.key.clone()));
                match key {
                    Some(key) => self.selected.insert(self.listing(), key),
                    None => self.selected.remove(&self.listing()),
                };
            }
            AppAction::Sort(column) => {
                if !self.is_list() {
                    return Vec::new();
                }
                let now = self.sorts.get(&self.listing()).copied();
                let table = self.table();
                let Some(title) = table.columns.get(column) else {
                    return Vec::new();
                };
                let descending = match now {
                    Some(s) if s.column == column => !s.descending,
                    // Numbers are asked for largest first, names from A.
                    _ => title.right,
                };
                self.sorts
                    .insert(self.listing(), Sort { column, descending });
                if matches!(self.listing(), Listing::Review(..)) {
                    self.sift();
                }
            }
            AppAction::Activate => {
                if matches!(self.listing(), Listing::Review(..)) {
                    return self.open_row();
                }
                return match self.page {
                    Page::Scans => self.command(Command::ShowProblems),
                    Page::Songs
                    | Page::SongVersions
                    | Page::Videos
                    | Page::VideoVersions
                    | Page::Photos
                    | Page::PhotoVersions
                    | Page::MediaFolders
                    | Page::SortOut
                    | Page::Documents
                    | Page::Only
                    | Page::Damaged
                    | Page::Junk => self.show_place(),
                    _ => Vec::new(),
                };
            }
            AppAction::FolderPicked(None) => return Vec::new(),
            AppAction::FolderPicked(Some(path)) if !self.home.advanced => {
                return self.folder_picked(path)
            }
            AppAction::FolderPicked(Some(path)) => return self.scan_or_ask(path),
            AppAction::Answer(button) => return self.answer(button),
            AppAction::Looked(what) => self.looked(what),
            AppAction::Close if !self.working() => return vec![AppEffect::Quit],
            AppAction::Close if self.closing => return Vec::new(),
            AppAction::Close => {
                return self.ask_user(
                    Question::Close,
                    "Stop and close?",
                    "What has been done is kept, and the next run carries on from it.".into(),
                    vec!["Stop and close", "Keep going"],
                    1,
                )
            }
        }
        vec![AppEffect::Redraw]
    }

    fn tick(&mut self) -> Vec<AppEffect> {
        let mut out = Vec::new();
        for effect in self.show.tick() {
            out.extend(self.show_effect(effect));
        }
        if self.loading == 0 && std::mem::take(&mut self.reload_after) {
            self.reload();
        }
        let answered = self.files.tick();
        out.extend(self.files_effects(answered));
        for effect in self.marks.tick() {
            match effect {
                VolumesEffect::Marked(v) => {
                    let known = self.data.volumes.iter_mut();
                    if let Some(old) = known.into_iter().find(|o| o.volume_id == v.volume_id) {
                        *old = v;
                    }
                    // Which copies stay, and what is on a reference volume, follow from the marks.
                    self.ask_about_copies();
                }
                VolumesEffect::Failed(f) => out.push(AppEffect::Alert {
                    title: "The volume could not be marked".into(),
                    text: f.message,
                }),
            }
        }
        let finished = self.scan.tick();
        out.extend(self.scan_effects(finished));
        let finished = self.compare.tick();
        out.extend(self.compare_effects(finished));
        let finished = self.link.tick();
        out.extend(self.link_effects(finished));
        out.extend(self.check_if_due());
        out
    }
}

/// A stored path, which always has `/`, as this system writes paths.
fn native(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.to_string()
    }
}

/// A path can be in a certain group and in a likely one.
fn side_key(s: &Side) -> String {
    format!(
        "{}/{}/{}",
        s.volume_id,
        s.path,
        s.inside.as_deref().unwrap_or_default()
    )
}

/// The files two siblings differ in, the first few by name.
fn differences_of(s: &SiblingRow) -> String {
    let part = |what: &str, paths: &[String], all: u64| {
        let named: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
        let more = all.saturating_sub(named.len() as u64);
        match (named.is_empty(), more) {
            (true, _) => None,
            (_, 0) => Some(format!("{what}: {}", named.join(", "))),
            _ => Some(format!("{what}: {} and {more} more", named.join(", "))),
        }
    };
    let parts = [
        part("Changed", &s.changed_paths, s.changed),
        part("Not there", &s.missing_paths, s.missing),
        part("Added there", &s.added_paths, s.added),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join("; ")
}

/// What the dates say about two siblings.
fn dates_of(s: &SiblingRow) -> String {
    let mut out = Vec::new();
    if s.dated > 0 {
        out.push(format!(
            "{} of {} same files have the same date",
            s.same_date, s.dated
        ));
    }
    if s.newer > 0 {
        out.push(format!("{} of the changed are newer there", s.newer));
    }
    out.join("; ")
}

fn copies_key(i: &DuplicateItem) -> String {
    let first = &i.paths[0];
    format!(
        "{:?}/{}/{}/{}",
        i.kind, i.confirmed, first.volume_id, first.path
    )
}

/// The last part of a stored path: what the file or folder is called.
fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn size_range(low: u64, high: u64) -> String {
    if low == high {
        format_size(high)
    } else {
        format!("{} to {}", format_size(low), format_size(high))
    }
}

fn counted(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn text(t: impl Into<String>) -> Cell {
    Cell::Text(t.into())
}

fn left(title: &'static str, width: u16) -> Column {
    Column {
        title,
        width,
        right: false,
    }
}

fn right(title: &'static str, width: u16) -> Column {
    Column {
        title,
        width,
        right: true,
    }
}

fn space_kind(kind: &str) -> &str {
    match kind {
        "page-file" => "Page file",
        "hibernation-file" => "Hibernation file",
        "windows-old" => "Previous Windows",
        "recycle-bin" => "Recycle Bin",
        "trash" => "Trash",
        "shadow-copies" => "Shadow copies",
        "snapshots" => "Snapshots",
        "purgeable" => "Purgeable space",
        "docker" => "Docker",
        other => other,
    }
}

fn compared(r: &CompareReport) -> String {
    let mut out = format!(
        "{} {}, {} read; {} likely to be copies and not confirmed",
        if r.completed {
            "Compared"
        } else {
            "Stopped after comparing"
        },
        counted(r.sampled + r.hashed, "file"),
        format_size(r.read_bytes),
        counted(r.unconfirmed, "file")
    );
    if r.errors > 0 {
        out.push_str(&format!(", {}", counted(r.errors, "problem")));
    }
    out
}

/// What the user has to know when some files could not be looked at.
fn not_compared(r: &CompareReport) -> Option<AppEffect> {
    let mut lines = Vec::new();
    if r.not_connected > 0 {
        let files = counted(r.not_connected, "file");
        lines.push(format!("{files} on volumes that are not connected."));
    }
    if r.changed > 0 {
        let files = counted(r.changed, "file");
        lines.push(format!("{files} gone or changed. Scan again to see them."));
    }
    if r.errors > 0 {
        let first = r.first_errors.first();
        let first = first.map_or(String::new(), |e| {
            format!(" The first: {}: {}", native(&e.path), e.message)
        });
        let files = counted(r.errors, "file");
        lines.push(format!("{files} could not be read.{first}"));
    }
    (!lines.is_empty()).then(|| AppEffect::Alert {
        title: "Some files were not compared".into(),
        text: lines.join("\n"),
    })
}

fn summary(r: &ScanReport) -> String {
    let c = &r.counts;
    let mut out = format!(
        "Scan {} {}: {}, {} new, {} changed, {} deleted",
        r.scan_id,
        if r.completed {
            "finished"
        } else {
            "was stopped early"
        },
        counted(c.files + c.rollup_files, "file"),
        c.new,
        c.changed,
        c.deleted
    );
    if c.errors > 0 {
        out.push_str(&format!(", {}", counted(c.errors, "problem")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoNotify;
    use std::time::{Duration, Instant};

    struct Fixture {
        tmp: tempfile::TempDir,
        app: AppController,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir(tmp.path().join("tree")).unwrap();
            std::fs::write(tmp.path().join("tree/a.txt"), b"alpha").unwrap();
            std::fs::write(tmp.path().join("tree/b.txt"), b"bravo").unwrap();
            std::fs::write(tmp.path().join("tree/copy.txt"), b"bravo").unwrap();
            let db = tmp.path().join("agent.db");
            let mut app = AppController::new(Arc::new(NoNotify), db, "test");
            app.press(Act::Advanced);
            Fixture { tmp, app }
        }

        /// Tick until nothing runs; every effect but the redraws.
        fn settle(&mut self) -> Vec<AppEffect> {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut out = Vec::new();
            loop {
                out.extend(self.app.tick());
                if !self.app.working() && self.app.loading == 0 && !self.app.files.working() {
                    assert!(!self.app.reload_after);
                    out.retain(|e| *e != AppEffect::Redraw);
                    return out;
                }
                assert!(Instant::now() < deadline, "the app never settled");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn scan(&mut self) {
            let tree = self.tmp.path().join("tree");
            self.app.apply(AppAction::FolderPicked(Some(tree)));
            assert!(self.settle().is_empty());
        }

        fn enabled(&self, command: Command) -> bool {
            let view = self.app.view();
            view.buttons
                .iter()
                .any(|b| b.command == command && b.enabled)
        }
    }

    // Milestone 7, the web console: the same pages, and nothing on them starts anything.
    #[test]
    fn a_viewer_shows_the_index_and_has_no_commands() {
        let mut fx = Fixture::new();
        fx.scan();
        let db = fx.app.db.clone();
        fx.app = AppController::viewer(Arc::new(NoNotify), db, "test");
        assert!(fx.settle().is_empty());
        for page in Page::ALL {
            assert!(fx.app.view_of(page, None).buttons.is_empty());
        }
        let scan = AppAction::Command(Command::ScanFolder);
        assert!(fx.app.apply(scan).is_empty());
        let volumes = fx.app.view_of(Page::Volumes, None).table;
        assert!(volumes.columns.iter().all(|c| c.title != "State"));
        assert_eq!(volumes.columns.len(), volumes.rows[0].cells.len());

        let sort = Sort {
            column: 0,
            descending: true,
        };
        let copies = fx.app.view_of(Page::Duplicates, Some(sort)).table;
        let places = fx.app.places(&copies.rows[0].key);
        assert_eq!(places.len(), 2);
        assert!(places.iter().any(|p| p.ways[0].1.contains("copy.txt")));
        assert!(fx.app.places("nothing").is_empty());
        let found = ("Found more than once", "0 folders, 1 file".to_string());
        assert!(fx.app.overview().contains(&found));
    }

    // Everything but a folder: one can be left out, and a synced one is without being asked.
    #[test]
    fn a_folder_can_be_left_out_and_a_synced_one_always_is() {
        let mut fx = Fixture::new();
        let tree = fx.tmp.path().join("tree");
        for (file, text) in [
            ("private/diary.txt", "mine"),
            ("SynologyDrive/plan.txt", "ours"),
            ("SynologyDrive/deep/more.txt", "also ours"),
        ] {
            let path = tree.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let live = |fx: &Fixture, name: &str| -> i64 {
            let sql = "SELECT COUNT(*) FROM entries WHERE name = ?1 AND deleted_in_scan IS NULL";
            let db = nasdedup_core::Db::open(&fx.app.db).unwrap();
            db.conn.query_row(sql, [name], |r| r.get(0)).unwrap()
        };
        fx.app.press(Act::Home);
        fx.press("No, only check this computer");
        fx.press("Continue");
        fx.app.home.offers.clear();
        fx.app.home.clouds.clear();
        fx.press("Add a folder...");
        fx.app.apply(AppAction::FolderPicked(Some(tree.clone())));
        fx.press("Start");
        assert!(fx.settle().is_empty());
        assert_eq!((live(&fx, "diary.txt"), live(&fx, "more.txt")), (1, 1));

        // The sync program is there now, and the user wants no look at the other folder.
        std::fs::create_dir(tree.join("SynologyDrive/.SynologyWorkingDirectory")).unwrap();
        fx.app.press(Act::ChooseFolders);
        let pick = fx.press("Leave out a folder...");
        assert!(matches!(pick[0], AppEffect::PickFolder { .. }));
        let private = tree.join("private");
        fx.app.apply(AppAction::FolderPicked(Some(private.clone())));
        let named = |fx: &Fixture, path: &Path| {
            let lines = fx.screen().lines;
            let found = lines.into_iter().find(|l| Path::new(&l.title) == path);
            found.map(|l| l.detail)
        };
        assert!(named(&fx, &private).unwrap().contains("you chose so"));
        fx.press("Start");
        assert!(fx.settle().is_empty());
        for gone in ["diary.txt", "plan.txt", "more.txt"] {
            assert_eq!(live(&fx, gone), 0, "{gone}");
        }
        assert_eq!(live(&fx, "a.txt"), 1);
        assert!(private.join("diary.txt").exists());

        // Both are named with the reason, also after a restart, and one can be taken back.
        let db = fx.app.db.clone();
        fx.app = AppController::new(Arc::new(NoNotify), db, "test");
        assert!(fx.settle().is_empty());
        fx.app.press(Act::ChooseFolders);
        let drive = platform::canonical(&tree).unwrap().join("SynologyDrive");
        let why = named(&fx, &drive).unwrap();
        assert!(why.contains("Synology Drive syncs it"), "{why}");
        fx.app.press(Act::AddFolder);
        let told = fx
            .app
            .apply(AppAction::FolderPicked(Some(drive.join("deep"))));
        assert!(matches!(told[0], AppEffect::Alert { .. }), "{told:?}");
        fx.app.press(Act::TakeBack(0));
        assert!(named(&fx, &private).is_none());
        fx.press("Start");
        assert!(fx.settle().is_empty());
        assert_eq!((live(&fx, "diary.txt"), live(&fx, "plan.txt")), (1, 0));
    }

    // A scan can end while the last one's figures are still being worked out.
    #[test]
    fn what_changes_during_a_load_is_loaded_after_it() {
        let mut fx = Fixture::new();
        fx.scan();
        fx.app.reload();
        assert!(fx.app.loading > 0);
        let row = "INSERT INTO volumes (volume_id) VALUES ('new')";
        nasdedup_core::Db::open(&fx.app.db)
            .unwrap()
            .conn
            .execute(row, [])
            .unwrap();
        // As when that change is a scan's: asked for while the first load runs.
        fx.app.reload();
        assert!(fx.app.reload_after);
        assert!(fx.settle().is_empty());
        assert!(fx.app.data.volumes.iter().any(|v| v.volume_id == "new"));
    }

    #[test]
    fn a_first_run_has_no_database_and_says_how_to_begin() {
        let mut fx = Fixture::new();
        assert!(fx.settle().is_empty());
        let view = fx.app.view();
        assert!(view.table.rows.is_empty());
        assert!(view.empty.contains("Scan folder"));
        assert!(!fx.tmp.path().join("agent.db").exists());
        let pick = fx.app.apply(AppAction::Key(Key::Primary('N')));
        assert!(matches!(pick[..], [AppEffect::PickFolder { .. }]));
        assert!(fx.app.apply(AppAction::FolderPicked(None)).is_empty());
    }

    // M7: music folders are chosen on their page, to sort out or to compare with.
    #[test]
    fn a_music_folder_is_chosen_to_be_sorted_out() {
        let mut fx = Fixture::new();
        fx.scan();
        fx.app.data.songs.folders = vec![crate::FolderRow {
            volume_id: "v".into(),
            path: "music/misc".into(),
            songs: 3,
            ..Default::default()
        }];
        fx.app.apply(AppAction::Open(Page::MediaFolders));
        assert!(!fx.enabled(Command::SortOut));
        fx.app.apply(AppAction::Select(Some(0)));
        let chosen = |fx: &Fixture| match &fx.app.view().table.rows[0].cells[2] {
            Cell::Text(t) => t.to_string(),
            _ => panic!("no word for what is chosen"),
        };
        for (command, word) in [
            (Command::SortOut, "Sort out"),
            (Command::CompareWith, "Compare with"),
            (Command::CompareWith, ""),
        ] {
            fx.app.apply(AppAction::Command(command));
            assert_eq!(chosen(&fx), word);
            assert!(fx.settle().is_empty());
        }
    }

    #[test]
    fn a_scan_fills_every_page() {
        let mut fx = Fixture::new();
        fx.scan();
        let view = fx.app.view();
        assert!(view.status.starts_with("Scan 1 finished: 3 files, 3 new"));
        assert!(!view.busy);
        for (page, rows) in [
            (Page::Volumes, 1),
            (Page::Scans, 1),
            (Page::Usage, 1),
            (Page::Duplicates, 1),
            (Page::Reference, 0),
            (Page::Extracted, 0),
            (Page::Siblings, 0),
            (Page::Songs, 0),
            (Page::MediaFolders, 0),
            (Page::SongVersions, 0),
            (Page::Videos, 0),
            (Page::VideoVersions, 0),
            (Page::Photos, 0),
            (Page::PhotoVersions, 0),
            (Page::SortOut, 0),
            (Page::Documents, 0),
            (Page::Junk, 0),
            (Page::Problems, 0),
            (Page::Space, 0),
        ] {
            fx.app.apply(AppAction::Open(page));
            let view = fx.app.view();
            assert!(view.table.rows.len() >= rows, "{page:?}");
            for row in &view.table.rows {
                assert_eq!(row.cells.len(), view.table.columns.len(), "{page:?}");
            }
        }
    }

    impl Fixture {
        fn screen(&self) -> Screen {
            self.app.view().screen.unwrap()
        }

        /// Press what has this label, on a line or below.
        fn press(&mut self, label: &str) -> Vec<AppEffect> {
            let screen = self.screen();
            let on = |l: &Line| match &l.control {
                Control::Button(text) => *text == label,
                Control::Tick(_) | Control::Choice(_) => l.title == label,
                _ => false,
            };
            if let Some(at) = screen.lines.iter().position(on) {
                return self.app.apply(AppAction::Line(at));
            }
            let at = screen.buttons.iter().position(|b| b.label == label);
            let at = at.unwrap_or_else(|| panic!("{label} in {screen:?}"));
            self.app.apply(AppAction::Press(at))
        }

        fn amounts(&self) -> Vec<(String, String)> {
            let lines = self.screen().lines.into_iter();
            lines.map(|l| (l.title, l.amount)).collect()
        }
    }

    // Milestone 8: a Mac's user is told of Full Disk Access before a check that needs it.
    #[test]
    fn a_check_that_the_system_would_cut_short_asks_first() {
        let mut fx = Fixture::new();
        fx.app.press(Act::Home);
        fx.press("No, only check this computer");
        fx.press("Continue");
        fx.app.home.offers.clear();
        let tree = fx.tmp.path().join("tree");
        fx.app.apply(AppAction::FolderPicked(Some(tree)));
        fx.press("Start");
        assert!(fx.settle().is_empty());
        let allow = Control::Button("Allow...");
        assert_ne!(fx.screen().lines[0].control, allow);

        fx.app.home.closed = true;
        assert_eq!(fx.screen().lines[0].control, allow);
        assert_eq!(fx.press("Allow...")[0], AppEffect::AllowAccess);
        let asked = |fx: &mut Fixture| {
            let effects = fx.app.check_if_open();
            matches!(effects.first(), Some(AppEffect::Ask { .. }))
        };
        assert!(asked(&mut fx));
        let shown = fx.app.apply(AppAction::Answer(Some(0)));
        assert!(shown.contains(&AppEffect::AllowAccess) && !fx.app.home.checking());
        // Not now is not never.
        assert!(asked(&mut fx));
        fx.app.apply(AppAction::Answer(Some(2)));
        assert!(asked(&mut fx) && !fx.app.home.checking());
        fx.app.apply(AppAction::Answer(Some(1)));
        assert!(fx.app.home.checking());
        assert!(fx.settle().is_empty());
        assert!(!asked(&mut fx), "it was told to check anyway");
        assert!(fx.settle().is_empty());
        assert_eq!(fx.screen().lines[0].control, allow);
    }

    // The onboarding: what is asked, in which order, and what one sees after it.
    #[test]
    fn the_setup_leads_to_a_home_screen_that_says_where_the_copies_are() {
        let mut fx = Fixture::new();
        fx.app.press(Act::Home);
        assert!(fx.screen().title.starts_with("Do you have a NAS"));
        // Nothing is asked of a hub that has no name.
        let told = fx.press("Continue");
        assert!(matches!(told[0], AppEffect::Alert { .. }), "{told:?}");
        fx.press("No, only check this computer");
        fx.press("Continue");
        assert_eq!(fx.screen().title, "What should it check?");
        // Not the folders of whoever runs this test.
        fx.app.home.offers.clear();
        let start = fx.screen().buttons.remove(0);
        assert!(!start.enabled, "nothing is chosen");
        let pick = fx.press("Add a folder...");
        assert!(matches!(pick[0], AppEffect::PickFolder { .. }));
        let tree = fx.tmp.path().join("tree");
        fx.app.apply(AppAction::FolderPicked(Some(tree.clone())));
        fx.press("Start");
        assert_eq!(fx.screen().title, "Checking this computer");
        assert!(fx.settle().is_empty());
        let home = fx.screen();
        assert!(home.title.starts_with("Up to "), "{home:?}");
        assert_eq!(home.lines[0].control, Control::Button("Connect"));
        let twice = "More than once on this computer".to_string();
        // How much a small file takes differs between disks.
        let size = &fx
            .amounts()
            .into_iter()
            .find(|(t, _)| *t == twice)
            .unwrap()
            .1;
        assert!(
            home.title.contains(size.as_str()) && size != "0 B",
            "{home:?}"
        );

        fx.press("Review");
        assert!(fx.settle().is_empty());
        let view = fx.app.view();
        assert!(view.screen.unwrap().table);
        assert_eq!(view.listing, Listing::Review(Group::Twice, Level::Files));
        let files = view.files.unwrap();
        assert_eq!((files.count, files.kinds.len()), (1, 1));
        let row = fx.app.file_row(0).unwrap();
        assert_eq!(row.cells.len(), view.table.columns.len());
        assert_eq!((row.kind, row.picked), (FileKind::Documents, false));
        // Both are small, so they were read whole.
        assert_eq!(row.cells[3], text("Full match (SHA-256)"));
        fx.app.apply(AppAction::Sort(2));
        assert_eq!(fx.app.view().sort.unwrap().column, 2);
        // The filters, and back.
        let count = |fx: &Fixture| fx.app.view().files.unwrap().count;
        for (action, undo) in [
            (
                AppAction::Filter("zebra".into()),
                AppAction::Filter("".into()),
            ),
            (AppAction::LeastSize(1), AppAction::LeastSize(0)),
            (AppAction::Kind(0), AppAction::Kind(0)),
        ] {
            fx.app.apply(action);
            assert_eq!(count(&fx), 0);
            fx.app.apply(undo);
            assert_eq!(count(&fx), 1);
        }
        // The same files as folders and by type, each with the way back to them.
        fx.press("Folders");
        let view = fx.app.view();
        assert_eq!(view.listing, Listing::Review(Group::Twice, Level::Folders));
        assert_eq!(view.files.unwrap().count, 1);
        let row = fx.app.file_row(0).unwrap();
        assert_eq!(row.cells.len(), view.table.columns.len());
        fx.app.apply(AppAction::Select(Some(0)));
        assert_eq!(fx.app.view().files.unwrap().copies.rows.len(), 2);
        fx.app.apply(AppAction::Pick(0));
        assert!(fx.settle().is_empty() && fx.app.file_row(0).unwrap().picked);
        fx.app.apply(AppAction::Pick(0));
        assert!(fx.settle().is_empty() && !fx.app.file_row(0).unwrap().picked);
        fx.app.apply(AppAction::Select(Some(0)));
        fx.app.apply(AppAction::Activate);
        assert!(fx.screen().about.starts_with("Only what is in both"));
        assert_eq!(count(&fx), 1);
        fx.press("All folders");
        fx.press("File types");
        let view = fx.app.view();
        assert_eq!(view.listing, Listing::Review(Group::Twice, Level::Types));
        let row = fx.app.file_row(0).unwrap();
        assert_eq!(row.cells.len(), view.table.columns.len());
        fx.press("Files");

        // A list of what is left out: made, filled, used, and not used any more.
        let choose = |fx: &mut Fixture, button: &str, wanted: &str| {
            let menu = fx.press(button);
            let AppEffect::Menu(labels) = &menu[0] else {
                panic!("{menu:?}");
            };
            let at = labels.iter().position(|l| l.starts_with(wanted));
            assert!(at.is_some(), "{wanted} in {labels:?}");
            fx.app.apply(AppAction::Menu(at));
            assert!(fx.settle().is_empty());
        };
        choose(&mut fx, "Leave out...", "New list...");
        fx.app.apply(AppAction::Typed("Texts".into()));
        fx.press("Save");
        assert!(fx.settle().is_empty());
        assert_eq!(fx.screen().title, "What \"Texts\" leaves out");
        fx.app.apply(AppAction::Typed("*.txt".into()));
        fx.press("Add");
        assert!(fx.settle().is_empty());
        assert_eq!(fx.screen().lines[1].title, "*.txt");
        fx.press("Back");
        assert_eq!(count(&fx), 0);
        assert!(fx.screen().about.starts_with("Without \"Texts\"."));
        choose(&mut fx, "Leave out...", "Show everything");
        assert_eq!(count(&fx), 1);
        choose(&mut fx, "Leave out...", "Leave out \"Texts\"");
        choose(&mut fx, "Leave out...", "Edit \"Texts\"");
        fx.press("Remove");
        assert!(fx.settle().is_empty());
        fx.press("Delete list");
        assert!(fx.settle().is_empty());
        assert_eq!(count(&fx), 1);

        // Every copy of the file, and what can be done with it.
        fx.app.apply(AppAction::Select(Some(0)));
        assert!(fx.settle().is_empty());
        assert_eq!(fx.app.view().files.unwrap().copies.rows.len(), 2);
        // A file that is filtered away takes its copies with it.
        fx.app.apply(AppAction::Kind(0));
        assert!(fx.app.view().files.unwrap().copies.rows.is_empty());
        fx.app.apply(AppAction::Kind(0));
        fx.app.apply(AppAction::Select(Some(0)));
        assert!(fx.settle().is_empty());
        assert_eq!(fx.app.view().files.unwrap().copies.rows.len(), 2);
        let menu = fx.app.apply(AppAction::Context { copy: false });
        let AppEffect::Menu(labels) = &menu[0] else {
            panic!("{menu:?}");
        };
        assert!(labels.contains(&"Show in folder".to_string()), "{labels:?}");
        let keep = labels.iter().position(|l| l.contains("all .txt files"));
        // Wanted twice, it is no extra copy; and the other way round.
        fx.app.apply(AppAction::Menu(keep));
        assert!(fx.settle().is_empty());
        assert_eq!(count(&fx), 0);
        fx.press("Back");
        assert!(fx.screen().title.starts_with("No extra copies"));
        fx.press("Settings");
        fx.press("Change");
        fx.app.press(Act::KeptScreen);
        fx.press("Remove");
        assert!(fx.settle().is_empty());
        assert!(fx.screen().lines.is_empty());
        fx.app.press(Act::Home);

        // A file is picked, and the list becomes a script.
        fx.press("Review");
        assert!(fx.settle().is_empty());
        fx.app.apply(AppAction::Pick(0));
        assert!(fx.settle().is_empty());
        assert!(fx.app.file_row(0).unwrap().picked);
        fx.press("Open cleanup list");
        assert!(fx.settle().is_empty());
        let view = fx.app.view();
        assert_eq!(view.listing, Listing::Cleanup);
        assert_eq!(view.table.rows[0].cells[2], text("Ready"));
        fx.app.apply(AppAction::Typed("My list".into()));
        // It is made for any computer: another one needs to be told what the folder is called there.
        fx.press("Create script...");
        fx.press("On another Linux PC, in a terminal");
        assert!(!fx.screen().buttons[0].enabled, "{:?}", fx.screen());
        fx.press("Change...");
        fx.app.apply(AppAction::Typed("/mnt/pc".into()));
        fx.press("Use this");
        assert!(fx.screen().buttons[0].enabled);
        fx.press("Create script");
        let told = fx.settle();
        let AppEffect::Ask { text, .. } = &told[0] else {
            panic!("{told:?}");
        };
        assert!(text.contains("It has 1 item."), "{text}");
        let shown = fx.app.apply(AppAction::Answer(Some(0)));
        let AppEffect::Reveal(path) = &shown[0] else {
            panic!("{shown:?}");
        };
        let script = std::fs::read_to_string(path).unwrap();
        assert!(path.ends_with("My list.sh") && !script.contains('\r'));
        let line = script.lines().find(|l| l.starts_with("copy '")).unwrap();
        assert!(
            line.starts_with("copy '/mnt/pc/") && line.contains("copy.txt' 5 "),
            "{line}"
        );
        fx.press("Back");
        assert!(fx.settle().is_empty());
        // Nothing but that text was made.
        assert!(fx.tmp.path().join("tree/copy.txt").exists());
        fx.press("Back");
        assert!(fx.settle().is_empty());
        assert_eq!(fx.screen().lines[0].title, "My list");
        fx.press("Back");
        let home = fx.screen();

        // The old pages are one press away, and so is the way back.
        fx.press("Advanced");
        // The extra copy of a duplicate can be put on the list there as well.
        fx.app.apply(AppAction::Open(Page::Duplicates));
        fx.app.apply(AppAction::Select(Some(0)));
        fx.app.apply(AppAction::Command(Command::PutOnList));
        assert!(fx.settle().is_empty());
        let status = fx.app.view().status;
        assert!(fx.app.last_result.contains("1 item put"), "{status}");
        fx.app.apply(AppAction::Open(Page::Volumes));
        assert!(fx.app.view().screen.is_none());
        assert_eq!(fx.app.view().table.rows.len(), 1);
        fx.app.apply(AppAction::Command(Command::Home));
        assert_eq!(fx.screen().title, home.title);

        // Everything is as it was after a restart, and it was checked today.
        let db = fx.app.db.clone();
        fx.app = AppController::new(Arc::new(NoNotify), db, "test");
        assert!(fx.settle().is_empty());
        assert!(!fx.app.working());
        assert_eq!(fx.screen().title, home.title);
        fx.press("Settings");
        let settings = fx.screen();
        assert!(settings.lines[1].detail.ends_with("tree"), "{settings:?}");
        fx.press("Read files in full, to be certain they are the same");
        assert!(fx.screen().lines[5].control == Control::Tick(true));
    }

    // One chooses which of two folders keeps its files, for this list alone, and can take it back.
    #[test]
    fn the_folder_that_is_kept_can_be_chosen_and_the_choice_undone() {
        let mut fx = Fixture::new();
        let tree = fx.tmp.path().join("tree");
        for (at, n) in [("phone", 0), ("phone", 1), ("sorted/a", 0), ("sorted/b", 1)] {
            let folder = tree.join(at);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(format!("{n}.jpg")), vec![n + 1; 9000]).unwrap();
        }
        fx.app.press(Act::Home);
        fx.press("No, only check this computer");
        fx.press("Continue");
        fx.app.home.offers.clear();
        fx.press("Add a folder...");
        fx.app.apply(AppAction::FolderPicked(Some(tree)));
        fx.press("Start");
        assert!(fx.settle().is_empty());
        fx.press("Review");
        assert!(fx.settle().is_empty());
        fx.app.apply(AppAction::Filter("*.jpg".into()));
        let goes = |fx: &Fixture| {
            let row = |i| fx.app.file_row(i).unwrap().cells[1].clone();
            let Cell::Text(folder) = row(0) else { panic!() };
            folder
        };
        let before = goes(&fx);
        let choose = |fx: &mut Fixture, wanted: &str| {
            fx.app.apply(AppAction::Select(Some(0)));
            assert!(fx.settle().is_empty());
            let AppEffect::Menu(labels) = &fx.press("Which stays...")[0] else {
                panic!()
            };
            let at = labels.iter().position(|l| l.starts_with(wanted));
            // The one whose files are listed now, so that the others go.
            assert!(at.is_some(), "{wanted} in {labels:?}");
            fx.app.apply(AppAction::Menu(at));
            assert!(fx.settle().is_empty());
        };
        choose(&mut fx, "Keep the copies in ");
        assert_ne!(goes(&fx), before);
        assert_eq!(fx.app.view().files.unwrap().count, 2);
        choose(&mut fx, "No longer prefer ");
        assert_eq!(goes(&fx), before);
    }

    #[test]
    fn the_number_to_compare_is_shown_until_the_hub_answers() {
        let mut fx = Fixture::new();
        fx.app.press(Act::Home);
        fx.app.linking = true;
        let told = LinkEffect::Approve(crate::link::Approval {
            page: "http://nas:8420/computers".into(),
            number: "123 456".into(),
        });
        fx.app.link_effects(vec![told]);
        assert!(fx.screen().title.starts_with("Approve this computer"));
        assert!(fx.app.working(), "it goes on waiting");
        // The user gave up, so that it ended is no news.
        fx.press("Cancel");
        let ended = crate::Failure::new(crate::FailureKind::BadRequest, "stopped");
        let shown = fx.app.link_effects(vec![LinkEffect::Failed(ended)]);
        assert_eq!(shown, [AppEffect::Redraw]);
        assert!(!fx.app.working());
        assert!(fx.screen().title.starts_with("Do you have a NAS"));
        // Let in, the next question is what to check.
        let status = crate::link::LinkStatus {
            address: Some("nas:8425".into()),
        };
        fx.app.link_effects(vec![LinkEffect::Status(status)]);
        assert_eq!(fx.screen().title, "What should it check?");
    }

    #[test]
    fn siblings_name_what_differs_and_what_the_dates_say() {
        let side = |path: &str, folder| Side {
            volume_id: "v".into(),
            path: path.into(),
            inside: None,
            folder,
            files: 10,
        };
        let row = SiblingRow {
            one: side("app.zip", false),
            other: side("work/app", true),
            same: 4,
            percent: 40,
            changed: 5,
            missing: 1,
            added: 200,
            changed_paths: ["a", "b", "c", "d", "e"].map(String::from).to_vec(),
            missing_paths: vec!["f".into()],
            added_paths: Vec::new(),
            newer: 5,
            dated: 4,
            same_date: 3,
            unpacked_at: None,
            method: String::new(),
        };
        let differs = "Changed: a, b, c and 2 more; Not there: f";
        assert_eq!(differences_of(&row), differs);
        assert_eq!(
            dates_of(&row),
            "3 of 4 same files have the same date; 5 of the changed are newer there"
        );
        let mut fx = Fixture::new();
        fx.app.data.siblings = SiblingReport {
            rows: vec![row],
            total: 1,
            made_at: None,
        };
        fx.app.apply(AppAction::Open(Page::Siblings));
        let table = fx.app.view().table;
        assert_eq!(table.rows[0].cells.len(), table.columns.len());
    }

    #[test]
    fn a_volume_is_marked_from_its_row_and_stays_selected() {
        let mut fx = Fixture::new();
        fx.scan();
        assert!(!fx.enabled(Command::ToggleMark), "nothing is selected");
        fx.app.apply(AppAction::Select(Some(0)));
        assert!(fx.enabled(Command::ToggleMark));
        fx.app.apply(AppAction::Command(Command::ToggleMark));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fx.app.data.volumes[0].permanent {
            fx.app.tick();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        let view = fx.app.view();
        assert_eq!(view.selected, Some(0));
        assert!(view.buttons.iter().any(|b| b.label == "Mark as removable"));
        fx.app.apply(AppAction::Command(Command::Refresh));
        fx.settle();
        assert_eq!(fx.app.view().selected, Some(0), "a refresh keeps it");
    }

    #[test]
    fn a_volume_becomes_the_reference_from_its_row() {
        let mut fx = Fixture::new();
        fx.scan();
        fx.app.apply(AppAction::Select(Some(0)));
        fx.app.apply(AppAction::Command(Command::ToggleReference));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fx.app.data.volumes[0].reference {
            fx.app.tick();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(fx.settle().is_empty());
        let view = fx.app.view();
        assert!(view.buttons.iter().any(|b| b.label == "Not a reference"));
        // The reports followed: both copies are now in the reference set.
        let copies = &fx.app.data.duplicates.items[0].paths;
        assert!(copies.iter().all(|c| c.reference));
        assert_eq!(fx.app.data.reference.reference.len(), 1);
    }

    /// The page's buttons that can be pressed, by ID.
    fn usable(fx: &Fixture) -> Vec<&'static str> {
        let buttons = fx.app.view().buttons.into_iter();
        let usable = buttons.filter(|b| b.enabled && b.ticked.is_none());
        usable.map(|b| b.command.id()).collect()
    }

    // The whole way in the app: scan quickly, find likely copies, confirm them.
    #[test]
    fn copies_are_found_and_confirmed_after_a_quick_scan() {
        let mut fx = Fixture::new();
        for name in ["big1.bin", "big2.bin"] {
            std::fs::write(fx.tmp.path().join("tree").join(name), vec![7; 1 << 20]).unwrap();
        }
        fx.app.apply(AppAction::Command(Command::Quick));
        fx.scan();
        fx.app.apply(AppAction::Open(Page::Duplicates));
        assert_eq!(
            usable(&fx),
            ["home", "scan-folder", "find-copies", "open-list", "refresh"]
        );
        assert!(fx.app.view().table.rows.is_empty(), "nothing was read");
        fx.app.apply(AppAction::Command(Command::FindCopies));
        assert!(fx.app.view().busy);
        assert!(usable(&fx).contains(&"stop"));
        assert!(fx.settle().is_empty());
        let view = fx.app.view();
        assert_eq!(view.table.rows[0].cells[4], text("File, likely"));
        assert!(
            view.status.contains("1.0 MiB more likely"),
            "{}",
            view.status
        );
        assert_eq!(
            usable(&fx),
            [
                "home",
                "scan-folder",
                "confirm-copies",
                "put-all-on-list",
                "open-list",
                "refresh"
            ]
        );
        // Of all that may go at once, what is only likely is no part: the small files were read.
        let all = fx.app.wanted(Page::Duplicates, None).picks;
        assert!(
            !all.is_empty() && all.iter().all(|p| !p.place.1.contains("big")),
            "{all:?}"
        );

        let ask = fx.app.apply(AppAction::Command(Command::ConfirmCopies));
        let [AppEffect::Ask {
            text: asked,
            default: 1,
            ..
        }] = &ask[..]
        else {
            panic!("{ask:?}");
        };
        assert!(asked.starts_with("2.0 MiB in 2 files"), "{asked}");
        assert!(fx.app.apply(AppAction::Answer(Some(1))).is_empty());
        assert!(!fx.app.working());
        fx.app.apply(AppAction::Command(Command::ConfirmCopies));
        fx.app.apply(AppAction::Answer(Some(0)));
        assert!(fx.settle().is_empty());
        assert_eq!(fx.app.view().table.rows[0].cells[4], text("File"));
        assert_eq!(
            usable(&fx),
            [
                "home",
                "scan-folder",
                "put-all-on-list",
                "open-list",
                "refresh"
            ],
            "nothing is left to confirm"
        );
    }

    #[test]
    fn files_that_are_gone_are_reported_after_a_comparison() {
        let mut fx = Fixture::new();
        fx.app.apply(AppAction::Command(Command::Quick));
        fx.scan();
        std::fs::remove_file(fx.tmp.path().join("tree/b.txt")).unwrap();
        fx.app.apply(AppAction::Open(Page::Reference));
        fx.app.apply(AppAction::Command(Command::FindCopies));
        let effects = fx.settle();
        assert!(
            matches!(&effects[..], [AppEffect::Alert { text, .. }] if text.contains("1 file gone")),
            "{effects:?}"
        );
    }

    // Reading a whole NAS takes days: the app never starts that without asking.
    #[cfg(windows)]
    #[test]
    fn a_full_scan_of_a_network_share_is_asked_about() {
        let mut fx = Fixture::new();
        let share = PathBuf::from(r"\\no-such-server.invalid\share");
        let ask = fx.app.apply(AppAction::FolderPicked(Some(share.clone())));
        let [AppEffect::Ask {
            choices,
            default: 0,
            ..
        }] = &ask[..]
        else {
            panic!("{ask:?}");
        };
        assert_eq!(choices[0], "Quick scan");
        assert!(!fx.app.working(), "nothing starts before the answer");
        assert!(fx.app.apply(AppAction::Answer(Some(2))).is_empty());
        assert!(!fx.app.working());
        assert!(
            fx.app.apply(AppAction::Answer(Some(0))).is_empty(),
            "it was answered"
        );
        assert!(!platform::is_network(fx.tmp.path()));
    }

    #[test]
    fn a_click_on_a_title_sorts_and_the_selection_follows_its_row() {
        let mut fx = Fixture::new();
        fx.scan();
        fx.scan();
        fx.app.apply(AppAction::Open(Page::Scans));
        fx.app.apply(AppAction::Select(Some(0)));
        assert_eq!(fx.app.view().table.rows[0].key, "2", "newest first");
        fx.app.apply(AppAction::Sort(0));
        assert!(fx.app.view().sort.unwrap().descending);
        fx.app.apply(AppAction::Sort(0));
        let view = fx.app.view();
        assert_eq!(view.table.rows[0].key, "1");
        assert_eq!(view.selected, Some(1));
        assert!(fx.enabled(Command::ScanAgain));
        assert!(!fx.enabled(Command::ShowProblems), "it had none");
        fx.app.apply(AppAction::Command(Command::ScanAgain));
        assert!(fx.settle().is_empty());
        assert_eq!(fx.app.view().table.rows.len(), 3);
    }

    #[test]
    fn a_folder_that_is_not_there_is_an_alert() {
        let mut fx = Fixture::new();
        let nope = fx.tmp.path().join("nope");
        fx.app.apply(AppAction::FolderPicked(Some(nope)));
        assert!(matches!(fx.settle()[..], [AppEffect::Alert { .. }]));
    }

    #[test]
    fn closing_during_a_scan_asks_then_stops_it_and_quits() {
        let mut fx = Fixture::new();
        assert_eq!(fx.app.apply(AppAction::Close), [AppEffect::Quit]);
        let big = std::fs::File::create(fx.tmp.path().join("tree/big.bin")).unwrap();
        big.set_len(256 << 20).unwrap();
        let tree = fx.tmp.path().join("tree");
        fx.app.apply(AppAction::FolderPicked(Some(tree)));
        assert!(!fx.enabled(Command::FullSpeed), "not while it runs");
        let ask = fx.app.apply(AppAction::Close);
        assert!(matches!(ask[..], [AppEffect::Ask { default: 1, .. }]));
        assert!(fx.app.apply(AppAction::Answer(None)).is_empty());
        assert!(fx.app.working());
        fx.app.apply(AppAction::Close);
        fx.app.apply(AppAction::Answer(Some(0)));
        assert_eq!(fx.settle(), [AppEffect::Quit]);
    }

    #[test]
    fn every_key_names_a_command_and_ids_are_unique() {
        let mut ids: Vec<_> = KEYS.iter().map(|(_, c)| c.id()).collect();
        ids.dedup();
        assert!(ids.iter().all(|id| !id.is_empty()));
        for (i, (key, _)) in KEYS.iter().enumerate() {
            assert!(KEYS[i + 1..].iter().all(|(k, _)| k != key), "{key:?} twice");
        }
    }
}
