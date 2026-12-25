//! The menu bar. The shortcuts are the controller's; the rest is what every Mac app has.

use nasdedup_controller::app::{Command, Key, KEYS};
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};

use crate::ui::{ns, target};
use crate::window::TAG_KEYS;

fn item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str) -> Retained<NSMenuItem> {
    // SAFETY: a plain item whose action goes to whatever has the keyboard.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &ns(title),
            Some(action),
            &ns(key),
        )
    }
}

fn title(command: Command) -> &'static str {
    match command {
        Command::ScanFolder => "Scan Folder...",
        Command::Refresh => "Refresh",
        Command::Stop => "Stop",
        other => other.id(),
    }
}

/// An item for a key of the controller's table.
fn ours(mtm: MainThreadMarker, at: usize) -> Option<Retained<NSMenuItem>> {
    let (key, command) = KEYS[at];
    let (letter, modifiers) = match key {
        Key::Primary(c) => (c.to_ascii_lowercase(), NSEventModifierFlags::Command),
        Key::Escape => ('\u{1b}', NSEventModifierFlags::empty()),
        // Macs have no use for it: Refresh is there with Cmd-R.
        Key::F5 => return None,
    };
    let it = item(mtm, title(command), sel!(act:), &letter.to_string());
    it.setKeyEquivalentModifierMask(modifiers);
    it.setTag(TAG_KEYS + at as isize);
    // SAFETY: the target is never dropped.
    unsafe { it.setTarget(Some(&target(mtm))) };
    Some(it)
}

pub fn build(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let bar = NSMenu::new(mtm);
    let sep = || NSMenuItem::separatorItem(mtm);
    let with = |it: Retained<NSMenuItem>, more: NSEventModifierFlags| {
        it.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | more);
        it
    };
    let add = |title: &str, items: Vec<Retained<NSMenuItem>>| {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &ns(title));
        for it in items {
            menu.addItem(&it);
        }
        let top = NSMenuItem::new(mtm);
        top.setSubmenu(Some(&menu));
        bar.addItem(&top);
        menu
    };
    let about = sel!(orderFrontStandardAboutPanel:);
    add(
        "NasDedup",
        vec![
            item(mtm, "About NasDedup", about, ""),
            sep(),
            item(mtm, "Hide NasDedup", sel!(hide:), "h"),
            with(
                item(mtm, "Hide Others", sel!(hideOtherApplications:), "h"),
                NSEventModifierFlags::Option,
            ),
            item(mtm, "Show All", sel!(unhideAllApplications:), ""),
            sep(),
            item(mtm, "Quit NasDedup", sel!(terminate:), "q"),
        ],
    );
    let mut file: Vec<_> = (0..KEYS.len()).filter_map(|at| ours(mtm, at)).collect();
    file.push(sep());
    file.push(item(mtm, "Close Window", sel!(performClose:), "w"));
    add("File", file);
    add(
        "Edit",
        vec![
            item(mtm, "Undo", sel!(undo:), "z"),
            with(
                item(mtm, "Redo", sel!(redo:), "z"),
                NSEventModifierFlags::Shift,
            ),
            sep(),
            item(mtm, "Cut", sel!(cut:), "x"),
            item(mtm, "Copy", sel!(copy:), "c"),
            item(mtm, "Paste", sel!(paste:), "v"),
            item(mtm, "Select All", sel!(selectAll:), "a"),
        ],
    );
    let window = add(
        "Window",
        vec![
            item(mtm, "Minimize", sel!(performMiniaturize:), "m"),
            item(mtm, "Zoom", sel!(performZoom:), ""),
        ],
    );
    app.setMainMenu(Some(&bar));
    app.setWindowsMenu(Some(&window));
}
