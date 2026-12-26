//! The main window: the pages in a sidebar, the open page beside it (its title, commands and
//! table) and a status line below.
//!
//! Or, first of all, one of the simple screens (`draw_screen`): a list of lines, each with at most
//! one control, and buttons below. The lines scroll when they do not all fit.
//!
//! No borrow of the controller or the view is held across a call into AppKit, which may call
//! straight back. While [`State::draw`] changes controls, `drawing` is set and what they report is
//! ignored, since it is our own change.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use nasdedup_controller::app::{
    AppAction, AppController, AppEffect, Button, Command, Control, FileKind, FilesView, Line,
    Listing, Page, Screen, View, KEYS, SIZES,
};
use nasdedup_controller::{default_db_path, Controller};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBox, NSBoxType, NSButton, NSColor, NSFont, NSPopUpButton,
    NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView, NSSearchField, NSTextAlignment,
    NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectView,
    NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSActivityOptions, NSNotification, NSProcessInfo, NSRect, NSSize};

use crate::app::Wake;
use crate::table::{CellText, Table, Which};
use crate::text::UserLocale;
use crate::ui::{self, ns, place, set_text, set_title, show, Patches};
use crate::{app, dialogs, look};

/// Every control has a number, by which what is pressed is known; see [`pressed`].
const TAG_COMMANDS: isize = 1000;
const TAG_LINES: isize = 2000;
const TAG_FOOT: isize = 3000;
const TAG_KINDS: isize = 3100;
const TAG_FIELD: isize = 3200;
const TAG_FILTER: isize = 3201;
const TAG_SIZES: isize = 3202;
const TAG_FULL: isize = 3203;
/// The controller's shortcuts, which are in the menu bar.
pub const TAG_KEYS: isize = 3300;
/// The lines of a menu at the mouse.
pub const TAG_MENU: isize = 10_000;

/// How wide the sidebar is, and how high the status line.
const SIDE: f64 = 210.0;
const STATUS: f64 = 30.0;
/// The lines of a simple screen are no wider.
const WIDEST: f64 = 760.0;

pub const VERSION: &str = env!("APP_VERSION");

pub fn database() -> PathBuf {
    std::env::var_os("NASDEDUP_DB").map_or_else(default_db_path, PathBuf::from)
}

/// Each page's picture among the system's symbols.
fn symbol(page: Page) -> &'static str {
    match page {
        Page::Volumes => "externaldrive",
        Page::Space => "chart.pie",
        Page::Usage => "person.2",
        Page::Folders => "folder",
        Page::Duplicates => "doc.on.doc",
        Page::Reference => "checkmark.circle",
        Page::Extracted => "archivebox",
        Page::Siblings => "square.stack.3d.up",
        Page::Songs => "music.note",
        Page::SongVersions => "music.note.list",
        Page::Videos => "film",
        Page::VideoVersions => "play.rectangle",
        Page::Photos => "photo",
        Page::PhotoVersions => "photo.on.rectangle",
        Page::MediaFolders => "folder.badge.person.crop",
        Page::SortOut => "arrow.up.arrow.down",
        Page::Documents => "doc.text",
        Page::Junk => "trash",
        Page::Only => "lock",
        Page::Damaged => "bandage",
        Page::Scans => "clock",
        Page::Problems => "exclamationmark.triangle",
    }
}

fn kind_symbol(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Photos => "photo",
        FileKind::Videos => "film",
        FileKind::Music => "music.note",
        FileKind::Documents => "doc.text",
        FileKind::Archives => "archivebox",
        FileKind::Images => "opticaldisc",
        FileKind::Programs => "terminal",
        FileKind::Other => "doc",
    }
}

/// The controls of one line of a screen. Each has every kind, and shows what it needs.
#[derive(Clone)]
struct LineControls {
    rule: Retained<NSBox>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    amount: Retained<NSTextField>,
    push: Retained<NSButton>,
    tick: Retained<NSButton>,
    radio: Retained<NSButton>,
}

