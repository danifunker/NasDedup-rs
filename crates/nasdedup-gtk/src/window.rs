//! The main window: the pages in a sidebar, the open page beside it (its title, commands and
//! table) and a status line below.
//!
//! Or, first of all, one of the simple screens (`screen.rs`): a list of lines, each with at most one
//! control, and buttons below. The lines scroll when they do not all fit.
//!
//! No borrow of the controller or the view is held across a call into GTK, which may call straight
//! back. While [`State::draw`] changes widgets, `drawing` is set and what they report is ignored,
//! since it is our own change.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use adw::prelude::*;
use gtk::{gdk, glib, graphene, pango};
use nasdedup_controller::app::{
    AppAction, AppController, AppEffect, Button, Command, Key, Listing, Page, Screen, View, KEYS,
};
use nasdedup_controller::{default_db_path, Controller, Notify};

use crate::files::Around;
use crate::screen::Lines;
use crate::table::{CellText, Table, Which};
use crate::text::UserLocale;
use crate::{dialogs, look, wrap};

/// The name of the desktop file and of the icon.
const ID: &str = "io.github.danifunker.NasDedup";
/// The lines of a simple screen are no wider.
const WIDEST: i32 = 760;

pub const VERSION: &str = env!("APP_VERSION");

pub fn database() -> PathBuf {
    std::env::var_os("NASDEDUP_DB").map_or_else(default_db_path, PathBuf::from)
}

/// Each page's picture among the names every icon theme has.
fn icon(page: Page) -> &'static str {
    match page {
        Page::Volumes => "drive-harddisk-symbolic",
        Page::Space => "drive-multidisk-symbolic",
        Page::Usage => "system-users-symbolic",
        Page::Folders => "folder-symbolic",
        Page::Duplicates => "edit-copy-symbolic",
        Page::Reference => "object-select-symbolic",
        Page::Extracted => "package-x-generic-symbolic",
        Page::Siblings => "view-dual-symbolic",
        Page::Songs => "audio-x-generic-symbolic",
        Page::SongVersions => "media-playlist-shuffle-symbolic",
        Page::Videos => "video-x-generic-symbolic",
        Page::VideoVersions => "video-display-symbolic",
        Page::Photos => "image-x-generic-symbolic",
        Page::PhotoVersions => "camera-photo-symbolic",
        Page::MediaFolders => "folder-music-symbolic",
        Page::SortOut => "view-sort-ascending-symbolic",
        Page::Documents => "x-office-document-symbolic",
        Page::Junk => "user-trash-symbolic",
        Page::Only => "changes-prevent-symbolic",
        Page::Damaged => "dialog-error-symbolic",
        Page::Scans => "document-open-recent-symbolic",
        Page::Problems => "dialog-warning-symbolic",
    }
}

/// One tick on the main loop however many wakes come before it runs.
#[derive(Default)]
struct Wake {
    pending: Arc<AtomicBool>,
}

impl Notify for Wake {
    fn wake(&self) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = Arc::clone(&self.pending);
        // Always queued: a wake may come from inside the controller.
        glib::idle_add_once(move || {
            pending.store(false, Ordering::Release);
            tick();
        });
    }
}

