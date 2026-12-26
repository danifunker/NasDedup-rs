//! The app's everyday face: a short setup, then one screen that says where else the files of this
//! computer are. The pages of `app` are behind its Advanced button.
//!
//! A shell draws a [`Screen`] from top to bottom without knowing which one it is, and reports a
//! press by its place. What was chosen is in `app.json` beside the database.

use std::path::{Path, PathBuf};

use nasdedup_core::platform;
use serde::{Deserialize, Serialize};

use super::cleaning::Prefixes;
use super::{counted, native, AppController, AppEffect, Listing, Page, Question};
use crate::access;
use crate::background;
use crate::found::{Level, Which};
use crate::link::LinkAction;
use crate::table::format_size;
use crate::{
    local_time_at, paths, Also, Group, Kept, PathNaming, PathStyle, SyncMarks, Tally, Whereabouts,
};

const DAY: i64 = 24 * 60 * 60;

/// How often a hub that is still comparing is asked again.
const PATIENCE: u32 = 200;

/// One screen, whichever it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Screen {
    pub title: String,
    pub about: String,
    /// Shown large, such as the number to compare.
    pub big: Option<String>,
    pub lines: Vec<Line>,
    /// The view's table is part of it.
    pub table: bool,
    /// Below everything; at most one is what most people want next.
    pub buttons: Vec<Press>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub title: String,
    pub detail: String,
    /// On the right, such as a size.
    pub amount: String,
    pub control: Control,
    pub act: Option<Act>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    Nothing,
    Button(&'static str),
    /// A tick box with the line's title.
    Tick(bool),
    /// One of several, with the line's title.
    Choice(bool),
    /// A line of text, and what is in it.
    Field(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    pub label: &'static str,
    pub enabled: bool,
    pub primary: bool,
    pub act: Act,
}

/// What a press does. The web pages make addresses of those they have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    WantHub(bool),
    Connect,
    GiveUp,
    OpenPage,
    Folder(usize),
    AddFolder,
    /// Pick a folder to leave out.
    LeaveOut,
    /// Leave one of those out no more.
    TakeBack(usize),
    ChooseFolders,
    Start,
    CheckNow,
    Stop,
    /// A computer's ID, and which of its files.
    Review(String, Group),
    /// Every folder again, not only one.
    AllFolders,
    /// One of the detailed pages.
    See(Page),
    CompareFully,
    /// Which of two copies stays, or that both do.
    WhichStays,
    /// The files as folders, one by one, or by type.
    Show(Level),
    /// Which list of what is not shown to use, or to change.
    LeaveOuts,
    /// Put what was typed on that list.
    AddPattern,
    /// Take a line off it, by its place.
    DropPattern(usize),
    RenameOuts,
    /// Store the name that was typed.
    NameOuts,
    RemoveOuts,
    /// Back to the files.
    ToFiles,
    /// Want one of the things kept twice no more.
    Unkeep(usize),
    KeptScreen,
    Lists,
    /// A cleanup list, or the one files are picked for now.
    OpenList(Option<i64>),
    NewList,
    CreateScript,
    /// Where a script will run, by its place among all.
    Runner(usize),
    /// Say what a folder is called there.
    Prefix(usize),
    KeepPrefix(usize),
    ForGood,
    WriteScript,
    TakeOff,
    DeleteList,
    /// Find every copy of something.
    Search,
    /// The detailed pages, about every computer.
    Everywhere,
    SearchNow,
    SearchInside,
    FullCheck,
    /// What is on two computers and not on the hub.
    Between,
    Computers,
    AskForHub,
    LeaveHub,
    CheckOnOpen,
    Background,
    Thorough,
    FullSpeed,
    /// Let the program read what the system keeps closed.
    AllowAccess,
    Settings,
    Advanced,
    Home,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Hub,
    LetIn,
    Folders,
    Home,
    Review(Group),
    /// What a list leaves out of them.
    Outs(Group),
    /// The name of such a list.
    OutsName(Group),
    Settings,
    Lists,
    /// The files on one cleanup list.
    List,
    Script,
    Prefix(usize),
    Search,
    Kept,
}

/// What the user chose.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Choices {
    /// The setup was finished once.
    done: bool,
    folders: Vec<PathBuf>,
    /// Not looked at, though it is in one of those.
    left_out: Vec<PathBuf>,
    /// Folders in which a scan found the mark of a sync program, and whose it is.
    synced: Vec<(PathBuf, String)>,
    /// Read files in full, instead of a little of those that may be copies.
    thorough: bool,
    full_speed: bool,
    on_open: bool,
    last_check: Option<i64>,
    /// Where the last script was to run.
    runner: String,
    prefixes: Prefixes,
    for_good: bool,
    /// A program of ours checks every day, at this time; [`crate::background`] reads both.
    background: bool,
    background_at: Option<String>,
    /// The user wanted to check without the right to read everything, and is not asked again.
    without_access: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Choices {
            done: false,
            folders: Vec::new(),
            left_out: Vec::new(),
            synced: Vec::new(),
            thorough: false,
            full_speed: false,
            on_open: true,
            last_check: None,
            runner: String::new(),
            prefixes: Prefixes::new(),
            for_good: false,
            background: false,
            background_at: None,
            without_access: false,
        }
    }
}

pub(super) struct Offer {
    path: PathBuf,
    title: String,
    detail: String,
    ticked: bool,
    /// It cannot be chosen.
    closed: bool,
}