pub struct State {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    root: Retained<NSView>,
    side: Retained<NSVisualEffectView>,
    nav: Table,
    title: Retained<NSTextField>,
    about: Retained<NSTextField>,
    big: Retained<NSTextField>,
    /// The commands of the page, made anew when it has others.
    buttons: RefCell<Vec<(Command, Retained<NSButton>)>>,
    list: Table,
    copies: Table,
    empty: Retained<NSTextField>,
    status_rule: Retained<NSBox>,
    status: Retained<NSTextField>,
    progress: Retained<NSProgressIndicator>,
    /// The lines of a simple screen, in what scrolls them.
    scroll: Retained<NSScrollView>,
    page: Retained<NSView>,
    lines: RefCell<Vec<LineControls>>,
    field: Retained<NSTextField>,
    foot: RefCell<Vec<Retained<NSButton>>>,
    patches: Retained<Patches>,
    kinds: Vec<Retained<NSButton>>,
    filter: Retained<NSSearchField>,
    sizes: Retained<NSPopUpButton>,
    full: Retained<NSButton>,
    app: RefCell<AppController>,
    view: RefCell<Rc<View>>,
    /// The page whose columns the table has now.
    columns_of: Cell<Option<Listing>>,
    drawing: Cell<bool>,
    /// Which line of a menu was chosen while it was open.
    chosen: Cell<Option<usize>>,
    /// Held while something runs, or the system slows an app nobody looks at.
    awake: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    locale: UserLocale,
    wake: Arc<Wake>,
    /// The window does not keep it.
    _delegate: Retained<Delegate>,
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<State>> {
    STATE.with(|s| s.borrow().clone())
}

/// Tell the window what was pressed, unless it is changing its controls itself.
fn with(f: impl FnOnce(&State)) {
    if let Some(s) = state().filter(|s| !s.drawing.get()) {
        f(&s);
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NDWindowDelegate"]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _window: &NSWindow) -> bool {
            close_asked();
            false
        }

        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _note: &NSNotification) {
            if let Some(s) = state() {
                s.lay_out();
            }
        }
    }
);

// --- what the other modules report ----------------------------------------

pub fn open(mtm: MainThreadMarker, wake: Arc<Wake>) {
    let s = Rc::new(State::new(mtm, wake));
    STATE.with(|to| to.replace(Some(Rc::clone(&s))));
    s.draw();
    s.window.center();
    s.window.setFrameAutosaveName(&ns("NasDedupMain"));
    s.window.makeKeyAndOrderFront(None);
}

pub fn tick() {
    if let Some(s) = state() {
        s.wake.ticked();
        let effects = s.app.borrow_mut().tick();
        s.carry_out(effects);
    }
}

pub fn close_asked() {
    if let Some(s) = state() {
        s.act(AppAction::Close);
    }
}

pub fn bring_back() {
    if let Some(s) = state() {
        s.window.makeKeyAndOrderFront(None);
    }
}

/// A control or menu item, by its number.
pub fn pressed(tag: isize) {
    let of = |first: isize, end: isize| {
        let at = usize::try_from(tag - first).ok();
        at.filter(|_| tag < end)
    };
    if let Some(at) = of(TAG_MENU, isize::MAX) {
        if let Some(s) = state() {
            s.chosen.set(Some(at));
        }
        return;
    }
    with(|s| {
        if let Some(at) = of(TAG_COMMANDS, TAG_LINES) {
            let command = s.buttons.borrow().get(at).map(|(c, _)| *c);
            if let Some(command) = command {
                s.act(AppAction::Command(command));
            }
        } else if let Some(at) = of(TAG_LINES, TAG_FOOT) {
            s.act(AppAction::Line(at));
        } else if let Some(at) = of(TAG_FOOT, TAG_KINDS) {
            s.act(AppAction::Press(at));
        } else if let Some(at) = of(TAG_KINDS, TAG_FIELD) {
            s.act(AppAction::Kind(at));
        } else if tag == TAG_SIZES {
            let at = s.sizes.indexOfSelectedItem();
            s.act(AppAction::LeastSize(at.max(0) as usize));
        } else if tag == TAG_FULL {
            s.act(AppAction::FullPaths);
        } else if tag == TAG_FILTER {
            // Its cross empties it without a word about typing.
            typed(TAG_FILTER, s.filter.stringValue().to_string());
        } else if let Some((key, _)) = of(TAG_KEYS, TAG_MENU).and_then(|at| KEYS.get(at)) {
            s.act(AppAction::Key(*key));
        }
        // A box changes itself when it is pressed; only the controller says how it is.
        s.draw();
    });
}