pub struct State {
    window: adw::ApplicationWindow,
    /// The simple screens, or the pages.
    faces: gtk::Stack,
    nav: gtk::ListBox,
    page_title: gtk::Label,
    page_about: gtk::Label,
    commands: gtk::Box,
    buttons: RefCell<Vec<(Command, gtk::Widget)>>,
    /// The table and what stands in for an empty one, on whichever face it is now.
    report: gtk::Stack,
    page_table: gtk::Box,
    screen_table: gtk::Box,
    list: Table,
    empty: gtk::Label,
    clamp: adw::Clamp,
    title: gtk::Label,
    about: gtk::Label,
    big: gtk::Label,
    lines: Lines,
    scroll: gtk::ScrolledWindow,
    around: Around,
    copies: Table,
    foot: gtk::Box,
    status: gtk::Label,
    busy: gtk::Spinner,
    app: RefCell<AppController>,
    view: RefCell<Rc<View>>,
    /// The page whose columns the table has now, and whether with boxes.
    columns_of: Cell<Option<(Listing, bool)>>,
    drawing: Cell<bool>,
    /// The controller agreed that the window closes.
    ending: Cell<bool>,
    /// Where a menu goes.
    pointer: Cell<(i32, i32)>,
    locale: UserLocale,
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<State>> {
    STATE.with(|s| s.borrow().clone())
}

/// Tell the window what was pressed, unless it is changing its widgets itself.
fn with(f: impl FnOnce(&State)) {
    if let Some(s) = state().filter(|s| !s.drawing.get()) {
        f(&s);
    }
}

/// The same, for what changes itself when it is pressed: only the controller says how it is.
fn with_again(f: impl FnOnce(&State)) {
    with(|s| {
        f(s);
        s.draw();
    });
}

// --- what the other modules report ----------------------------------------

/// The answer of a dialog or menu.
pub fn act(action: AppAction) {
    if let Some(s) = state() {
        s.act(action);
    }
}

fn tick() {
    if let Some(s) = state() {
        let effects = s.app.borrow_mut().tick();
        s.carry_out(effects);
    }
}

pub fn line(at: usize) {
    with_again(|s| s.act(AppAction::Line(at)));
}

pub fn typed(text: String) {
    with(|s| s.act(AppAction::Typed(text)));
}

pub fn kind(at: usize) {
    with_again(|s| s.act(AppAction::Kind(at)));
}

/// It comes a moment after the typing, and may be old news.
pub fn filtered(text: String) {
    with(|s| {
        let now = s.view().files.as_ref().map(|f| f.filter.clone());
        if now.is_some_and(|now| now != text) {
            s.act(AppAction::Filter(text));
        }
    });
}

pub fn least_size(at: usize) {
    with(|s| s.act(AppAction::LeastSize(at)));
}

pub fn full_paths() {
    with_again(|s| s.act(AppAction::FullPaths));
}

pub fn selected(which: Which, row: Option<usize>) {
    with(|s| match which {
        Which::Rows => s.act(AppAction::Select(row)),
        Which::Copies => s.act(AppAction::SelectCopy(row)),
    });
}

pub fn activated(which: Which) {
    with(|s| match which {
        Which::Rows => s.act(AppAction::Activate),
        Which::Copies => s.act(AppAction::ActivateCopy),
    });
}

pub fn sort(column: usize) {
    with(|s| s.act(AppAction::Sort(column)));
}

pub fn picked(row: usize) {
    with_again(|s| s.act(AppAction::Pick(row)));
}

pub fn context(which: Which, from: &gtk::Widget, x: f64, y: f64) {
    with(|s| {
        let point = graphene::Point::new(x as f32, y as f32);
        if let Some(at) = from.compute_point(&s.window, &point) {
            s.pointer.set((at.x() as i32, at.y() as i32));
        }
        if s.view().files.is_some() {
            let copy = which == Which::Copies;
            s.act(AppAction::Context { copy });
        }
    });
}

/// A menu that a button asks for opens below it.
pub fn point_below(button: &gtk::Widget) {
    with(|s| {
        let below = graphene::Point::new(0.0, button.height() as f32);
        if let Some(at) = button.compute_point(&s.window, &below) {
            s.pointer.set((at.x() as i32, at.y() as i32));
        }
    });
}

pub fn folder_picked(folder: Option<PathBuf>) {
    let Some(s) = state() else { return };
    let many = || s.view().screen.as_ref().map_or(0, |s| s.lines.len());
    let before = many();
    s.act(AppAction::FolderPicked(folder));
    if many() > before {
        // It comes last and is to be seen, once the list has its new height.
        let scroll = s.scroll.vadjustment();
        glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || {
            scroll.set_value(scroll.upper());
        });
    }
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
    let plain = |report: &nasdedup_controller::table::Table| {
        let cell = report.rows.get(row).and_then(|r| r.cells.get(column));
        CellText {
            text: cell.map_or(String::new(), |c| c.text(&s.locale)),
            color: None,
        }
    };
    match (&view.files, which) {
        (Some(files), Which::Copies) => plain(&files.copies),
        (None, Which::Copies) => CellText::default(),
        (None, Which::Rows) => plain(&view.table),
        (Some(_), Which::Rows) => {
            let file = s.app.try_borrow().ok().and_then(|a| a.file_row(row));
            file.map_or_else(CellText::default, |f| {
                let cell = f.cells.get(column);
                CellText {
                    text: cell.map_or(String::new(), |c| c.text(&s.locale)),
                    color: (column == 0).then(|| f.kind.color()),
                }
            })
        }
    }
}