pub(super) struct Home {
    pub(super) step: Step,
    pub(super) advanced: bool,
    choices: Choices,
    want_hub: bool,
    address: String,
    pub(super) offers: Vec<Offer>,
    /// Synced folders, which are left out whether the user wants it or not.
    pub(super) clouds: Vec<(PathBuf, String)>,
    /// The folder that is being picked is one to leave out.
    leaving_out: bool,
    /// Folders this check has still to scan; `None` when none runs.
    left: Option<Vec<PathBuf>>,
    /// And reads everything in full.
    full: bool,
    /// A check is due since the last one is a day old.
    due: bool,
    /// The user stopped waiting for the hub, so its end is no news.
    pub(super) gave_up: bool,
    /// The hub is asked again in a while, and how often that was done.
    pub(super) soon: bool,
    asked: u32,
    /// The system keeps some of the chosen folders closed.
    pub(super) closed: bool,
}

fn file(db: &Path) -> PathBuf {
    db.with_file_name("app.json")
}

fn now() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

impl Home {
    pub(super) fn new(db: &Path, viewer: bool) -> Self {
        // The app's own file, not one of the user's.
        #[allow(clippy::disallowed_methods)]
        let kept = std::fs::read(file(db)).ok().filter(|_| !viewer);
        let kept = kept.and_then(|t| serde_json::from_slice::<Choices>(&t).ok());
        let choices = kept.unwrap_or_default();
        let old = choices.last_check.is_none_or(|at| now() - at > DAY);
        Home {
            closed: !viewer && access::is_missing(&choices.folders),
            step: if choices.done { Step::Home } else { Step::Hub },
            advanced: viewer,
            due: choices.done && choices.on_open && old,
            choices,
            want_hub: true,
            address: String::new(),
            offers: Vec::new(),
            clouds: Vec::new(),
            leaving_out: false,
            left: None,
            full: false,
            gave_up: false,
            soon: false,
            asked: 0,
        }
    }

    pub(super) fn at_full_speed(&self) -> bool {
        self.choices.full_speed
    }

    pub(super) fn script_choices(&self) -> (&str, &Prefixes) {
        (&self.choices.runner, &self.choices.prefixes)
    }

    pub(super) fn set_runner(&mut self, id: String) {
        self.choices.runner = id;
    }

    pub(super) fn set_prefix(&mut self, runner: &str, root: &str, to: String) {
        let all = self.choices.prefixes.entry(runner.to_string()).or_default();
        match to.is_empty() {
            true => all.remove(root),
            false => all.insert(root.to_string(), to),
        };
    }

    pub(super) fn for_good(&self) -> bool {
        self.choices.for_good
    }

    pub(super) fn checking(&self) -> bool {
        self.left.is_some()
    }
}

pub(super) fn line(title: impl Into<String>, detail: impl Into<String>) -> Line {
    Line {
        title: title.into(),
        detail: detail.into(),
        amount: String::new(),
        control: Control::Nothing,
        act: None,
    }
}

impl Line {
    pub(super) fn with(self, control: Control, act: Act) -> Self {
        Line {
            control,
            act: Some(act),
            ..self
        }
    }

    fn size(self, tally: &Tally) -> Self {
        Line {
            amount: format_size(tally.bytes),
            ..self
        }
    }
}

pub(super) fn press(label: &'static str, act: Act) -> Press {
    Press {
        label,
        enabled: true,
        primary: false,
        act,
    }
}

pub(super) fn first(label: &'static str, act: Act) -> Press {
    Press {
        primary: true,
        ..press(label, act)
    }
}

/// How many files, and how much of it is not certain.
fn detail(what: &str, tally: &Tally) -> String {
    let mut out = format!("{what}{}", counted(tally.files, "file"));
    if tally.alike_bytes == tally.bytes && tally.bytes > 0 {
        out.push_str(". They look the same, and were not read in full");
    } else if tally.alike_bytes > 0 {
        let alike = format_size(tally.alike_bytes);
        out.push_str(&format!(". {alike} of it only looks the same"));
    }
    out
}

/// A group on the computer it is about: its name, and what it means.
pub(super) fn group_words(group: Group) -> (&'static str, &'static str) {
    match group {
        Group::OnHub => (
            "Already on your NAS",
            "These files are on this computer and on your NAS. The ones here may not be needed.",
        ),
        Group::Twice => (
            "More than once on this computer",
            "Extra copies on the same drive. One of each is not listed: it is the one that would stay.",
        ),
        Group::OtherDrive => (
            "On two drives of this computer",
            "Each drive has one. One of them may be your backup, so look before you decide.",
        ),
        Group::Elsewhere => (
            "On another computer, but not on your NAS",
            "You may want to put one copy on the NAS.",
        ),
        Group::Only => (
            "Only on this computer",
            "No other copy was found, so these may not be backed up.",
        ),
    }
}

/// The same for the hub's own files.
fn hub_words(group: Group) -> (&'static str, &'static str) {
    match group {
        Group::Twice => ("More than once on the NAS", group_words(group).1),
        Group::OtherDrive => ("On two volumes of the NAS", group_words(group).1),
        Group::Elsewhere => ("On the NAS and on a computer", ""),
        Group::Only => ("Only on the NAS", "No other copy was found."),
        Group::OnHub => ("On the NAS", ""),
    }
}

impl AppController {
    // --- drawing ----------------------------------------------------------

