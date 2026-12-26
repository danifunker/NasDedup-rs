//! From what a page found to a cleanup list, and from a list to a script: which rows may go and
//! what stays for them, where the script is to run, and what folders are called there.

use std::collections::{BTreeMap, HashMap};

use super::home::{first, line, press, Act, Control, Line, Screen, Step};
use super::{counted, left, right, text, AppController, AppEffect, Command, Page, Question};
use crate::files::{FilesAction, Wanted};
use crate::script::places::LeftOut;
use crate::script::{Owner, Plan, Root, Runner};
use crate::table::{format_size, Cell, Row, Table};
use crate::{
    AlikePlace, Care, CleanupItem, Controller, DuplicateItem, FileCopy, Finding, ItemKind,
    JunkKind, JunkRow, Obstacle, Pick, Reason, Relation, Role, SortedRow,
};

/// One row that may go on a list.
struct Offer {
    key: String,
    what: What,
    bytes: u64,
    /// It goes along when all that is clearly not needed is put on the list.
    clear: bool,
}

enum What {
    One(Pick),
    Scattered(JunkRow),
    /// Files or folders of which another one stays.
    Copies(Vec<(ItemKind, (String, String))>),
}

/// The copies the figures count as extra: one stays on every volume.
fn extras(i: &DuplicateItem) -> Option<Offer> {
    let extra = i
        .paths
        .iter()
        .filter(|c| c.role == Role::Extra && !c.reference);
    let all: Vec<_> = extra
        .map(|c| (i.kind, (c.volume_id.clone(), c.path.clone())))
        .collect();
    (!all.is_empty()).then(|| Offer {
        key: super::copies_key(i),
        what: What::Copies(all),
        bytes: i.high,
        clear: i.confirmed,
    })
}

fn put(out: &mut Wanted, kind: ItemKind, place: (String, String)) {
    match kind {
        ItemKind::Folder => out.folders.push(place),
        ItemKind::File => out.picks.push(Pick {
            place,
            ..Pick::default()
        }),
    }
}

/// The key of a row about one file or folder.
pub(super) fn key(volume: &str, path: &str) -> String {
    format!("{volume}|{path}")
}

/// Rows for small files all over a folder have the folder in common.
pub(super) fn junk_key(j: &JunkRow) -> String {
    match j.scattered {
        true => format!("{}|{}|{}|{}", j.volume_id, j.path, j.kind.title(), j.why),
        false => key(&j.volume_id, &j.path),
    }
}

fn place(p: &AlikePlace) -> (String, String) {
    (p.volume_id.clone(), p.path.clone())
}

/// A version that may go while another stays. A film on a disc cannot go by itself.
fn version(goes: &AlikePlace, stays: &AlikePlace, clear: bool) -> Option<Offer> {
    let other = place(goes) != place(stays);
    (goes.title == 0 && other).then(|| Offer {
        key: key(&goes.volume_id, &goes.path),
        what: What::One(Pick {
            place: place(goes),
            reason: Reason::Alike,
            stays: Some(place(stays)),
            folder: false,
        }),
        bytes: goes.bytes,
        clear,
    })
}

fn sorted<F>(r: &SortedRow<F>) -> Option<Offer> {
    let as_good = matches!(
        r.finding,
        Finding::Better | Finding::AsGood | Finding::TwiceHere
    );
    let (other, _) = r.other.as_ref().filter(|_| as_good)?;
    version(&r.file, other, true)
}

fn junk(j: &JunkRow) -> Option<Offer> {
    // Those are the system's own to empty.
    if j.kind == JunkKind::Leftover {
        return None;
    }
    let what = match j.scattered {
        true => What::Scattered(j.clone()),
        false => What::One(Pick {
            place: (j.volume_id.clone(), j.path.clone()),
            reason: Reason::Junk,
            stays: None,
            folder: j.folder,
        }),
    };
    Some(Offer {
        key: junk_key(j),
        what,
        bytes: j.bytes,
        clear: j.care == Care::MadeAgain,
    })
}

fn wanted(offers: impl IntoIterator<Item = Offer>) -> (Wanted, u64) {
    let (mut out, mut bytes) = (Wanted::default(), 0);
    for o in offers {
        bytes += o.bytes;
        match o.what {
            What::One(p) => out.picks.push(p),
            What::Scattered(j) => out.scattered.push(j),
            What::Copies(all) => all.into_iter().for_each(|(k, p)| put(&mut out, k, p)),
        }
    }
    (out, bytes)
}