// --- drawing by hand --------------------------------------------------------

pub fn set_source(cr: &gtk::cairo::Context, (r, g, b): (u8, u8, u8)) {
    let part = |c: u8| f64::from(c) / 255.0;
    cr.set_source_rgb(part(r), part(g), part(b));
}

/// Says which colour is which type.
pub fn square() -> gtk::DrawingArea {
    gtk::DrawingArea::builder()
        .content_width(12)
        .content_height(12)
        .valign(gtk::Align::Center)
        .build()
}

pub fn paint(square: &gtk::Widget, color: (u8, u8, u8)) {
    if let Some(area) = square.downcast_ref::<gtk::DrawingArea>() {
        area.set_draw_func(move |_, cr, w, h| {
            set_source(cr, color);
            cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
            let _ = cr.fill();
        });
    }
}

// --- the window -------------------------------------------------------------

pub fn run() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(ID).build();
    app.connect_startup(|_| {
        let scheme = match std::env::var("NASDEDUP_THEME").as_deref() {
            Ok("dark") => adw::ColorScheme::ForceDark,
            Ok("light") => adw::ColorScheme::ForceLight,
            _ => return,
        };
        adw::StyleManager::default().set_color_scheme(scheme);
    });
    app.connect_activate(|app| {
        // Started again, it shows the window that is there.
        let s = state().unwrap_or_else(|| {
            let s = Rc::new(State::new(app));
            STATE.with(|to| to.replace(Some(Rc::clone(&s))));
            s.draw();
            s
        });
        s.window.present();
    });
    // The arguments are not GTK's.
    let code = app.run_with_args::<&str>(&[]);
    STATE.with(|s| s.replace(None));
    code
}

fn text(classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(classes.to_vec())
        .build()
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

fn margins(widget: &impl IsA<gtk::Widget>, side: i32, top: i32, bottom: i32) {
    widget.set_margin_start(side);
    widget.set_margin_end(side);
    widget.set_margin_top(top);
    widget.set_margin_bottom(bottom);
}

fn page_list() -> gtk::ListBox {
    let nav = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Browse)
        .css_classes(["navigation-sidebar"])
        .build();
    for page in Page::ALL {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&gtk::Image::from_icon_name(icon(page)));
        row.append(&gtk::Label::new(Some(page.title())));
        nav.append(&row);
    }
    nav.connect_row_selected(|_, row| {
        let page = row.and_then(|r| Page::ALL.get(r.index() as usize));
        if let Some(page) = page {
            with(|s| s.act(AppAction::Open(*page)));
        }
    });
    nav
}