    /// The screen to show, unless the user is at the detailed pages.
    pub(super) fn screen(&self) -> Option<Screen> {
        if self.home.advanced {
            return None;
        }
        Some(match self.home.step {
            Step::Hub => self.hub_screen(),
            Step::LetIn => self.let_in_screen(),
            Step::Folders => self.folders_screen(),
            Step::Home => self.home_screen(),
            Step::Review(group) => self.review_screen(group),
            Step::Outs(_) => self.outs_screen(),
            Step::OutsName(_) => self.outs_name_screen(),
            Step::Settings => self.settings_screen(),
            Step::Lists => self.lists_screen(),
            Step::List => self.list_screen(),
            Step::Script => self.script_screen(),
            Step::Search => self.search_screen(),
            Step::Prefix(at) => self.prefix_screen(at),
            Step::Kept => self.kept_screen(),
        })
    }

    fn hub_screen(&self) -> Screen {
        let yes = self.home.want_hub;
        let mut lines =
            vec![line("Yes, connect to it", "").with(Control::Choice(yes), Act::WantHub(true))];
        if yes {
            let field = Control::Field(self.home.address.clone());
            lines.push(Line {
                control: field,
                ..line(
                    "Its name or address",
                    "Such as nas.local. Add :PORT if it is not 8425.",
                )
            });
        }
        lines.push(
            line("No, only check this computer", "You can connect later.")
                .with(Control::Choice(!yes), Act::WantHub(false)),
        );
        let mut next = first("Continue", Act::Connect);
        next.enabled = !self.working();
        let mut buttons = vec![next];
        if self.home.choices.done {
            buttons.push(press("Back", Act::Settings));
        }
        Screen {
            title: "Do you have a NAS with NasDedup on it?".into(),
            about: "It compares this computer with your NAS and your other computers.".into(),
            lines,
            buttons,
            ..Screen::default()
        }
    }

    fn let_in_screen(&self) -> Screen {
        let page = self.link.approval().map(|a| a.page.clone());
        Screen {
            title: "Approve this computer on your NAS".into(),
            about: "Open the page, sign in, and press Approve if it shows this number.".into(),
            big: self.link.approval().map(|a| a.number.clone()),
            lines: vec![line(
                page.unwrap_or_default(),
                "This computer waits up to 15 minutes.",
            )],
            buttons: vec![
                first("Open the page", Act::OpenPage),
                press("Cancel", Act::GiveUp),
            ],
            ..Screen::default()
        }
    }

    fn folders_screen(&self) -> Screen {
        let offers = self.home.offers.iter().enumerate();
        let lines = offers.map(|(i, o)| match o.closed {
            true => line(o.title.clone(), o.detail.clone()),
            false => line(o.title.clone(), o.detail.clone())
                .with(Control::Tick(o.ticked), Act::Folder(i)),
        });
        let mut lines: Vec<Line> = lines.collect();
        for (i, path) in self.home.choices.left_out.iter().enumerate() {
            let one = line(
                path.display().to_string(),
                "Left out, because you chose so.",
            );
            lines.push(one.with(Control::Button("Remove"), Act::TakeBack(i)));
        }
        for (path, whose) in &self.home.clouds {
            let why = format!("Left out, because {whose} syncs it.");
            lines.push(line(path.display().to_string(), why));
        }
        let mut start = first("Start", Act::Start);
        start.enabled = !self.working() && self.home.offers.iter().any(|o| o.ticked);
        let mut buttons = vec![
            start,
            press("Add a folder...", Act::AddFolder),
            press("Leave out a folder...", Act::LeaveOut),
        ];
        if self.home.choices.done {
            buttons.push(press("Back", Act::Settings));
        }
        Screen {
            title: "What should it check?".into(),
            about: "Files are only read, never changed.".into(),
            lines,
            buttons,
            ..Screen::default()
        }
    }

    fn home_screen(&self) -> Screen {
        let known = self.data.known.of(&self.data.known.own);
        let none = Whereabouts::default();
        let own = known.unwrap_or(&none);
        let of = |g| own.part(g).tally;
        let could = of(Group::OnHub).bytes + of(Group::Twice).bytes;
        let checked = self.home.choices.last_check;
        let working = self.working();
        let title = match (checked.is_some() && known.is_some(), could) {
            _ if working && self.home.checking() => "Checking this computer".to_string(),
            (false, _) => "This computer was not checked yet".to_string(),
            (true, 0) => "No extra copies were found on this computer".to_string(),
            (true, could) => {
                format!(
                    "Up to {} on this computer could be freed",
                    format_size(could)
                )
            }
        };
        let mut about = match checked {
            Some(at) => format!("Last checked {}.", local_time_at(at)),
            None => "Press Check now to begin.".to_string(),
        };
        if self.home.soon {
            about.push_str(" Your NAS is still comparing. This updates by itself.");
        } else if self.home.choices.on_open && checked.is_some() {
            about.push_str(" Checks again when you open this app, once a day.");
        }
        let mut lines = Vec::new();
        if self.home.closed {
            let text = "macOS keeps some folders closed. Turn on NasDedup under Full Disk Access.";
            lines.push(
                line("Not everything can be read", text)
                    .with(Control::Button("Allow..."), Act::AllowAccess),
            );
        }
        if checked.is_some() && known.is_some() {
            for group in Group::ALL {
                let tally = of(group);
                if group == Group::OnHub && self.hub.is_none() && tally.files == 0 {
                    lines.push(
                        line(
                            "Already on your NAS?",
                            "Connect to find out which of these files are there too.",
                        )
                        .with(Control::Button("Connect"), Act::AskForHub),
                    );
                    continue;
                }
                let always = matches!(group, Group::OnHub | Group::Twice);
                if tally.files == 0 && !always {
                    continue;
                }
                let one = line(group_words(group).0, detail("", &tally)).size(&tally);
                lines.push(match tally.files {
                    0 => one,
                    _ => one.with(
                        Control::Button("Review"),
                        Act::Review(own.machine_id.clone(), group),
                    ),
                });
            }
            if own.not_known.files > 0 {
                let files = detail("Same size as another file: ", &own.not_known);
                lines.push(line("Not compared yet", files).size(&own.not_known));
            }
        }
        let picked: u64 = self.review.lists.iter().map(|l| l.files).sum();
        if picked > 0 {
            let bytes = self.review.lists.iter().map(|l| l.bytes).sum();
            let mut one = line("Cleanup lists", counted(picked, "file"));
            one.amount = format_size(bytes);
            lines.push(one.with(Control::Button("Open"), Act::Lists));
        }
        self.kinds(&mut lines);
        if self.has_copy() {
            let about = "Duplicates, versions and more of your NAS and every computer";
            lines.push(
                line("All your computers", about).with(Control::Button("Look"), Act::Everywhere),
            );
        }
        let mut main = match working {
            true => vec![press("Stop", Act::Stop)],
            false => vec![
                first("Check now", Act::CheckNow),
                press("Full check...", Act::FullCheck),
            ],
        };
        main.push(press("Search", Act::Search));
        main.push(press("Settings", Act::Settings));
        main.push(press("Advanced", Act::Advanced));
        Screen {
            title,
            about,
            lines,
            buttons: main,
            ..Screen::default()
        }
    }

