//! A list as a `GtkColumnView`. It keeps no rows: the window is asked for a cell when the list shows
//! it, so a list of a million files costs no more than the rows on the screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::subclass::prelude::ObjectSubclassIsExt;
use gtk::{gdk, gio, glib, pango};
use nasdedup_controller::table::{Sort, Table as Report};

use crate::window;

mod imp {
    use std::cell::Cell;

    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use gtk::{gio, glib};

    /// So many rows, each of which is only its number.
    #[derive(Default)]
    pub struct Numbers(pub Cell<u32>);

    #[glib::object_subclass]
    impl ObjectSubclass for Numbers {
        const NAME: &'static str = "NasDedupNumbers";
        type Type = super::Numbers;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for Numbers {}

    impl ListModelImpl for Numbers {
        fn item_type(&self) -> glib::Type {
            glib::BoxedAnyObject::static_type()
        }

        fn n_items(&self) -> u32 {
            self.0.get()
        }

        fn item(&self, at: u32) -> Option<glib::Object> {
            (at < self.0.get()).then(|| glib::BoxedAnyObject::new(at).upcast())
        }
    }
}

glib::wrapper! {
    pub struct Numbers(ObjectSubclass<imp::Numbers>) @implements gio::ListModel;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Rows,
    Copies,
}

/// What a cell shows, and the colour of the square before it.
#[derive(Default)]
pub struct CellText {
    pub text: String,
    pub color: Option<(u8, u8, u8)>,
}

/// The cells on the screen, to ask for again when only what they say has changed.
type Bound = Rc<RefCell<Vec<(gtk::ListItem, Option<usize>)>>>;

pub struct Table {
    pub scroll: gtk::ScrolledWindow,
    pub view: gtk::ColumnView,
    which: Which,
    model: Numbers,
    selection: gtk::SingleSelection,
    ticks: gtk::ColumnViewColumn,
    bound: Bound,
    /// The window changes the list itself, which is no news to it.
    quiet: Rc<Cell<bool>>,
}

impl Table {
    pub fn new(which: Which, name: &str) -> Table {
        let model: Numbers = glib::Object::new();
        let selection = gtk::SingleSelection::builder()
            .model(&model)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let view = gtk::ColumnView::builder()
            .model(&selection)
            .reorderable(which == Which::Rows)
            .show_row_separators(false)
            .css_classes(["data-table"])
            .build();
        view.update_property(&[gtk::accessible::Property::Label(name)]);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&view)
            .hexpand(true)
            .build();
        let quiet = Rc::new(Cell::new(false));
        let bound = Bound::default();

        let still = Rc::clone(&quiet);
        selection.connect_selected_notify(move |s| {
            if !still.get() {
                let row = s.selected();
                let row = (row != gtk::INVALID_LIST_POSITION).then_some(row as usize);
                window::selected(which, row);
            }
        });
        view.connect_activate(move |_, _| window::activated(which));
        if which == Which::Rows {
            sorted_by_its_titles(&view, &quiet);
            ticked_by_space(&view, &selection);
        }
        let ticks = tick_column(&bound, &quiet);
        Table {
            scroll,
            view,
            which,
            model,
            selection,
            ticks,
            bound,
            quiet,
        }
    }

    fn quietly(&self, change: impl FnOnce()) {
        let was = self.quiet.replace(true);
        change();
        self.quiet.set(was);
    }

    /// The columns of a report, and boxes to tick before them.
    pub fn set_columns(&self, report: &Report, ticks: bool) {
        self.quietly(|| {
            let columns = self.view.columns();
            while let Some(old) = columns.item(0).and_downcast::<gtk::ColumnViewColumn>() {
                self.view.remove_column(&old);
            }
            self.bound.borrow_mut().clear();
            if ticks {
                self.view.append_column(&self.ticks);
            }
            let wide = report.columns.iter().rposition(|c| !c.right);
            let metrics = self.view.pango_context().metrics(None, None);
            let average = metrics.approximate_char_width() / pango::SCALE;
            let width = |characters: u16| i32::from(characters) * average + 18;
            for (i, c) in report.columns.iter().enumerate() {
                // Every column has a width, or one of long text is as wide as its longest cell.
                let column = gtk::ColumnViewColumn::builder()
                    .title(c.title)
                    .id(i.to_string())
                    .resizable(true)
                    .fixed_width(width(c.width))
                    .factory(&self.factory(i, c.right))
                    .build();
                // The last of text takes what is left, and on a narrow window the table scrolls.
                if wide == Some(i) {
                    column.set_fixed_width(width(c.width).min(160));
                    column.set_expand(true);
                }
                if self.which == Which::Rows {
                    // Only for its title to be pressed: the controller sorts.
                    let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
                    column.set_sorter(Some(&sorter));
                }
                self.view.append_column(&column);
            }
        });
    }