/// Why something may go, in a few words.
pub fn reason(i: &CleanupItem) -> &'static str {
    match i.reason {
        Reason::Same => "An identical copy stays",
        Reason::Alike => "Another version stays",
        Reason::Junk => "Not needed any more",
    }
}

fn state(i: &CleanupItem) -> &'static str {
    match &i.go {
        Ok(_) => "Ready",
        Err(Obstacle::NotCertain) => "Compare fully first",
        Err(Obstacle::LastCopy) => "What stays is on the list too",
        Err(Obstacle::NoOther) => "What was to stay is gone",
        Err(Obstacle::NotOnHub) => "No copy would stay on the NAS",
        Err(Obstacle::Synced) => "Synced: it would go everywhere",
        Err(Obstacle::Gone) => "Gone, or has no copy any more",
    }
}

impl AppController {
    /// What a page offers for a cleanup list.
    fn offers(&self, page: Page) -> Vec<Offer> {
        let d = &self.data;
        match page {
            Page::Songs => {
                let all = d.songs.rows.iter().flat_map(|s| {
                    let best = &s.versions[0];
                    s.versions.iter().skip(1).filter_map(move |v| {
                        version(&v.file, &best.file, v.relation != Relation::SameTitle)
                    })
                });
                all.collect()
            }
            Page::Videos => {
                let all = d.videos.rows.iter().flat_map(|f| {
                    let best = &f.versions[0];
                    let rest = f.versions.iter().skip(1);
                    rest.filter_map(move |v| version(&v.file, &best.file, v.extra || v.copy))
                });
                all.collect()
            }
            Page::Photos => {
                let all = d.photos.rows.iter().flat_map(|f| {
                    let best = &f.versions[0];
                    let rest = f.versions.iter().skip(1);
                    rest.filter_map(move |v| version(&v.file, &best.file, v.extra || v.copy))
                });
                all.collect()
            }
            Page::SortOut => {
                let s = &d.sorted;
                let songs = s.songs.iter().filter_map(sorted);
                let videos = s.videos.iter().filter_map(sorted);
                let photos = s.photos.iter().filter_map(sorted);
                songs.chain(videos).chain(photos).collect()
            }
            Page::Junk => d.junk.rows.iter().filter_map(junk).collect(),
            Page::Duplicates => d.duplicates.items.iter().filter_map(extras).collect(),
            _ => Vec::new(),
        }
    }

    /// Which rows of the page may go on a cleanup list, by their keys, and whether each is one that
    /// is clearly not needed.
    pub fn offered(&self) -> HashMap<String, bool> {
        self.offered_on(self.page)
    }

    pub fn offered_on(&self, page: Page) -> HashMap<String, bool> {
        let all = self.offers(page).into_iter();
        all.map(|o| (o.key, o.clear)).collect()
    }

    /// What to put on a list for these rows of the page; for `None`, all that are clearly not needed.
    pub fn wanted(&self, page: Page, keys: Option<&[String]>) -> Wanted {
        let all = self.offers(page).into_iter();
        wanted(all.filter(|o| match keys {
            Some(keys) => keys.contains(&o.key),
            None => o.clear,
        }))
        .0
    }

    /// The same for copies of one row of the duplicates page, by their places among all.
    pub fn wanted_copies(&self, row: &str, which: &[usize]) -> Wanted {
        let mut out = Wanted::default();
        let mut all = self.data.duplicates.items.iter();
        if let Some(item) = all.find(|i| super::copies_key(i) == row) {
            for c in which.iter().filter_map(|n| item.paths.get(*n)) {
                put(&mut out, item.kind, (c.volume_id.clone(), c.path.clone()));
            }
        }
        out
    }

    pub(super) fn can_be_cleaned(&self) -> bool {
        matches!(
            self.page,
            Page::Duplicates
                | Page::Songs
                | Page::Videos
                | Page::Photos
                | Page::SortOut
                | Page::Junk
        )
    }

    pub(super) fn selected_is_offered(&self) -> bool {
        let key = self.selected.get(&self.listing());
        key.is_some_and(|key| self.offers(self.page).iter().any(|o| o.key == *key))
    }