    /// What was found among songs, videos, pictures and documents, each with the page about it.
    fn kinds(&self, lines: &mut Vec<Line>) {
        let (songs, documents, junk) = (&self.data.songs, &self.data.documents, &self.data.junk);
        let mut look = |title: &str, detail: String, bytes: Option<u64>, page| {
            let mut one = line(title, detail);
            one.amount = bytes.map(format_size).unwrap_or_default();
            lines.push(one.with(Control::Button("Look"), Act::See(page)));
        };
        let damaged = &self.data.damaged;
        if !damaged.is_empty() {
            let detail = counted(damaged.len() as u64, "file");
            look("Damaged on the disk", detail, None, Page::Damaged);
        }
        if songs.songs > 0 {
            let detail = counted(songs.songs, "song");
            look(
                "The same song in several versions",
                detail,
                Some(songs.extra_bytes),
                Page::Songs,
            );
        }
        let videos = &self.data.videos;
        if videos.films > 0 {
            let detail = match videos.films {
                1 => "1 film or episode".to_string(),
                n => format!("{n} films or episodes"),
            };
            look(
                "The same video in several files",
                detail,
                Some(videos.extra_bytes),
                Page::Videos,
            );
        }
        let photos = &self.data.photos;
        if photos.pictures > 0 {
            look(
                "The same picture in several files",
                counted(photos.pictures, "picture"),
                Some(photos.extra_bytes),
                Page::Photos,
            );
        }
        if documents.families > 0 {
            let detail = format!(
                "{} in {}",
                documents.alike,
                counted(documents.families, "group")
            );
            look("Similar documents", detail, None, Page::Documents);
        }
        if junk.bytes() > 0 {
            let detail = "Build output, caches, logs and the like".to_string();
            look("Potential cleanup", detail, Some(junk.bytes()), Page::Junk);
        }
    }

    /// What the user wants in both places, each with a way to change that.
    fn kept_screen(&self) -> Screen {
        let lines = self.review.kept.iter().enumerate().map(|(i, k)| {
            let (title, detail) = match k {
                Kept::File { volume_id, path } => (self.whole(volume_id, path), "This file"),
                Kept::Folder { volume_id, path } => {
                    (self.whole(volume_id, path), "Everything in this folder")
                }
                Kept::Type(end) => (format!(".{end}"), "All files with this ending"),
            };
            line(title, detail).with(Control::Button("Remove"), Act::Unkeep(i))
        });
        Screen {
            title: "Kept in both places".into(),
            about: "These are meant to be there twice, so they are not listed as extra copies."
                .into(),
            lines: lines.collect(),
            buttons: vec![first("Back", Act::Settings)],
            ..Screen::default()
        }
    }

    fn settings_screen(&self) -> Screen {
        let c = &self.home.choices;
        let idle = !self.working();
        let hub = match &self.hub {
            Some(address) => line("Your NAS", format!("Connected to {address}"))
                .with(Control::Button("Disconnect"), Act::LeaveHub),
            None => {
                line("Your NAS", "Not connected").with(Control::Button("Connect"), Act::AskForHub)
            }
        };
        let names = |all: &[PathBuf]| {
            let all: Vec<String> = all.iter().map(|f| f.display().to_string()).collect();
            all.join("; ")
        };
        let mut folders = names(&c.folders);
        if !c.left_out.is_empty() {
            folders.push_str(&format!(". Not {}", names(&c.left_out)));
        }
        let mut lines = vec![
            hub,
            line("What it checks", folders).with(Control::Button("Change"), Act::ChooseFolders),
            line(
                "Kept in both places",
                match self.review.kept.len() {
                    0 => "Nothing yet".to_string(),
                    n => counted(n as u64, "choice"),
                },
            )
            .with(Control::Button("Change"), Act::KeptScreen),
            line("Check again when I open this app, once a day", "")
                .with(Control::Tick(c.on_open), Act::CheckOnOpen),
            line(
                "Check every day in the background",
                "Also when this app is closed, while you are signed in.",
            )
            .with(Control::Tick(c.background), Act::Background),
            line(
                "Read files in full, to be certain they are the same",
                "Takes much longer.",
            )
            .with(Control::Tick(c.thorough), Act::Thorough),
            line(
                "Work at full speed",
                "Other programs may become slower meanwhile.",
            )
            .with(Control::Tick(c.full_speed), Act::FullSpeed),
        ];
        if !idle {
            // What runs now goes on as it began.
            lines.truncate(3);
            for l in &mut lines {
                (l.control, l.act) = (Control::Nothing, None);
            }
        }
        Screen {
            title: "Settings".into(),
            lines,
            buttons: vec![first("Back", Act::Home), press("Advanced", Act::Advanced)],
            ..Screen::default()
        }
    }