    fn factory(&self, column: usize, right: bool) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let which = self.which;
        let selection = self.selection.clone();
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let text = gtk::Label::builder()
                .xalign(if right { 1.0 } else { 0.0 })
                .hexpand(true)
                .ellipsize(pango::EllipsizeMode::Middle)
                .single_line_mode(true)
                .build();
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            cell.append(&window::square());
            cell.append(&text);
            let press = gtk::GestureClick::builder()
                .button(gdk::BUTTON_SECONDARY)
                .build();
            let (weak, selection) = (item.downgrade(), selection.clone());
            press.connect_pressed(move |g, _, x, y| {
                let Some(item) = weak.upgrade() else { return };
                selection.set_selected(item.position());
                if let Some(from) = g.widget() {
                    window::context(which, &from, x, y);
                }
            });
            cell.add_controller(press);
            item.set_child(Some(&cell));
        });
        let bound = Rc::clone(&self.bound);
        factory.connect_bind(move |_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                fill(which, item, column);
                bound.borrow_mut().push((item.clone(), Some(column)));
            }
        });
        forget_when_gone(&factory, &self.bound, Some(column));
        factory
    }

    pub fn set_sort(&self, sort: Option<Sort>) {
        let columns = self.view.columns();
        let mut columns = columns.iter::<gtk::ColumnViewColumn>().flatten();
        let by = sort.and_then(|s| {
            let id = s.column.to_string();
            let column = columns.find(|c| c.id().is_some_and(|i| i == id))?;
            Some((column, s.descending))
        });
        self.quietly(|| match by {
            Some((column, true)) => self
                .view
                .sort_by_column(Some(&column), gtk::SortType::Descending),
            Some((column, false)) => self
                .view
                .sort_by_column(Some(&column), gtk::SortType::Ascending),
            None => self.view.sort_by_column(None, gtk::SortType::Ascending),
        });
    }

    /// Ask for every row again; `top` begins at the first one, as another list does.
    pub fn reload(&self, count: usize, top: bool) {
        let count = u32::try_from(count).unwrap_or(u32::MAX - 1);
        let before = self.model.imp().0.get();
        if before == count && !top {
            // The items are taken out first: a changed box reports to the window.
            let shown = self.bound.borrow().clone();
            self.quietly(|| {
                for (item, column) in shown {
                    match column {
                        Some(column) => fill(self.which, &item, column),
                        None => fill_tick(&item),
                    }
                }
            });
            return;
        }
        self.quietly(|| {
            self.model.imp().0.set(count);
            self.model.items_changed(0, before, count);
            if top {
                self.scroll.vadjustment().set_value(0.0);
            }
        });
    }

    pub fn select(&self, row: Option<usize>) {
        let to = row.map_or(gtk::INVALID_LIST_POSITION, |r| r as u32);
        if self.selection.selected() == to {
            return;
        }
        self.quietly(|| self.selection.set_selected(to));
        if row.is_some() {
            self.view
                .scroll_to(to, None, gtk::ListScrollFlags::NONE, None);
        }
    }
}

/// A press on a title goes to the controller, which then says how the list is sorted.
fn sorted_by_its_titles(view: &gtk::ColumnView, quiet: &Rc<Cell<bool>>) {
    let Some(sorter) = view.sorter().and_downcast::<gtk::ColumnViewSorter>() else {
        return;
    };
    let quiet = Rc::clone(quiet);
    sorter.connect_changed(move |s, _| {
        let column = s.primary_sort_column().and_then(|c| c.id());
        let column = column.and_then(|id| id.parse::<usize>().ok());
        if let Some(column) = column.filter(|_| !quiet.get()) {
            // Once GTK is done with it, since the answer sorts again.
            glib::idle_add_local_once(move || window::sort(column));
        }
    });
}

fn ticked_by_space(view: &gtk::ColumnView, selection: &gtk::SingleSelection) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let selection = selection.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        let row = selection.selected();
        let ours = key == gdk::Key::space && window::can_pick();
        if ours && row != gtk::INVALID_LIST_POSITION {
            window::picked(row as usize);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    view.add_controller(keys);
}

fn tick_column(bound: &Bound, quiet: &Rc<Cell<bool>>) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    let still = Rc::clone(quiet);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let tick = gtk::CheckButton::new();
        let (weak, still) = (item.downgrade(), Rc::clone(&still));
        tick.connect_toggled(move |_| {
            if let Some(item) = weak.upgrade().filter(|_| !still.get()) {
                window::picked(item.position() as usize);
            }
        });
        item.set_child(Some(&tick));
    });
    let (shown, still) = (Rc::clone(bound), Rc::clone(quiet));
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let was = still.replace(true);
            fill_tick(item);
            still.set(was);
            shown.borrow_mut().push((item.clone(), None));
        }
    });
    forget_when_gone(&factory, bound, None);
    gtk::ColumnViewColumn::builder()
        .factory(&factory)
        .fixed_width(44)
        .build()
}

fn forget_when_gone(factory: &gtk::SignalListItemFactory, bound: &Bound, column: Option<usize>) {
    let bound = Rc::clone(bound);
    factory.connect_unbind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let same = |(i, c): &(gtk::ListItem, Option<usize>)| i == item && *c == column;
            bound.borrow_mut().retain(|b| !same(b));
        }
    });
}

fn fill(which: Which, item: &gtk::ListItem, column: usize) {
    let cell = window::cell(which, item.position() as usize, column);
    let Some(parts) = item.child() else { return };
    if let Some(square) = parts.first_child() {
        square.set_visible(cell.color.is_some());
        if let Some(color) = cell.color {
            window::paint(&square, color);
        }
    }
    if let Some(text) = parts.last_child().and_downcast::<gtk::Label>() {
        text.set_text(&cell.text);
        // The whole of it, where it is cut.
        let long = cell.text.chars().count() > 24;
        text.set_tooltip_text(long.then_some(cell.text.as_str()));
    }
}

fn fill_tick(item: &gtk::ListItem) {
    if let Some(tick) = item.child().and_downcast::<gtk::CheckButton>() {
        tick.set_active(window::is_picked(item.position() as usize));
    }
}