pub fn typed(tag: isize, text: String) {
    with(|s| match tag {
        TAG_FIELD => s.act(AppAction::Typed(text)),
        TAG_FILTER => {
            let now = s.view().files.as_ref().map(|f| f.filter.clone());
            if now.is_some_and(|now| now != text) {
                s.act(AppAction::Filter(text));
            }
        }
        _ => {}
    });
}

pub fn selected(which: Which, row: Option<usize>) {
    with(|s| match which {
        Which::Pages => {
            if let Some(page) = row.and_then(|r| Page::ALL.get(r)) {
                s.act(AppAction::Open(*page));
            }
        }
        Which::Rows => s.act(AppAction::Select(row)),
        Which::Copies => s.act(AppAction::SelectCopy(row)),
    });
}

pub fn activated(which: Which) {
    with(|s| match which {
        Which::Pages => {}
        Which::Rows => s.act(AppAction::Activate),
        Which::Copies => s.act(AppAction::ActivateCopy),
    });
}

pub fn sort(column: usize) {
    with(|s| s.act(AppAction::Sort(column)));
}

pub fn picked(row: usize) {
    with(|s| {
        s.act(AppAction::Pick(row));
        s.draw();
    });
}

pub fn context(which: Which) {
    with(|s| {
        if s.view().files.is_some() && which != Which::Pages {
            let copy = which == Which::Copies;
            s.act(AppAction::Context { copy });
        }
    });
}

pub fn can_pick() -> bool {
    state().is_some_and(|s| s.view().files.as_ref().is_some_and(|f| f.can_pick))
}

pub fn is_picked(row: usize) -> bool {
    let Some(s) = state() else { return false };
    let app = s.app.try_borrow();
    app.is_ok_and(|a| a.file_row(row).is_some_and(|f| f.picked))
}

/// What a table shows there. The controller is only read, and nobody changes it meanwhile.
pub fn cell(which: Which, row: usize, column: usize) -> CellText {
    let Some(s) = state() else {
        return CellText::default();
    };
    let view = s.view();
    if which == Which::Pages {
        let page = Page::ALL.get(row);
        return page.map_or_else(CellText::default, |p| CellText {
            text: p.title().into(),
            symbol: Some((symbol(*p), None)),
        });
    }
    let plain = |report: &nasdedup_controller::table::Table| {
        let cell = report.rows.get(row).and_then(|r| r.cells.get(column));
        CellText {
            text: cell.map_or(String::new(), |c| c.text(&s.locale)),
            symbol: None,
        }
    };
    match (&view.files, which) {
        (Some(files), Which::Copies) => plain(&files.copies),
        (None, Which::Copies) => CellText::default(),
        (None, _) => plain(&view.table),
        (Some(_), _) => {
            let file = s.app.try_borrow().ok().and_then(|a| a.file_row(row));
            file.map_or_else(CellText::default, |f| CellText {
                text: f
                    .cells
                    .get(column)
                    .map_or(String::new(), |c| c.text(&s.locale)),
                symbol: (column == 0).then(|| (kind_symbol(f.kind), Some(f.kind.color()))),
            })
        }
    }
}

// --- the window -------------------------------------------------------------

fn separator(mtm: MainThreadMarker) -> Retained<NSBox> {
    let line = NSBox::new(mtm);
    line.setBoxType(NSBoxType::Separator);
    line
}

fn is_boxed(l: &Line) -> bool {
    matches!(l.control, Control::Tick(_) | Control::Choice(_))
}

fn height_of(l: &Line) -> f64 {
    match (l.detail.is_empty(), is_boxed(l)) {
        (false, _) => 58.0,
        (true, true) => 38.0,
        (true, false) => 50.0,
    }
}