    /// What the hub's first page says of the hub and all computers.
    pub fn hub_overview(&self) -> Vec<Line> {
        let all = &self.data.known;
        let Some(own) = all.of(&all.own) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for group in [Group::Twice, Group::OtherDrive] {
            let tally = own.part(group).tally;
            if tally.files == 0 && group != Group::Twice {
                continue;
            }
            let one = line(hub_words(group).0, detail("", &tally)).size(&tally);
            let act = Act::Review(own.machine_id.clone(), group);
            lines.push(match tally.files {
                0 => one,
                _ => one.with(Control::Button("Review"), act),
            });
        }
        let others = || all.computers.iter().filter(|c| c.machine_id != all.own);
        for c in others() {
            let tally = c.part(Group::OnHub).tally;
            let title = format!("On the NAS and on {}", c.hostname);
            let one = line(title, detail("", &tally)).size(&tally);
            let act = Act::Review(c.machine_id.clone(), Group::OnHub);
            lines.push(match tally.files {
                0 => one,
                _ => one.with(Control::Button("Review"), act),
            });
        }
        if all.between.files > 0 {
            let title = "On two computers, but not on the NAS";
            let one = line(title, detail("", &all.between)).size(&all.between);
            lines.push(one.with(Control::Button("Review"), Act::Between));
        }
        self.kinds(&mut lines);
        let computers = match others().count() {
            0 => "None is connected yet".to_string(),
            n => format!("{} connected", counted(n as u64, "computer")),
        };
        let label = if others().next().is_none() {
            "Add"
        } else {
            "Manage"
        };
        lines.push(line("Your computers", computers).with(Control::Button(label), Act::Computers));
        if own.not_known.files > 0 {
            let files = detail("Same size as another file: ", &own.not_known);
            lines.push(line("Not compared yet", files).size(&own.not_known));
        }
        lines
    }

    /// One group of a computer, for the hub's pages: its name, what it means, and when it was worked
    /// out. Without a computer, what is on two of them and not on the hub.
    pub fn hub_review(&self, which: &Which) -> Option<(String, String, i64)> {
        let all = &self.data.known;
        let Some(computer) = &which.machine else {
            let about = "Each of these is on two computers or more, and not on the NAS.";
            let title = "On two computers, but not on the NAS";
            return Some((title.into(), about.into(), all.of(&all.own)?.made_at));
        };
        let c = all.of(computer)?;
        let (title, about) = if c.machine_id == all.own {
            let (title, about) = hub_words(which.group);
            (title.to_string(), about.to_string())
        } else {
            let about = "These files are on that computer and on the NAS.";
            (format!("On the NAS and on {}", c.hostname), about.into())
        };
        Some((title, about, c.made_at))
    }

    /// The ways to write a folder, the second as its own computer does and without its name.
    pub fn ways(&self, folder: &Also) -> [String; 2] {
        let v = self.volume(&folder.volume_id);
        let own = paths::on_nas(v, &folder.path)
            .or_else(|| v.and_then(|v| paths::elsewhere(v, &folder.path)))
            .or_else(|| {
                let mount = folder.mount_point.as_deref()?;
                paths::whole(mount, folder.filesystem.as_deref(), &folder.path)
            });
        let own = own.unwrap_or_else(|| format!("/{}", folder.path));
        [self.shown_at(folder), own]
    }

    /// A folder or file as the user knows it.
    pub fn shown_at(&self, folder: &Also) -> String {
        self.also(folder)
    }

    /// A path with its drive in front, where that is known.
    pub(super) fn whole(&self, volume: &str, path: &str) -> String {
        let v = self.volume(volume).filter(|v| v.computer.is_none());
        v.and_then(|v| paths::elsewhere(v, path))
            .unwrap_or_else(|| self.place(volume, path))
    }

    /// Where another copy is, as somebody at this computer would open it.
    pub(super) fn also(&self, a: &Also) -> String {
        if a.computer.is_none() || self.volume(&a.volume_id).is_some() {
            return self.whole(&a.volume_id, &a.path);
        }
        let host = self.hub.as_deref().unwrap_or_default();
        let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
        let naming = PathNaming {
            style: match cfg!(windows) {
                true => PathStyle::Windows,
                false => PathStyle::Smb,
            },
            server: host.to_string(),
        };
        if let Some(path) = paths::named(&naming, None, &a.path) {
            return path;
        }
        let whole = a.mount_point.as_deref();
        let whole = whole.and_then(|m| paths::whole(m, a.filesystem.as_deref(), &a.path));
        let whole = whole.unwrap_or_else(|| a.path.clone());
        format!("{whole} on {}", a.computer.as_deref().unwrap_or_default())
    }

    // --- doing ------------------------------------------------------------

