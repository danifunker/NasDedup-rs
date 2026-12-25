//! Two files beside each other, with the picture itself, or the preview the desktop made of a film or
//! song. What the user presses goes back to the controller.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use nasdedup_controller::app::beside::{Look, LookFile, Looked};
use nasdedup_controller::app::AppAction;

use crate::{dialogs, window};

pub fn show(over: &adw::ApplicationWindow, look: &Look) {
    let dialog = adw::Dialog::builder()
        .title(&look.title)
        .content_width(1000)
        .content_height(640)
        .build();
    let say = {
        let dialog = dialog.downgrade();
        move |what: Looked| {
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            window::act(AppAction::Looked(what));
        }
    };
    let columns = gtk::Box::builder()
        .spacing(20)
        .homogeneous(true)
        .vexpand(true)
        .build();
    for (i, f) in look.files.iter().enumerate() {
        columns.append(&column(over, f, i, say.clone()));
    }
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_start(20)
        .margin_end(20)
        .margin_bottom(20)
        .build();
    body.append(&columns);
    if look.question {
        let both = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for (label, what) in [
            ("The same", Looked::Same),
            ("Not the same", Looked::Different),
        ] {
            let button = gtk::Button::with_label(label);
            let say = say.clone();
            button.connect_clicked(move |_| say(what));
            both.append(&button);
        }
        body.append(&both);
    }
    let scroll = gtk::ScrolledWindow::builder().child(&body).build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&scroll));
    dialog.set_child(Some(&view));
    dialog.present(Some(over));
}

fn column(
    over: &adw::ApplicationWindow,
    f: &LookFile,
    at: usize,
    say: impl Fn(Looked) + 'static,
) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let label = |text: &str, classes: &[&str]| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .tooltip_text(text)
            .css_classes(classes.to_vec())
            .build()
    };
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .vexpand(true)
        .build();
    let note = gtk::Label::builder()
        .label("Loading...")
        .css_classes(["dim-label"])
        .vexpand(true)
        .build();
    let frame = gtk::Stack::new();
    frame.add_child(&note);
    frame.add_child(&picture);
    frame.set_height_request(220);
    column.append(&frame);
    let path = f.reveal.clone();
    glib::spawn_future_local(async move {
        let made = match path {
            Some(path) => gio::spawn_blocking(move || preview(&path)).await,
            None => Ok(None),
        };
        match made.ok().flatten() {
            Some(texture) => {
                picture.set_paintable(Some(&texture));
                frame.set_visible_child(&picture);
            }
            None => note.set_text("No preview"),
        }
    });

    let name = match f.best {
        true => format!("{} (best)", f.name),
        false => f.name.clone(),
    };
    column.append(&label(&name, &["title-4"]));
    let facts = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(4)
        .build();
    for (row, (what, value)) in f.facts.iter().enumerate() {
        facts.attach(&label(what, &["dim-label"]), 0, row as i32, 1, 1);
        facts.attach(&label(value, &[]), 1, row as i32, 1, 1);
    }
    column.append(&facts);
    let shown = label(&f.shown, &["dim-label"]);
    shown.set_wrap(true);
    shown.set_wrap_mode(pango::WrapMode::WordChar);
    shown.set_lines(2);
    column.append(&shown);

    let buttons = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .halign(gtk::Align::Start)
        .column_spacing(8)
        .build();
    let add = |label: &str, pressed: Box<dyn Fn()>| {
        let button = gtk::Button::with_label(label);
        button.connect_clicked(move |_| pressed());
        buttons.append(&button);
    };
    if let Some(path) = f.open.clone() {
        let over = over.clone();
        add(f.verb, Box::new(move || dialogs::open_file(&over, &path)));
    }
    if let Some(path) = f.reveal.clone() {
        let over = over.clone();
        let show = move || dialogs::reveal(&over, &path);
        add("Show in folder", Box::new(show));
    }
    if f.can_pick {
        let pick = move || say(Looked::Pick(at));
        add("Put on cleanup list", Box::new(pick));
    }
    column.append(&buttons);
    column
}

/// The file itself when it is a picture, else what the file manager made of it.
fn preview(path: &Path) -> Option<gdk::Texture> {
    let file = gio::File::for_path(path);
    let what = "standard::content-type,thumbnail::path";
    let info = file.query_info(what, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE);
    let info = info.ok()?;
    let kind = info.content_type();
    if kind.is_some_and(|k| k.starts_with("image/")) {
        if let Ok(texture) = gdk::Texture::from_file(&file) {
            return Some(texture);
        }
    }
    let made = info.attribute_byte_string("thumbnail::path")?;
    gdk::Texture::from_filename(PathBuf::from(made.as_str())).ok()
}