    /// The selected row goes on the list, or all that are clearly not needed after a question.
    pub(super) fn put_on_list(&mut self, all: bool) -> Vec<AppEffect> {
        let (picks, bytes) = match (all, self.selected.get(&self.listing())) {
            (true, _) => wanted(self.offers(self.page).into_iter().filter(|o| o.clear)),
            (_, Some(key)) => wanted(self.offers(self.page).into_iter().filter(|o| o.key == *key)),
            _ => return Vec::new(),
        };
        let n = picks.picks.len() + picks.scattered.len() + picks.folders.len();
        if n == 0 {
            return Vec::new();
        }
        if !all {
            self.add_to_list(picks);
            return vec![AppEffect::Redraw];
        }
        let what = match self.page {
            Page::Duplicates => "One copy stays on every drive. Copies on another drive may be backups and are not meant.",
            Page::Junk => {
                "Only what programs make again by themselves is meant, not what needs a look first."
            }
            Page::SortOut => {
                "Only files that are as good or better where you compare with are meant."
            }
            _ => "Only extra copies are meant: the best version of each stays.",
        };
        let text = format!(
            "{}, {}. {what} Nothing is removed: you can look through the list, and only a script \
             you run removes anything.",
            counted(n as u64, "row"),
            format_size(bytes)
        );
        let choices = vec!["Put on the list", "Cancel"];
        self.ask_user(
            Question::PutAll,
            "Put all of these on the cleanup list?",
            text,
            choices,
            1,
        )
    }

    pub(super) fn put_all(&mut self) {
        let all = self.wanted(self.page, None);
        self.add_to_list(all);
    }

    pub(super) fn add_to_list(&mut self, wanted: Wanted) {
        let list = self.review.list.as_ref().map(|l| l.list_id);
        let index = self.everywhere.clone();
        self.files.apply(FilesAction::Add {
            list,
            wanted,
            index,
        });
    }

    // --- what is on a list -------------------------------------------------

    /// A list as a table, for any shell.
    pub fn cleanup_table(&self, items: &[CleanupItem]) -> Table {
        let at = |c: &FileCopy| match &c.also {
            Some(a) => self.also(a),
            None => self.whole(&c.volume_id, &c.path),
        };
        let row = |i: &CleanupItem| {
            let stays = i.go.as_ref().ok().and_then(|g| g.1.first());
            Row {
                key: key(&i.volume_id, &i.path),
                cells: vec![
                    text(self.whole(&i.volume_id, &i.path)),
                    Cell::Size(Some(i.bytes)),
                    text(state(i)),
                    text(reason(i)),
                    text(stays.map_or(String::new(), at)),
                ],
            }
        };
        Table {
            columns: vec![
                left("File or folder", 62),
                right("Size", 11),
                left("State", 26),
                left("Why it may go", 24),
                left("What stays", 62),
            ],
            rows: items.iter().map(row).collect(),
        }
    }

    // --- the script --------------------------------------------------------

    /// Every way to run a script there is for this computer.
    fn runners(&self) -> Vec<Runner> {
        let here = Owner::Computer("this computer".into());
        let mut out = Runner::all_of(&here, std::env::consts::OS);
        if self.hub.is_some() {
            out.extend(Runner::all_of(&Owner::Nas, "linux"));
        }
        for (name, os) in [
            ("another Windows PC", "windows"),
            ("another Mac", "macos"),
            ("another Linux PC", "linux"),
        ] {
            out.extend(Runner::all_of(&Owner::Computer(name.into()), os));
        }
        out
    }

    fn plan(&self) -> Plan {
        let all = self.runners();
        let (chosen, prefixes) = self.home.script_choices();
        let runner = all.iter().find(|r| r.id() == chosen).unwrap_or(&all[0]);
        let host = self.hub.as_deref().unwrap_or_default();
        Plan {
            here: Owner::Computer("this computer".into()),
            server: host.rsplit_once(':').map_or(host, |(h, _)| h).to_string(),
            prefixes: prefixes.get(&runner.id()).cloned().unwrap_or_default(),
            runner: runner.clone(),
        }
    }