    pub(super) fn save(&mut self) -> Vec<AppEffect> {
        // It may have been turned on or off from the command line meanwhile.
        self.home.choices.background = background::is_on(&self.db);
        let kept = serde_json::to_vec_pretty(&self.home.choices).map_err(std::io::Error::from);
        let kept = kept.and_then(|t| nasdedup_link::write_private(&file(&self.db), &t));
        match kept {
            Ok(()) => Vec::new(),
            Err(e) => vec![AppEffect::Alert {
                title: "Your choices could not be stored".into(),
                text: e.to_string(),
            }],
        }
    }

    pub(super) fn typed(&mut self, address: String) {
        self.home.address = address;
    }

    /// Something on the screen was pressed.
    pub(super) fn press(&mut self, act: Act) -> Vec<AppEffect> {
        let mut out = Vec::new();
        match act {
            Act::WantHub(yes) => self.home.want_hub = yes,
            Act::Connect if !self.home.want_hub => self.ask_for_folders(),
            Act::Connect if self.home.address.trim().is_empty() => out.push(AppEffect::Alert {
                title: "What is your NAS called?".into(),
                text: "Enter its name or address, such as nas.local.".into(),
            }),
            Act::Connect => {
                self.home.gave_up = false;
                let address = self.home.address.clone();
                out.extend(self.talk(LinkAction::Pair { address }));
            }
            Act::GiveUp => {
                self.home.gave_up = true;
                self.stop();
                self.home.step = Step::Hub;
            }
            Act::OpenPage => {
                out.extend(
                    self.link
                        .approval()
                        .map(|a| AppEffect::OpenPage(a.page.clone())),
                );
            }
            Act::Folder(i) => {
                if let Some(o) = self.home.offers.get_mut(i) {
                    o.ticked = !o.ticked;
                    if o.ticked {
                        // The last word counts.
                        let path = o.path.clone();
                        let left_out = &mut self.home.choices.left_out;
                        left_out.retain(|l| !path.starts_with(l));
                    }
                }
            }
            Act::AddFolder => {
                self.home.leaving_out = false;
                out.push(AppEffect::PickFolder {
                    title: "Choose a folder to check",
                });
            }
            Act::LeaveOut => {
                self.home.leaving_out = true;
                out.push(AppEffect::PickFolder {
                    title: "Choose a folder to leave out",
                });
            }
            Act::TakeBack(i) => {
                if i < self.home.choices.left_out.len() {
                    self.home.choices.left_out.remove(i);
                    out.extend(self.save());
                }
            }
            Act::ChooseFolders => self.ask_for_folders(),
            Act::Start => {
                self.home.choices.folders = chosen(&self.home.offers);
                self.home.choices.done = true;
                self.home.step = Step::Home;
                out.extend(self.save());
                out.extend(self.check_or_ask());
            }
            Act::CheckNow => out.extend(self.check_or_ask()),
            Act::AllowAccess => out.push(AppEffect::AllowAccess),
            Act::FullCheck => {
                let text = "Every new or changed file is read from beginning to end, and archives \
                            are opened. That makes every comparison certain, and can take hours. Your \
                            NAS reads its copies too. You can stop at any time: what was read is kept.";
                let choices = vec!["Start", "Cancel"];
                let title = "Read everything in full?";
                out.extend(self.ask_user(Question::FullCheck, title, text.into(), choices, 1));
            }
            Act::AllFolders => self.all_folders(),
            Act::CompareFully => out.extend(self.compare_fully(false)),
            Act::WhichStays => out.extend(self.which_stays()),
            Act::Show(level) => self.show_level(level),
            Act::LeaveOuts => out.extend(self.choose_outs()),
            Act::AddPattern => self.add_typed(),
            Act::DropPattern(at) => self.drop_pattern(at),
            Act::RenameOuts => self.rename_outs(),
            Act::NameOuts => self.name_outs(),
            Act::RemoveOuts => self.remove_outs(),
            Act::ToFiles => self.back_to_files(),
            Act::Unkeep(which) => self.unkeep(which),
            Act::KeptScreen => self.home.step = Step::Kept,
            Act::Lists => {
                self.store_name();
                self.open_lists();
            }
            Act::OpenList(which) => self.open_list(which),
            Act::NewList => self.new_list(),
            Act::CreateScript => {
                self.store_name();
                self.home.step = Step::Script;
            }
            Act::Runner(at) => out.extend(self.choose_runner(at)),
            Act::Prefix(at) => self.open_prefix(at),
            Act::KeepPrefix(at) => out.extend(self.keep_prefix(at)),
            Act::ForGood => {
                self.home.choices.for_good = !self.home.choices.for_good;
                out.extend(self.save());
            }
            Act::WriteScript => self.write_script(),
            Act::Search => self.open_search(),
            Act::SearchNow => self.search_now(),
            Act::SearchInside => self.inside = !self.inside,
            Act::TakeOff => self.take_off(),
            Act::DeleteList => out.extend(self.delete_list()),
            Act::Stop => self.stop(),
            Act::Review(_, group) => self.open_review(group),
            Act::AskForHub => self.home.step = Step::Hub,
            Act::LeaveHub => {
                let hub = self.hub.clone().unwrap_or_default();
                let text = format!(
                    "This computer sends nothing to {hub} any more. What it sent stays there until \
                     it is cleared on the Computers page there."
                );
                let choices = vec!["Disconnect", "Cancel"];
                let title = "Disconnect from your NAS?";
                out.extend(self.ask_user(Question::LeaveHub, title, text, choices, 1));
            }
            Act::CheckOnOpen => {
                self.home.choices.on_open = !self.home.choices.on_open;
                out.extend(self.save());
            }
            Act::Background => {
                let on = !self.home.choices.background;
                // What was chosen has to be there for it to read.
                out.extend(self.save());
                let done = match on {
                    true => background::turn_on(&self.db, &[], None),
                    false => background::turn_off(&self.db),
                };
                self.home.choices.background = background::is_on(&self.db);
                out.extend(done.err().map(|f| AppEffect::Alert {
                    title: "That could not be changed".into(),
                    text: f.message,
                }));
            }
            Act::Thorough => {
                self.home.choices.thorough = !self.home.choices.thorough;
                out.extend(self.save());
            }
            Act::FullSpeed => {
                self.home.choices.full_speed = !self.home.choices.full_speed;
                out.extend(self.save());
            }
            Act::Settings => self.home.step = Step::Settings,
            Act::Advanced => self.home.advanced = true,
            Act::Everywhere => {
                self.show_everywhere(true);
                self.home.advanced = true;
                self.page = Page::Duplicates;
            }
            Act::See(page) => {
                self.home.advanced = true;
                self.page = page;
            }
            Act::Home => {
                // The home screen is about this computer.
                self.show_everywhere(false);
                self.home.advanced = false;
                self.home.step = match self.home.choices.done {
                    true => Step::Home,
                    false => Step::Hub,
                };
            }
            // Those are pages of the hub.
            Act::Between | Act::Computers => {}
        }
        out.push(AppEffect::Redraw);
        out
    }

