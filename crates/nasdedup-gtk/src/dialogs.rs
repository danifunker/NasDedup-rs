//! The desktop's own dialogs, and what it opens for us. Each answers later, through the window.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use nasdedup_controller::app::AppAction;

use crate::window;

pub fn pick_folder(over: &adw::ApplicationWindow, title: &str) {
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .accept_label("Choose")
        .modal(true)
        .build();
    dialog.select_folder(Some(over), gio::Cancellable::NONE, |picked| {
        // Cancelling is reported as an error and is not one.
        let folder = picked.ok().and_then(|f| f.path());
        window::folder_picked(folder);
    });
}

pub fn alert(over: &adw::ApplicationWindow, title: &str, text: &str) {
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    dialog.add_response("ok", "OK");
    dialog.present(Some(over));
}

/// Ask a question with a button for each choice.
pub fn ask(
    over: &adw::ApplicationWindow,
    title: &str,
    text: &str,
    choices: &[&str],
    default: usize,
) {
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    for (i, choice) in choices.iter().enumerate() {
        dialog.add_response(&i.to_string(), &choice.replace('_', "__"));
    }
    dialog.set_default_response(Some(&default.to_string()));
    dialog.set_close_response("none");
    dialog.connect_response(None, |_, answer| {
        window::act(AppAction::Answer(answer.parse().ok()));
    });
    dialog.present(Some(over));
}

/// Open a web page in the user's browser. Nothing but a web address is opened.
pub fn open_page(over: &adw::ApplicationWindow, address: &str) {
    if !(address.starts_with("http://") || address.starts_with("https://")) {
        return;
    }
    let (parent, shown) = (over.clone(), address.to_string());
    let launcher = gtk::UriLauncher::new(address);
    launcher.launch(Some(over), gio::Cancellable::NONE, move |done| {
        if done.is_err() {
            let text = format!("Open it in your browser: {shown}");
            alert(&parent, "The page could not be opened", &text);
        }
    });
}

/// Show a file in its folder.
pub fn reveal(over: &adw::ApplicationWindow, path: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    launcher.open_containing_folder(Some(over), gio::Cancellable::NONE, |_| {});
}

/// Open a file with the program the user has for it.
pub fn open_file(over: &adw::ApplicationWindow, path: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let parent = over.clone();
    launcher.launch(Some(over), gio::Cancellable::NONE, move |done| {
        // One the user turned away from says so too.
        let failed = done
            .err()
            .filter(|e| !e.matches(gtk::DialogError::Dismissed));
        if let Some(e) = failed {
            alert(&parent, "The file could not be opened", e.message());
        }
    });
}

/// A menu at that place of the window.
pub fn menu(over: &adw::ApplicationWindow, labels: &[String], (x, y): (i32, i32)) {
    let lines = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder()
        .child(&lines)
        .has_arrow(false)
        .halign(gtk::Align::Start)
        .pointing_to(&gdk::Rectangle::new(x, y, 1, 1))
        .css_classes(["menu"])
        .build();
    let chosen = Rc::new(Cell::new(None));
    for (i, label) in labels.iter().enumerate() {
        let text = gtk::Label::builder().label(label).xalign(0.0).build();
        let button = gtk::Button::builder()
            .child(&text)
            .css_classes(["flat"])
            .build();
        let (chosen, popover) = (Rc::clone(&chosen), popover.downgrade());
        button.connect_clicked(move |_| {
            chosen.set(Some(i));
            if let Some(p) = popover.upgrade() {
                p.popdown();
            }
        });
        lines.append(&button);
    }
    popover.set_parent(over);
    popover.connect_closed(move |p| {
        let (p, chosen) = (p.clone(), chosen.get());
        // Once GTK is done closing it.
        glib::idle_add_local_once(move || {
            p.unparent();
            window::act(AppAction::Menu(chosen));
        });
    });
    popover.popup();
}
