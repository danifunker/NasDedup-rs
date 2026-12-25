//! What is around the list of files: the bar of types with a tick box for each, and the filters.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use nasdedup_controller::app::{FileKind, FilesView, SIZES};

use crate::window;

type Shares = Rc<RefCell<Vec<(u64, (u8, u8, u8))>>>;

pub struct Around {
    pub widget: gtk::Box,
    bar: gtk::DrawingArea,
    shares: Shares,
    kinds: gtk::FlowBox,
    boxes: RefCell<Vec<(FileKind, gtk::CheckButton)>>,
    filter: gtk::SearchEntry,
    sizes: gtk::DropDown,
    full: gtk::CheckButton,
    quiet: Rc<Cell<bool>>,
}

impl Around {
    pub fn new() -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let bar = gtk::DrawingArea::builder().content_height(12).build();
        let shares = Shares::default();
        let drawn = Rc::clone(&shares);
        bar.set_draw_func(move |_, cr, width, height| {
            let shares = drawn.borrow();
            let all: u64 = shares.iter().map(|s| s.0).sum();
            let (mut from, mut sum) = (0.0, 0);
            for (bytes, color) in shares.iter() {
                sum += bytes;
                let to = f64::from(width) * (sum as f64 / all.max(1) as f64);
                let to = to.max(from + 2.0);
                window::set_source(cr, *color);
                cr.rectangle(from, 0.0, to - from, f64::from(height));
                let _ = cr.fill();
                from = to;
            }
        });
        let kinds = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(FileKind::ALL.len() as u32)
            .column_spacing(12)
            .halign(gtk::Align::Start)
            .build();
        let filter = gtk::SearchEntry::builder()
            .placeholder_text("Filter by name or folder")
            .width_request(280)
            .build();
        let labels: Vec<&str> = SIZES.iter().map(|(label, _)| *label).collect();
        let sizes = gtk::DropDown::from_strings(&labels);
        sizes.update_property(&[gtk::accessible::Property::Label("Smallest size")]);
        let full = gtk::CheckButton::with_label("Full paths");
        let filters = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        filters.append(&filter);
        filters.append(&sizes);
        filters.append(&full);
        widget.append(&bar);
        widget.append(&kinds);
        widget.append(&filters);

        let quiet = Rc::new(Cell::new(false));
        filter.connect_search_changed(|f| window::filtered(f.text().to_string()));
        let still = Rc::clone(&quiet);
        sizes.connect_selected_notify(move |s| {
            if !still.get() {
                window::least_size(s.selected() as usize);
            }
        });
        let still = Rc::clone(&quiet);
        full.connect_toggled(move |_| {
            if !still.get() {
                window::full_paths();
            }
        });
        Around {
            widget,
            bar,
            shares,
            kinds,
            boxes: RefCell::default(),
            filter,
            sizes,
            full,
            quiet,
        }
    }

    pub fn draw(&self, files: Option<&FilesView>) {
        self.widget.set_visible(files.is_some());
        let Some(f) = files else { return };
        let was = self.quiet.replace(true);
        let same = {
            let now = self.boxes.borrow();
            now.len() == f.kinds.len() && now.iter().zip(&f.kinds).all(|(b, k)| b.0 == k.kind)
        };
        if !same {
            self.kinds.remove_all();
            let mut boxes = Vec::new();
            for (i, k) in f.kinds.iter().enumerate() {
                let tick = gtk::CheckButton::new();
                let still = Rc::clone(&self.quiet);
                tick.connect_toggled(move |_| {
                    if !still.get() {
                        window::kind(i);
                    }
                });
                let square = window::square();
                window::paint(square.upcast_ref(), k.kind.color());
                let both = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                both.append(&square);
                both.append(&tick);
                self.kinds.append(&both);
                boxes.push((k.kind, tick));
            }
            self.boxes.replace(boxes);
        }
        for (k, (_, tick)) in f.kinds.iter().zip(self.boxes.borrow().iter()) {
            tick.set_label(Some(&k.label));
            tick.set_active(k.shown);
        }
        let shown = f.kinds.iter().filter(|k| k.shown);
        self.shares
            .replace(shown.map(|k| (k.bytes, k.kind.color())).collect());
        self.bar.queue_draw();
        if self.filter.text() != f.filter.as_str() {
            self.filter.set_text(&f.filter);
        }
        self.sizes.set_selected(f.least as u32);
        self.full.set_active(f.full_paths);
        self.quiet.set(was);
    }
}