    /// The hub let this computer in, or it had one already.
    pub(super) fn let_in(&mut self) {
        if self.home.choices.done {
            self.home.step = Step::Home;
        } else {
            self.ask_for_folders();
        }
    }

    fn ask_for_folders(&mut self) {
        self.home.offers = offers(&self.home.choices);
        self.home.clouds = clouds(&self.home.choices);
        self.home.step = Step::Folders;
    }

    /// A folder picked on the setup's screen, to check or to leave out.
    pub(super) fn folder_picked(&mut self, path: PathBuf) -> Vec<AppEffect> {
        if !std::mem::take(&mut self.home.leaving_out) {
            return self.folder_added(path);
        }
        if path.parent().is_none() {
            return vec![AppEffect::Alert {
                title: "That is a whole drive".into(),
                text: "Choose a folder on it, or do not tick the drive.".into(),
            }];
        }
        for o in &mut self.home.offers {
            o.ticked &= !o.path.starts_with(&path);
        }
        let left_out = &mut self.home.choices.left_out;
        if !left_out.iter().any(|l| path.starts_with(l)) {
            left_out.retain(|l| !l.starts_with(&path));
            left_out.push(path);
        }
        let mut out = self.save();
        out.push(AppEffect::Redraw);
        out
    }

    /// A scan came by these. They are listed with those the system knows of.
    pub(super) fn found_synced(&mut self, roots: &[crate::SyncRoot]) {
        let known = platform::sync_roots();
        for r in roots {
            let path = PathBuf::from(native(&r.path));
            let new = !known.iter().any(|k| platform::is_within(&k.path, &r.path))
                && !self.home.choices.synced.iter().any(|(p, _)| *p == path);
            if new {
                self.home.choices.synced.push((path, r.provider.clone()));
            }
        }
    }

    fn folder_added(&mut self, path: PathBuf) -> Vec<AppEffect> {
        if let Some(cloud) = cloud_of(&path) {
            return vec![AppEffect::Alert {
                title: format!("This folder is kept in {cloud}"),
                text: "Such folders are left out for now: some of their files are only online, \
                       and reading them would download them."
                    .into(),
            }];
        }
        // The last word counts.
        let left_out = &mut self.home.choices.left_out;
        left_out.retain(|l| !path.starts_with(l));
        match self.home.offers.iter_mut().find(|o| o.path == path) {
            Some(o) => o.ticked = !o.closed,
            None => self.home.offers.push(Offer {
                title: path.display().to_string(),
                path,
                detail: String::new(),
                ticked: true,
                closed: false,
            }),
        }
        vec![AppEffect::Redraw]
    }

    fn check_or_ask(&mut self) -> Vec<AppEffect> {
        self.home.closed = access::is_missing(&self.home.choices.folders);
        self.check_if_open()
    }

    /// Check, after a question if the system would keep part of it closed.
    pub(super) fn check_if_open(&mut self) -> Vec<AppEffect> {
        if !self.home.closed || self.home.choices.without_access || self.working() {
            return self.check(false);
        }
        let text = "macOS keeps some folders closed to every program, such as Mail, the Photos \
                    library and the data of other apps. NasDedup only reads files and never \
                    changes them.\n\n\
                    In System Settings, turn on NasDedup under Privacy & Security, Full Disk \
                    Access. If it is not in the list, add it with the + button. Then open NasDedup \
                    again.\n\n\
                    Without this, those folders are left out.";
        let choices = vec!["Open System Settings", "Check anyway", "Cancel"];
        let title = "Let NasDedup read all your files?";
        self.ask_user(Question::Access, title, text.into(), choices, 0)
    }

    pub(super) fn check_without_access(&mut self) -> Vec<AppEffect> {
        self.home.choices.without_access = true;
        let mut out = self.save();
        out.extend(self.check(false));
        out
    }