impl State {
    fn new(mtm: MainThreadMarker, wake: Arc<Wake>) -> State {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: the designated initialiser; the window lives as long as the app.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                ui::rect(0.0, 0.0, 1120.0, 700.0),
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(&ns("NasDedup"));
        window.setContentMinSize(NSSize::new(960.0, 540.0));
        let root = ui::flipped(mtm);
        window.setContentView(Some(&root));

        let side = NSVisualEffectView::new(mtm);
        side.setMaterial(NSVisualEffectMaterial::Sidebar);
        side.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        let nav = Table::new(mtm, Which::Pages, "pages");
        side.addSubview(&nav.scroll);
        root.addSubview(&side);

        let faint = NSColor::secondaryLabelColor();
        let label = |size: Option<f64>, soft: bool| {
            let l = ui::label(mtm);
            if let Some(size) = size {
                l.setFont(Some(&NSFont::boldSystemFontOfSize(size)));
            }
            if soft {
                l.setTextColor(Some(&faint));
            }
            root.addSubview(&l);
            l
        };
        let title = label(Some(22.0), false);
        let about = label(None, true);
        about.setMaximumNumberOfLines(2);
        about.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
        let big = label(Some(28.0), false);
        let empty = label(None, true);
        empty.setAlignment(NSTextAlignment::Center);
        let status = label(None, true);
        let status_rule = separator(mtm);
        root.addSubview(&status_rule);
        let progress = NSProgressIndicator::new(mtm);
        progress.setStyle(NSProgressIndicatorStyle::Bar);
        progress.setIndeterminate(true);
        progress.setHidden(true);
        root.addSubview(&progress);

        let patches = Patches::new(mtm);
        root.addSubview(&patches);
        let kinds = (0..FileKind::ALL.len()).map(|i| ui::tick(mtm, TAG_KINDS + i as isize));
        let kinds: Vec<_> = kinds.inspect(|k| root.addSubview(k)).collect();
        let target = ui::target(mtm);
        let filter = NSSearchField::new(mtm);
        ui::hook(mtm, &filter, TAG_FILTER);
        filter.setPlaceholderString(Some(&ns("Filter by name or folder")));
        // SAFETY: the target is never dropped.
        unsafe { filter.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
        root.addSubview(&filter);
        let sizes = NSPopUpButton::new(mtm);
        for (label, _) in SIZES {
            sizes.addItemWithTitle(&ns(label));
        }
        ui::hook(mtm, &sizes, TAG_SIZES);
        root.addSubview(&sizes);
        let full = ui::tick(mtm, TAG_FULL);
        full.setTitle(&ns("Full paths"));
        root.addSubview(&full);

        let list = Table::new(mtm, Which::Rows, "report");
        let copies = Table::new(mtm, Which::Copies, "copies");
        root.addSubview(&list.scroll);
        root.addSubview(&copies.scroll);

        let scroll = NSScrollView::new(mtm);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        let page = ui::flipped(mtm);
        scroll.setDocumentView(Some(&page));
        root.addSubview(&scroll);
        let field = NSTextField::textFieldWithString(&ns(""), mtm);
        field.setTag(TAG_FIELD);
        ui::set_id(&field, "field");
        // SAFETY: as for the filter.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
        page.addSubview(&field);

        let delegate: Retained<Delegate> = {
            let this = mtm.alloc::<Delegate>().set_ivars(());
            // SAFETY: NSObject's plain init.
            unsafe { msg_send![super(this), init] }
        };
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let app = AppController::new(wake.clone(), database(), VERSION);
        let view = Rc::new(app.view());
        State {
            mtm,
            window,
            root,
            side,
            nav,
            title,
            about,
            big,
            buttons: RefCell::default(),
            list,
            copies,
            empty,
            status_rule,
            status,
            progress,
            scroll,
            page,
            lines: RefCell::default(),
            field,
            foot: RefCell::default(),
            patches,
            kinds,
            filter,
            sizes,
            full,
            app: RefCell::new(app),
            view: RefCell::new(view),
            columns_of: Cell::new(None),
            drawing: Cell::new(false),
            chosen: Cell::new(None),
            awake: RefCell::new(None),
            locale: UserLocale::new(),
            wake,
            _delegate: delegate,
        }
    }

    fn view(&self) -> Rc<View> {
        Rc::clone(&self.view.borrow())
    }

    // --- doing ------------------------------------------------------------

    fn act(&self, action: AppAction) {
        let effects = self.app.borrow_mut().apply(action);
        self.carry_out(effects);
    }

    /// A dialog runs a loop of its own, in which this may be called again.
    fn carry_out(&self, effects: Vec<AppEffect>) {
        for effect in effects {
            match effect {
                AppEffect::Redraw => self.draw(),
                AppEffect::PickFolder { title } => {
                    let folder = dialogs::pick_folder(self.mtm, title);
                    let many = || self.view().screen.as_ref().map_or(0, |s| s.lines.len());
                    let before = many();
                    self.act(AppAction::FolderPicked(folder));
                    // It comes last, and is to be seen.
                    if many() > before {
                        let end = self.page.frame().size.height;
                        self.page
                            .scrollRectToVisible(ui::rect(0.0, end - 1.0, 1.0, 1.0));
                    }
                }
                AppEffect::Alert { title, text } => dialogs::alert(self.mtm, &title, &text),
                AppEffect::Menu(labels) => {
                    self.chosen.set(None);
                    dialogs::menu(self.mtm, &labels);
                    self.act(AppAction::Menu(self.chosen.take()));
                }
                AppEffect::Look(what) => {
                    if let Some(said) = look::show(self.mtm, &what) {
                        self.act(AppAction::Looked(said));
                    }
                }
                AppEffect::OpenFile(path) => dialogs::open_file(&path),
                AppEffect::Reveal(path) => dialogs::reveal(&path),
                AppEffect::CopyText(text) => dialogs::copy_text(&text),
                AppEffect::OpenPage(address) => {
                    if !dialogs::open_page(&address) {
                        let text = format!("Open it in your browser: {address}");
                        dialogs::alert(self.mtm, "The page could not be opened", &text);
                    }
                }
                AppEffect::AllowAccess => dialogs::open_access(),
                AppEffect::Ask {
                    title,
                    text,
                    choices,
                    default,
                } => {
                    let answer = dialogs::ask(self.mtm, &title, &text, &choices, default);
                    self.act(AppAction::Answer(answer));
                }
                AppEffect::Quit => app::quit(self.mtm),
            }
        }
    }

    // --- drawing ----------------------------------------------------------

    /// Make every control show the controller's view.
    fn draw(&self) {
        let view = Rc::new(self.app.borrow().view());
        let before = self.view.replace(Rc::clone(&view));
        self.drawing.set(true);

        let screen = view.screen.as_ref();
        self.draw_screen(screen);
        show(&self.side, screen.is_none());
        if screen.is_none() {
            if self.nav.view.numberOfRows() == 0 {
                self.nav.reload(Page::ALL.len(), true);
            }
            let page = Page::ALL.iter().position(|p| *p == view.page);
            self.nav.select(page);
            set_text(&self.title, view.page.title());
            set_text(&self.about, view.about);
        }
        set_text(&self.status, &view.status);
        self.draw_buttons(if screen.is_none() { &view.buttons } else { &[] });

        let new_page = self.columns_of.get() != Some(view.listing);
        if new_page {
            self.list.set_columns(self.mtm, &view.table);
            self.columns_of.set(Some(view.listing));
        }
        self.list.set_sort(view.sort);
        let files = view.files.as_ref();
        self.draw_files(files, new_page || before.files.is_none());
        let count = files.map_or(view.table.rows.len(), |f| f.count);
        let version = |v: &View| v.files.as_ref().map(|f| f.version);
        if new_page || before.table != view.table || version(&before) != version(&view) {
            self.list.reload(count, new_page);
        }
        self.list
            .select(files.map_or(view.selected, |f| f.selected));

        set_text(&self.empty, view.empty);
        let table = screen.is_none_or(|s| s.table);
        let empty = count == 0 && !view.empty.is_empty();
        show(&self.list.scroll, table && !empty);
        show(&self.empty, table && empty);
        self.draw_busy(view.busy);
        self.lay_out();

        let title = |v: &View| v.screen.as_ref().map(|s| s.title.clone());
        if title(&before) != title(&view) {
            self.page.scrollPoint(ui::rect(0.0, 0.0, 0.0, 0.0).origin);
            let has_field = screen.is_some_and(|s| {
                let mut lines = s.lines.iter();
                lines.any(|l| matches!(l.control, Control::Field(_)))
            });
            if has_field {
                self.window.makeFirstResponder(Some(&self.field));
            }
        }
        self.drawing.set(false);
    }

    fn draw_busy(&self, busy: bool) {
        show(&self.progress, busy);
        if busy == self.awake.borrow().is_some() {
            return;
        }
        let process = NSProcessInfo::processInfo();
        if busy {
            // SAFETY: plain animation on the main thread.
            unsafe { self.progress.startAnimation(None) };
            let how = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep;
            let held = process.beginActivityWithOptions_reason(how, &ns("Checking files"));
            self.awake.replace(Some(held));
        } else {
            // SAFETY: as above; the activity is one begun here.
            unsafe {
                self.progress.stopAnimation(None);
                if let Some(held) = self.awake.take() {
                    process.endActivity(&held);
                }
            }
        }
    }

    fn draw_buttons(&self, wanted: &[Button]) {
        let same = {
            let now = self.buttons.borrow();
            now.len() == wanted.len() && now.iter().zip(wanted).all(|((c, _), w)| *c == w.command)
        };
        if !same {
            for (_, old) in self.buttons.take() {
                old.removeFromSuperview();
            }
            let make = |(i, b): (usize, &Button)| {
                let tag = TAG_COMMANDS + i as isize;
                let made = match b.ticked {
                    Some(_) => ui::tick(self.mtm, tag),
                    None => ui::push(self.mtm, tag),
                };
                ui::set_id(&made, b.command.id());
                self.root.addSubview(&made);
                (b.command, made)
            };
            self.buttons
                .replace(wanted.iter().enumerate().map(make).collect());
        }
        for (b, (_, button)) in wanted.iter().zip(self.buttons.borrow().iter()) {
            set_title(button, b.label);
            button.setEnabled(b.enabled);
            if let Some(on) = b.ticked {
                ui::set_state(button, on);
            }
        }
    }

    /// What is around the list of files, or none of it.
    fn draw_files(&self, files: Option<&FilesView>, new_page: bool) {
        let kinds = files.map_or(&[][..], |f| &f.kinds);
        for (i, button) in self.kinds.iter().enumerate() {
            if let Some(k) = kinds.get(i) {
                set_title(button, &k.label);
                ui::set_state(button, k.shown);
            }
            show(button, i < kinds.len());
        }
        let around: [&NSView; 5] = [
            &self.filter,
            &self.sizes,
            &self.full,
            &self.copies.scroll,
            &self.patches,
        ];
        for view in around {
            show(view, files.is_some());
        }
        self.list
            .set_ticks(self.mtm, files.is_some_and(|f| f.can_pick));
        let Some(f) = files else { return };
        set_text(&self.filter, &f.filter);
        self.sizes.selectItemAtIndex(f.least as isize);
        ui::set_state(&self.full, f.full_paths);
        if new_page {
            self.copies.set_columns(self.mtm, &f.copies);
        }
        self.copies.reload(f.copies.rows.len(), false);
        self.copies.select(f.copy);
    }

    /// Make the controls for so many lines, and keep them.
    fn have_lines(&self, many: usize) {
        let mtm = self.mtm;
        let have = self.lines.borrow().len();
        for at in have..many.min((TAG_FOOT - TAG_LINES) as usize) {
            let tag = TAG_LINES + at as isize;
            let l = LineControls {
                rule: separator(mtm),
                title: ui::label(mtm),
                detail: ui::label(mtm),
                amount: ui::label(mtm),
                push: ui::push(mtm, tag),
                tick: ui::tick(mtm, tag),
                radio: ui::radio(mtm, tag),
            };
            l.detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
            l.amount.setAlignment(NSTextAlignment::Right);
            for view in l.all() {
                self.page.addSubview(view);
            }
            self.lines.borrow_mut().push(l);
        }
    }

    fn draw_screen(&self, screen: Option<&Screen>) {
        let none = Screen::default();
        let s = screen.unwrap_or(&none);
        if screen.is_some() {
            set_text(&self.title, &s.title);
            set_text(&self.about, &s.about);
        }
        set_text(&self.big, s.big.as_deref().unwrap_or_default());
        show(&self.big, s.big.is_some());
        show(&self.scroll, !s.lines.is_empty());
        self.have_lines(s.lines.len());
        let mut field = false;
        let lines = self.lines.borrow().clone();
        for (i, c) in lines.iter().enumerate() {
            let Some(l) = s.lines.get(i) else {
                for view in c.all() {
                    show(view, false);
                }
                continue;
            };
            show(&c.rule, true);
            set_text(&c.title, &l.title);
            set_text(&c.detail, &l.detail);
            set_text(&c.amount, &l.amount);
            show(&c.title, !is_boxed(l));
            show(&c.detail, !l.detail.is_empty());
            show(&c.amount, !l.amount.is_empty());
            show(&c.push, matches!(l.control, Control::Button(_)));
            show(&c.tick, matches!(l.control, Control::Tick(_)));
            show(&c.radio, matches!(l.control, Control::Choice(_)));
            match &l.control {
                Control::Nothing => {}
                Control::Button(label) => {
                    set_title(&c.push, label);
                    // A row of the same word says nothing to somebody who hears it.
                    c.push
                        .setToolTip(Some(&ns(&format!("{label}: {}", l.title))));
                }
                Control::Tick(on) => {
                    set_title(&c.tick, &l.title);
                    ui::set_state(&c.tick, *on);
                }
                Control::Choice(on) => {
                    set_title(&c.radio, &l.title);
                    ui::set_state(&c.radio, *on);
                }
                Control::Field(text) => {
                    field = true;
                    set_text(&self.field, text);
                }
            }
        }
        show(&self.field, field);
        let have = self.foot.borrow().len();
        for i in have..s.buttons.len() {
            let button = ui::push(self.mtm, TAG_FOOT + i as isize);
            self.root.addSubview(&button);
            self.foot.borrow_mut().push(button);
        }
        for (i, button) in self.foot.borrow().iter().enumerate() {
            let wanted = s.buttons.get(i);
            if let Some(b) = wanted {
                set_title(button, b.label);
                button.setEnabled(b.enabled);
            }
            // Return presses the main one, which the system then draws in its colour.
            let main = wanted.is_some_and(|b| b.primary);
            button.setKeyEquivalent(&ns(if main { "\r" } else { "" }));
            show(button, wanted.is_some());
        }
    }

    // --- where everything goes --------------------------------------------

    fn lay_out(&self) {
        let NSRect { size, .. } = self.root.bounds();
        let (width, height) = (size.width, size.height);
        let bottom = height - STATUS;
        let view = self.view();
        let gap = 20.0;
        place(&self.status_rule, 0.0, bottom, width, 1.0);
        let room = if view.busy { 180.0 } else { gap };
        place(&self.status, 14.0, bottom + 7.0, width - 14.0 - room, 17.0);
        place(&self.progress, width - 160.0, bottom + 5.0, 140.0, 20.0);
        if let Some(screen) = &view.screen {
            return self.lay_out_screen(screen, width, bottom);
        }
        place(&self.side, 0.0, 0.0, SIDE, bottom);
        place(&self.nav.scroll, 0.0, 6.0, SIDE, bottom - 6.0);
        let x = SIDE + gap;
        let inner = width - x - gap;
        place(&self.title, x, 14.0, inner, 28.0);
        let about = self.about_height(inner);
        place(&self.about, x, 46.0, inner, about);
        let row = 46.0 + about + 8.0;
        let (mut at, mut y) = (x, row);
        for (_, button) in self.buttons.borrow().iter() {
            let w = ui::wanted(button);
            if at > x && at + w > x + inner {
                (at, y) = (x, y + 34.0);
            }
            place(button, at, y, w, 30.0);
            at += w + 8.0;
        }
        let top = y + 40.0;
        let (left, wide) = (SIDE, width - SIDE);
        place(&self.list.scroll, left, top, wide, bottom - top);
        self.list.fill(&view.table, wide);
        place(&self.empty, x, top + 70.0, inner, 20.0);
    }

    /// One line, or two when it is long.
    fn about_height(&self, width: f64) -> f64 {
        let wanted = self.about.sizeThatFits(NSSize::new(width, 100.0)).height;
        wanted.clamp(17.0, 36.0)
    }

    /// The simple screens: a column in the middle, or all of the width for a table.
    fn lay_out_screen(&self, s: &Screen, width: f64, bottom: f64) {
        let gap = 24.0;
        let all = width - 2.0 * gap;
        let inner = if s.table { all } else { all.min(WIDEST) };
        let x = ((width - inner) / 2.0).round();
        let top = if s.table { gap } else { 40.0 };
        place(&self.title, x, top, inner, 28.0);
        let about = self.about_height(inner);
        place(&self.about, x, top + 34.0, inner, about);
        let mut y = top + 34.0 + about + 18.0;
        if s.big.is_some() {
            place(&self.big, x, y, inner, 36.0);
            y += 50.0;
        }
        let foot = bottom - 48.0;
        let view = self.view();
        if let Some(files) = &view.files {
            y = self.lay_out_files(files, x, y, inner);
        }

        let content: f64 = s.lines.iter().map(height_of).sum();
        // A table below them keeps some room.
        let below = if s.table { 180.0 } else { 12.0 };
        let room = content.min((foot - below - y).max(58.0));
        place(&self.scroll, 0.0, y, width, room);
        place(&self.page, 0.0, 0.0, width, content);
        self.lay_out_lines(s, x, inner);
        y += room;

        if s.table {
            let mut end = foot - 12.0;
            if let Some(files) = &view.files {
                let copies = 130.0;
                place(&self.copies.scroll, 0.0, end - copies, width, copies);
                self.copies.fill(&files.copies, width);
                end -= copies + 10.0;
            }
            place(&self.list.scroll, 0.0, y, width, end - y);
            self.list.fill(&view.table, width);
            place(&self.empty, x, y + 40.0, inner, 20.0);
        }
        let under = if s.table { foot } else { (y + 20.0).min(foot) };
        let mut at = x;
        for (_, button) in s.buttons.iter().zip(self.foot.borrow().iter()) {
            let w = ui::wanted(button).max(96.0);
            place(button, at, under, w, 32.0);
            at += w + 8.0;
        }
    }

    fn lay_out_lines(&self, s: &Screen, x: f64, inner: f64) {
        let (push, row, amount, field) = (104.0, 18.0, 110.0, 280.0);
        // All sizes end at one edge, whether their line has a button or not.
        let mut lines = s.lines.iter();
        let pushes = lines.any(|l| matches!(l.control, Control::Button(_)));
        let right = x + inner - if pushes { push + 16.0 } else { 0.0 };
        let mut y = 0.0;
        for (l, c) in s.lines.iter().zip(self.lines.borrow().iter()) {
            let height = height_of(l);
            place(&c.rule, x, y, inner, 1.0);
            let text = match l.detail.is_empty() {
                true => (height - row) / 2.0,
                false => 11.0,
            };
            let room = match (&l.control, l.amount.is_empty()) {
                (Control::Field(_), _) => inner - field - 16.0,
                (_, false) => right - x - amount - 12.0,
                (_, true) => right - x,
            };
            place(&c.title, x, y + text, room, row);
            place(&c.tick, x, y + text, room, row);
            place(&c.radio, x, y + text, room, row);
            let indent = if is_boxed(l) { 20.0 } else { 0.0 };
            let under = y + text + row + 1.0;
            place(&c.detail, x + indent, under, room - indent, row);
            let middle = y + (height - row) / 2.0;
            place(&c.amount, right - amount, middle, amount, row);
            let h = 30.0;
            place(&c.push, x + inner - push, y + (height - h) / 2.0, push, h);
            if let Control::Field(_) = l.control {
                let h = 24.0;
                let y = y + (height - h) / 2.0;
                place(&self.field, x + inner - field, y, field, h);
            }
            y += height;
        }
    }

    /// The bar of types with its legend, and the filters. Returns where the list begins.
    fn lay_out_files(&self, f: &FilesView, x: f64, top: f64, inner: f64) -> f64 {
        let mut patches = Vec::new();
        let shown = || f.kinds.iter().filter(|k| k.shown);
        let all: u64 = shown().map(|k| k.bytes).sum();
        let (mut from, mut sum) = (0.0, 0u64);
        for k in shown() {
            sum += k.bytes;
            let to = inner * (sum as f64 / all.max(1) as f64);
            let to = to.max(from + 2.0).min(inner);
            patches.push((ui::rect(from, 0.0, to - from, 12.0), k.kind.color()));
            from = to;
        }
        let (mut at, mut y) = (0.0, 22.0);
        for (k, button) in f.kinds.iter().zip(&self.kinds) {
            let square = 12.0;
            let w = ui::wanted(button);
            if at > 0.0 && at + square + 6.0 + w > inner {
                (at, y) = (0.0, y + 26.0);
            }
            patches.push((ui::rect(at, y + 4.0, square, square), k.kind.color()));
            place(button, x + at + square + 6.0, top + y, w, 20.0);
            at += square + 6.0 + w + 16.0;
        }
        y += 30.0;
        place(&self.patches, x, top, inner, y);
        self.patches.set(patches);
        let y = top + y;
        place(&self.filter, x, y, 260.0, 24.0);
        place(&self.sizes, x + 272.0, y - 1.0, 140.0, 26.0);
        place(&self.full, x + 426.0, y + 2.0, 140.0, 20.0);
        y + 36.0
    }
}

impl LineControls {
    fn all(&self) -> [&NSView; 7] {
        [
            &self.rule,
            &self.title,
            &self.detail,
            &self.amount,
            &self.push,
            &self.tick,
            &self.radio,
        ]
    }
}