impl State {
    fn new(app: &adw::Application) -> State {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("NasDedup")
            .icon_name(ID)
            .default_width(1120)
            .default_height(740)
            .build();
        window.set_size_request(720, 480);

        // The table is on one face or the other, never on both.
        let list = Table::new(Which::Rows, "Report");
        let empty = gtk::Label::builder()
            .css_classes(["dim-label"])
            .wrap(true)
            .build();
        let report = gtk::Stack::builder().vexpand(true).build();
        report.add_child(&list.scroll);
        report.add_child(&empty);

        // The pages.
        let nav = page_list();
        let side = gtk::ScrolledWindow::builder()
            .child(&nav)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let page_title = text(&["title-2"]);
        let page_about = text(&["dim-label"]);
        let commands = wrap::wrapping(6);
        let head = column(6);
        margins(&head, 18, 12, 10);
        head.append(&page_title);
        head.append(&page_about);
        head.append(&commands);
        let page_table = column(0);
        page_table.append(&head);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&side)
            .content(&page_table)
            .min_sidebar_width(200.0)
            .max_sidebar_width(230.0)
            .build();

        // The simple screens.
        let title = text(&["title-1"]);
        let about = text(&["dim-label"]);
        let big = text(&["title-1", "numeric"]);
        let lines = Lines::new();
        // Room for the shadow around the list.
        margins(&lines.list, 2, 2, 2);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&lines.list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        let around = Around::new();
        let copies = Table::new(Which::Copies, "Copies of the selected file");
        copies.scroll.set_height_request(140);
        let foot = wrap::wrapping(8);
        let screen_table = column(14);
        margins(&screen_table, 24, 28, 20);
        for part in [&title, &about, &big] {
            screen_table.append(part);
        }
        screen_table.append(&around.widget);
        screen_table.append(&scroll);
        screen_table.append(&copies.scroll);
        screen_table.append(&foot);
        let clamp = adw::Clamp::builder().child(&screen_table).build();

        let faces = gtk::Stack::new();
        faces.add_child(&clamp);
        faces.add_child(&split);

