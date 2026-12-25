//! The lines of a simple screen as a list of rows, each with at most one control.

use std::cell::RefCell;
use std::mem::discriminant;

use adw::prelude::*;
use gtk::pango;
use nasdedup_controller::app::{Control, Line};

use crate::window;

struct Row {
    row: adw::ActionRow,
    amount: gtk::Label,
    control: Option<gtk::Widget>,
}

pub struct Lines {
    pub list: gtk::ListBox,
    rows: RefCell<Vec<Row>>,
    shown: RefCell<Vec<Line>>,
}

impl Lines {
    pub fn new() -> Self {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        Lines {
            list,
            rows: RefCell::default(),
            shown: RefCell::default(),
        }
    }

    /// Show these lines. Rows with the same kinds of control stay, and keep the keyboard.
    pub fn draw(&self, lines: &[Line]) {
        let same = {
            let now = self.shown.borrow();
            let kind = |l: &Line| discriminant(&l.control);
            now.len() == lines.len() && now.iter().zip(lines).all(|(a, b)| kind(a) == kind(b))
        };
        if !same {
            self.list.remove_all();
            let mut first = None;
            let rows = lines.iter().enumerate();
            let rows: Vec<Row> = rows.map(|(i, l)| new_row(i, l, &mut first)).collect();
            for r in &rows {
                self.list.append(&r.row);
            }
            self.rows.replace(rows);
        }
        for (r, l) in self.rows.borrow().iter().zip(lines) {
            update(r, l);
        }
        self.list.set_visible(!lines.is_empty());
        self.shown.replace(lines.to_vec());
    }

    /// Where something is typed, if this screen has that.
    pub fn field(&self) -> Option<gtk::Entry> {
        let rows = self.rows.borrow();
        let mut fields = rows.iter().filter_map(|r| r.control.as_ref());
        fields.find_map(|c| c.downcast_ref::<gtk::Entry>().cloned())
    }
}

/// `first` is the first of the choices, which the others belong to.
fn new_row(at: usize, l: &Line, first: &mut Option<gtk::CheckButton>) -> Row {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title_lines(1)
        .subtitle_lines(2)
        .build();
    let amount = gtk::Label::builder()
        .css_classes(["numeric"])
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&amount);
    let control: Option<gtk::Widget> = match &l.control {
        Control::Nothing => None,
        Control::Button(_) => {
            let button = gtk::Button::builder()
                .valign(gtk::Align::Center)
                .width_request(100)
                .build();
            button.connect_clicked(move |b| {
                window::point_below(b.upcast_ref());
                window::line(at);
            });
            row.add_suffix(&button);
            Some(button.upcast())
        }
        Control::Tick(_) => {
            let tick = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            tick.connect_toggled(move |_| window::line(at));
            row.add_prefix(&tick);
            Some(tick.upcast())
        }
        Control::Choice(_) => {
            let choice = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            match first {
                Some(first) => choice.set_group(Some(first)),
                None => *first = Some(choice.clone()),
            }
            choice.connect_toggled(move |c| {
                if c.is_active() {
                    window::line(at);
                }
            });
            row.add_prefix(&choice);
            Some(choice.upcast())
        }
        Control::Field(_) => {
            let field = gtk::Entry::builder()
                .valign(gtk::Align::Center)
                .width_chars(30)
                .activates_default(true)
                .build();
            field.connect_changed(|f| window::typed(f.text().to_string()));
            row.add_suffix(&field);
            Some(field.upcast())
        }
    };
    // A press anywhere on the row is one on its box.
    if let Some(c) = control.as_ref().filter(|c| !c.is::<gtk::Button>()) {
        row.set_activatable_widget(Some(c));
    }
    Row {
        row,
        amount,
        control,
    }
}

fn update(r: &Row, l: &Line) {
    r.row.set_title(&l.title);
    r.row.set_subtitle(&l.detail);
    r.amount.set_text(&l.amount);
    r.amount.set_visible(!l.amount.is_empty());
    r.amount.set_ellipsize(pango::EllipsizeMode::None);
    let Some(control) = &r.control else { return };
    let name = gtk::accessible::Property::Label(&l.title);
    match &l.control {
        Control::Nothing => {}
        Control::Button(label) => {
            if let Some(b) = control.downcast_ref::<gtk::Button>() {
                b.set_label(label);
                let whole = format!("{label}: {}", l.title);
                b.update_property(&[gtk::accessible::Property::Label(&whole)]);
            }
        }
        Control::Tick(on) | Control::Choice(on) => {
            if let Some(b) = control.downcast_ref::<gtk::CheckButton>() {
                b.set_active(*on);
                b.update_property(&[name]);
            }
        }
        Control::Field(text) => {
            if let Some(f) = control.downcast_ref::<gtk::Entry>() {
                // A blind change moves the caret while somebody types.
                if f.text() != text.as_str() {
                    f.set_text(text);
                }
                f.update_property(&[name]);
            }
        }
    }
}