    /// Look at all chosen folders again, then compare, then ask the hub.
    pub(super) fn check(&mut self, full: bool) -> Vec<AppEffect> {
        if self.working() {
            return Vec::new();
        }
        let mut folders =
            background::to_scan(&self.home.choices.folders, &self.home.choices.left_out);
        folders.reverse();
        self.home.left = Some(folders);
        self.home.full = full;
        self.home.asked = 0;
        self.next_folder()
    }

    /// The check is due, now that the app is open.
    pub(super) fn check_if_due(&mut self) -> Vec<AppEffect> {
        match std::mem::take(&mut self.home.due) {
            true => self.check(false),
            false => Vec::new(),
        }
    }

    pub(super) fn next_folder(&mut self) -> Vec<AppEffect> {
        let Some(left) = &mut self.home.left else {
            return Vec::new();
        };
        match left.pop() {
            Some(folder) => {
                let quick = !self.home.choices.thorough && !self.home.full;
                let c = &self.home.choices;
                let left_out = background::to_leave_out(&c.folders, &c.left_out);
                let full_speed = c.full_speed;
                self.scan_with(folder, quick, full_speed, left_out, SyncMarks::LeaveOut)
            }
            None => self.start_compare(self.home.full),
        }
    }

    /// Stopped by the user: what was done is kept, and it does not count as a check.
    pub(super) fn check_stopped(&mut self) {
        self.home.left = None;
    }

    pub(super) fn check_done(&mut self) -> Vec<AppEffect> {
        self.home.left = None;
        self.home.choices.last_check = Some(now());
        let mut out = self.save();
        if std::mem::take(&mut self.home.full) {
            let db = nasdedup_core::Db::open(&self.db);
            let alike = db.and_then(|db| nasdedup_core::whereabouts::alike_on_hub(&db));
            self.confirm = alike.unwrap_or_default();
        }
        out.extend(self.sync());
        out
    }

    /// The hub answered; ask again in a while if it is still at it.
    pub(super) fn hub_answered(&mut self, more_soon: bool) {
        self.home.soon = more_soon && self.home.asked < PATIENCE && !self.closing;
        if self.home.soon {
            self.home.asked += 1;
            use crate::Controller;
            // It may be reading large files, so it is asked less and less often.
            let wait = (15 * u64::from(self.home.asked)).min(300);
            self.link.apply(LinkAction::SyncSoon(wait));
        }
    }

    pub(super) fn listing(&self) -> Listing {
        match self.home.step {
            Step::Review(group) if !self.home.advanced => Listing::Review(group, self.review.level),
            Step::List if !self.home.advanced => Listing::Cleanup,
            Step::Search if !self.home.advanced => Listing::Search,
            _ => Listing::Page(self.page),
        }
    }
}

/// The cloud a folder is kept in, if any.
fn cloud_of(path: &Path) -> Option<String> {
    platform::synced_at(path).map(|root| root.provider)
}

/// The synced folders to name as left out: those that are there.
fn clouds(choices: &Choices) -> Vec<(PathBuf, String)> {
    let known = platform::sync_roots().into_iter();
    let known = known.map(|r| (PathBuf::from(native(&r.path)), r.provider));
    // One that is not synced any more is scanned again.
    let found = choices.synced.iter().cloned();
    let found = found.filter(|(p, _)| cloud_of(p).is_some());
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    for (path, whose) in known.chain(found) {
        if path.is_dir() && !out.iter().any(|(p, _)| *p == path) {
            out.push((path, whose));
        }
    }
    out
}

/// The folders people keep their files in, the whole drive, and those chosen before.
fn offers(choices: &Choices) -> Vec<Offer> {
    let usual = [
        ("Pictures", dirs::picture_dir()),
        ("Documents", dirs::document_dir()),
        ("Downloads", dirs::download_dir()),
        ("Desktop", dirs::desktop_dir()),
        ("Music", dirs::audio_dir()),
        ("Videos", dirs::video_dir()),
    ];
    let home = dirs::home_dir();
    let drive = home.as_deref().and_then(|h| h.ancestors().last());
    let mut out: Vec<Offer> = Vec::new();
    let was = |path: &Path| choices.folders.iter().any(|f| f == path);
    for (title, path) in usual {
        let Some(path) = path.filter(|p| p.is_dir()) else {
            continue;
        };
        let cloud = cloud_of(&path);
        out.push(Offer {
            title: title.into(),
            ticked: cloud.is_none() && (!choices.done || was(&path)),
            closed: cloud.is_some(),
            detail: cloud.map_or(String::new(), |c| format!("Kept in {c}, left out for now.")),
            path,
        });
    }
    if let Some(drive) = drive {
        out.push(Offer {
            title: match cfg!(windows) {
                true => format!("All of drive {}", native(&drive.display().to_string())),
                false => "Everything on this computer".into(),
            },
            detail: match cfg!(windows) {
                true => "Takes longer.".into(),
                false => "Without external and network drives. Takes longer.".into(),
            },
            ticked: was(drive),
            closed: false,
            path: drive.to_path_buf(),
        });
    }
    for path in &choices.folders {
        if !out.iter().any(|o| o.path == *path) {
            out.push(Offer {
                title: path.display().to_string(),
                detail: String::new(),
                ticked: true,
                closed: false,
                path: path.clone(),
            });
        }
    }
    out
}

/// The ticked folders without those inside another.
fn chosen(offers: &[Offer]) -> Vec<PathBuf> {
    let ticked = || offers.iter().filter(|o| o.ticked);
    let inside = |o: &Offer| ticked().any(|a| a.path != o.path && o.path.starts_with(&a.path));
    ticked()
        .filter(|o| !inside(o))
        .map(|o| o.path.clone())
        .collect()
}