        let status = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::Middle)
            .css_classes(["dim-label", "caption"])
            .build();
        let busy = gtk::Spinner::new();
        let below = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        margins(&below, 14, 6, 6);
        below.append(&status);
        below.append(&busy);

        let whole = adw::ToolbarView::new();
        whole.add_top_bar(&adw::HeaderBar::new());
        whole.set_content(Some(&faces));
        whole.add_bottom_bar(&below);
        whole.set_bottom_bar_style(adw::ToolbarStyle::RaisedBorder);
        window.set_content(Some(&whole));

        window.connect_close_request(|_| {
            let ending = state().is_none_or(|s| s.ending.get());
            if ending {
                return glib::Propagation::Proceed;
            }
            // Once GTK is done asking, since the answer may be a dialog.
            glib::idle_add_local_once(|| act(AppAction::Close));
            glib::Propagation::Stop
        });
        shortcuts(&window);

        let app = AppController::new(Arc::new(Wake::default()), database(), VERSION);
        let view = Rc::new(app.view());
        State {
            window,
            faces,
            nav,
            page_title,
            page_about,
            commands,
            buttons: RefCell::default(),
            report,
            page_table,
            screen_table,
            list,
            empty,
            clamp,
            title,
            about,
            big,
            lines,
            scroll,
            around,
            copies,
            foot,
            status,
            busy,
            app: RefCell::new(app),
            view: RefCell::new(view),
            columns_of: Cell::new(None),
            drawing: Cell::new(false),
            ending: Cell::new(false),
            pointer: Cell::new((0, 0)),
            locale: UserLocale::new(),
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

    fn carry_out(&self, effects: Vec<AppEffect>) {
        let over = &self.window;
        for effect in effects {
            match effect {
                AppEffect::Redraw => self.draw(),
                AppEffect::PickFolder { title } => dialogs::pick_folder(over, title),
                AppEffect::Alert { title, text } => dialogs::alert(over, &title, &text),
                AppEffect::Menu(labels) => dialogs::menu(over, &labels, self.pointer.get()),
                AppEffect::Look(what) => look::show(over, &what),
                AppEffect::OpenFile(path) => dialogs::open_file(over, &path),
                AppEffect::Reveal(path) => dialogs::reveal(over, &path),
                AppEffect::CopyText(text) => over.clipboard().set_text(&text),
                AppEffect::OpenPage(address) => dialogs::open_page(over, &address),
                AppEffect::AllowAccess => {}
                AppEffect::Ask {
                    title,
                    text,
                    choices,
                    default,
                } => dialogs::ask(over, &title, &text, &choices, default),
                AppEffect::Quit => {
                    self.ending.set(true);
                    self.window.close();
                }
            }
        }
    }

    // --- drawing ----------------------------------------------------------

    /// Make every widget show the controller's view.
    fn draw(&self) {
        let view = Rc::new(self.app.borrow().view());
        let before = self.view.replace(Rc::clone(&view));
        let was = self.drawing.replace(true);

        match &view.screen {
            Some(screen) => self.draw_screen(screen),
            None => self.draw_page(&view),
        }
        self.status.set_text(&view.status);
        self.status.set_tooltip_text(Some(&view.status));
        self.busy.set_spinning(view.busy);
        self.draw_table(&view, &before);

        let title = |v: &View| v.screen.as_ref().map(|s| s.title.clone());
        if title(&before) != title(&view) {
            self.scroll.vadjustment().set_value(0.0);
            if let Some(field) = self.lines.field().filter(|_| view.screen.is_some()) {
                field.grab_focus();
            }
        }
        self.drawing.set(was);
    }

    /// Have the table on this face.
    fn report_on(&self, face: &gtk::Box, after: &gtk::Widget) {
        let there = self.report.parent();
        if there.as_ref() == Some(face.upcast_ref()) {
            return;
        }
        if let Some(old) = there.and_downcast::<gtk::Box>() {
            old.remove(&self.report);
        }
        face.insert_child_after(&self.report, Some(after));
    }

    fn draw_page(&self, view: &View) {
        if let Some(split) = self.faces.last_child() {
            self.faces.set_visible_child(&split);
        }
        if let Some(head) = self.page_table.first_child() {
            self.report_on(&self.page_table, &head);
        }
        self.report.set_visible(true);
        let page = Page::ALL.iter().position(|p| *p == view.page).unwrap_or(0);
        self.nav
            .select_row(self.nav.row_at_index(page as i32).as_ref());
        self.page_title.set_text(view.page.title());
        self.page_about.set_text(view.about);
        self.draw_buttons(&view.buttons);
    }

    fn draw_buttons(&self, wanted: &[Button]) {
        let same = {
            let now = self.buttons.borrow();
            now.len() == wanted.len() && now.iter().zip(wanted).all(|((c, _), w)| *c == w.command)
        };
        if !same {
            wrap::clear(&self.commands);
            let mut made = Vec::new();
            for b in wanted {
                let command = b.command;
                let widget: gtk::Widget = match b.ticked {
                    Some(_) => {
                        let tick = gtk::CheckButton::new();
                        tick.connect_toggled(move |_| {
                            with_again(|s| s.act(AppAction::Command(command)));
                        });
                        tick.upcast()
                    }
                    None => {
                        let button = gtk::Button::new();
                        button.connect_clicked(move |b| {
                            point_below(b.upcast_ref());
                            with(|s| s.act(AppAction::Command(command)));
                        });
                        button.upcast()
                    }
                };
                widget.set_widget_name(command.id());
                self.commands.append(&widget);
                made.push((command, widget));
            }
            self.buttons.replace(made);
        }
        for (b, (_, widget)) in wanted.iter().zip(self.buttons.borrow().iter()) {
            widget.set_sensitive(b.enabled);
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                button.set_label(b.label);
            } else if let Some(tick) = widget.downcast_ref::<gtk::CheckButton>() {
                tick.set_label(Some(b.label));
                tick.set_active(b.ticked == Some(true));
            }
        }
    }

    fn draw_screen(&self, s: &Screen) {
        self.faces.set_visible_child(&self.clamp);
        let widest = if s.table { i32::MAX / 4 } else { WIDEST };
        self.clamp.set_maximum_size(widest);
        self.clamp.set_tightening_threshold(widest);
        self.title.set_text(&s.title);
        self.about.set_text(&s.about);
        self.about.set_visible(!s.about.is_empty());
        self.big.set_text(s.big.as_deref().unwrap_or_default());
        self.big.set_visible(s.big.is_some());
        self.lines.draw(&s.lines);
        self.scroll.set_visible(!s.lines.is_empty());
        self.report_on(&self.screen_table, self.scroll.upcast_ref());
        self.report.set_visible(s.table);

        // As many as are wanted, of which those that stay keep the keyboard.
        let mut next = self.foot.first_child();
        for (i, b) in s.buttons.iter().enumerate() {
            let button = match next.take().and_downcast::<gtk::Button>() {
                Some(button) => button,
                None => {
                    let button = gtk::Button::builder().width_request(100).build();
                    button.connect_clicked(move |b| {
                        point_below(b.upcast_ref());
                        with(|s| s.act(AppAction::Press(i)));
                    });
                    self.foot.append(&button);
                    button
                }
            };
            button.set_label(b.label);
            button.set_sensitive(b.enabled);
            if b.primary {
                button.add_css_class("suggested-action");
                self.window.set_default_widget(Some(&button));
            } else {
                button.remove_css_class("suggested-action");
            }
            next = button.next_sibling();
        }
        while let Some(extra) = next {
            next = extra.next_sibling();
            self.foot.remove(&extra);
        }
    }

    fn draw_table(&self, view: &View, before: &View) {
        let files = view.files.as_ref();
        self.around.draw(files);
        self.copies.scroll.set_visible(files.is_some());
        let wanted = Some((view.listing, files.is_some_and(|f| f.can_pick)));
        let new_page = self.columns_of.get() != wanted;
        if new_page {
            let ticks = files.is_some_and(|f| f.can_pick);
            self.list.set_columns(&view.table, ticks);
            if let Some(f) = files {
                self.copies.set_columns(&f.copies, false);
            }
            self.columns_of.set(wanted);
        }
        self.list.set_sort(view.sort);
        let count = files.map_or(view.table.rows.len(), |f| f.count);
        let version = |v: &View| v.files.as_ref().map(|f| f.version);
        if new_page || before.table != view.table || version(before) != version(view) {
            self.list.reload(count, new_page);
        }
        self.list
            .select(files.map_or(view.selected, |f| f.selected));
        if let Some(f) = files {
            self.copies.reload(f.copies.rows.len(), false);
            self.copies.select(f.copy);
        }
        self.empty.set_text(view.empty);
        if count == 0 && !view.empty.is_empty() {
            self.report.set_visible_child(&self.empty);
        } else {
            self.report.set_visible_child(&self.list.scroll);
        }
    }
}

/// Offer key presses to the controller's key table.
fn shortcuts(window: &adw::ApplicationWindow) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let over = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, held| {
        // A dialog over the window has keys of its own.
        let covered = over.upgrade().is_some_and(|w| w.visible_dialog().is_some());
        let ctrl = held.contains(gdk::ModifierType::CONTROL_MASK);
        let key = match key {
            gdk::Key::F5 => Some(Key::F5),
            gdk::Key::Escape => Some(Key::Escape),
            k if ctrl => k.to_unicode().map(|c| Key::Primary(c.to_ascii_uppercase())),
            _ => None,
        };
        let ours = key.filter(|k| !covered && KEYS.iter().any(|(known, _)| known == k));
        match ours {
            Some(key) => {
                with(|s| s.act(AppAction::Key(key)));
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    });
    window.add_controller(keys);
}