    pub(super) fn script_screen(&self) -> Screen {
        let plan = self.plan();
        let mut lines: Vec<Line> = Vec::new();
        for (i, r) in self.runners().iter().enumerate() {
            let chosen = Control::Choice(r.id() == plan.runner.id());
            lines.push(line(r.title(), "").with(chosen, Act::Runner(i)));
        }
        for (i, root) in self.script_roots().iter().enumerate() {
            let written = match plan.prefix(root) {
                Some(as_what) => format!("Written as {as_what}"),
                None => "Not known there, so its files are left out".into(),
            };
            let title = format!("{} on {}", root.path, root.owner.title());
            lines.push(line(title, written).with(Control::Button("Change..."), Act::Prefix(i)));
        }
        lines.push(
            line(
                "Delete for good where there is no recycle bin",
                "Otherwise such files are left, and the log says so",
            )
            .with(Control::Tick(self.home.for_good()), Act::ForGood),
        );
        let (ready, bytes, unreached) = self.script_figures(&plan);
        let mut about = format!(
            "Where will you run it? It will have {}, {}.",
            counted(ready, "item"),
            format_size(bytes)
        );
        if unreached > 0 {
            about.push_str(&format!(
                " {unreached} cannot be reached from there: say below what their folders are called."
            ));
        }
        let mut create = first("Create script", Act::WriteScript);
        create.enabled = ready > 0;
        Screen {
            title: "Create a script".into(),
            about,
            lines,
            buttons: vec![create, press("Back", Act::OpenList(None))],
            ..Screen::default()
        }
    }

    fn script_roots(&self) -> Vec<Root> {
        self.plan().roots(&self.review.items, &self.data.volumes)
    }

    fn script_figures(&self, plan: &Plan) -> (u64, u64, u64) {
        let mut out = (0, 0, 0);
        for i in &self.review.items {
            match plan.step(i, &self.data.volumes) {
                Ok(_) => out = (out.0 + 1, out.1 + i.bytes, out.2),
                Err(LeftOut::Obstacle) => {}
                Err(_) => out.2 += 1,
            }
        }
        out
    }

    pub(super) fn prefix_screen(&self, at: usize) -> Screen {
        let plan = self.plan();
        let roots = self.script_roots();
        let root = roots.get(at);
        let name = root.map_or(String::new(), |r| r.path.clone());
        Screen {
            title: format!("What is {name} called there?"),
            about: format!(
                "{}. Such as M:\\ for a mapped drive, /mnt/nas/media in WSL, or /Volumes/Media on a \
                 Mac. Empty for the usual name.",
                plan.runner.title()
            ),
            lines: vec![Line {
                control: Control::Field(self.review.prefix.clone()),
                ..line("Folder", "")
            }],
            buttons: vec![
                first("Use this", Act::KeepPrefix(at)),
                press("Cancel", Act::CreateScript),
            ],
            ..Screen::default()
        }
    }

    pub(super) fn open_prefix(&mut self, at: usize) {
        let now = self
            .script_roots()
            .get(at)
            .and_then(|r| self.plan().prefix(r));
        self.review.prefix = now.unwrap_or_default();
        self.home.step = Step::Prefix(at);
    }

    pub(super) fn keep_prefix(&mut self, at: usize) -> Vec<AppEffect> {
        if let Some(root) = self.script_roots().get(at) {
            let runner = self.plan().runner.id();
            let to = self.review.prefix.trim().to_string();
            self.home.set_prefix(&runner, &root.id(), to);
        }
        self.home.step = Step::Script;
        self.save()
    }

    pub(super) fn choose_runner(&mut self, at: usize) -> Vec<AppEffect> {
        if let Some(r) = self.runners().get(at) {
            self.home.set_runner(r.id());
        }
        self.save()
    }

    pub(super) fn write_script(&mut self) {
        if let Some(list) = self.review.list.clone() {
            self.files.apply(FilesAction::Script {
                list,
                plan: Box::new(self.plan()),
                volumes: self.data.volumes.clone(),
                for_good: self.home.for_good(),
            });
        }
    }

    /// The list files are picked for, from any page.
    pub(super) fn show_list(&mut self) -> Vec<AppEffect> {
        self.home.advanced = false;
        self.press(Act::OpenList(None))
    }

    pub(super) fn cleaning_buttons(&self) -> Vec<(Command, &'static str, bool)> {
        if !self.can_be_cleaned() {
            return Vec::new();
        }
        let ready = self.loading == 0;
        let all = match self.page {
            Page::Junk => "List all made again...",
            _ => "List all extras...",
        };
        vec![
            (
                Command::PutOnList,
                "Put on cleanup list",
                ready && self.selected_is_offered(),
            ),
            (
                Command::PutAllOnList,
                all,
                ready && self.offers(self.page).iter().any(|o| o.clear),
            ),
            (Command::OpenList, "Open cleanup list", true),
        ]
    }
}

/// What folders are called, by where a script runs.
pub(super) type Prefixes = BTreeMap<String, BTreeMap<String, String>>;
