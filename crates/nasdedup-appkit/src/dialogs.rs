//! The system's own dialogs, and what it opens for us.

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSEvent, NSMenu, NSMenuItem,
    NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSPasteboard, NSPasteboardTypeString,
    NSWindow, NSWorkspace,
};
use objc2_foundation::{NSArray, NSURL};

use crate::ui::{ns, target};
use crate::window::TAG_MENU;

fn url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&ns(&path.to_string_lossy()))
}

/// The folder the user picked, or `None` when they cancelled.
pub fn pick_folder(mtm: MainThreadMarker, title: &str) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setMessage(Some(&ns(title)));
    panel.setPrompt(Some(&ns("Choose")));
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let path = panel.URLs().firstObject()?.path()?;
    Some(PathBuf::from(path.to_string()))
}

fn new_alert(mtm: MainThreadMarker, title: &str, text: &str) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&ns(title));
    alert.setInformativeText(&ns(text));
    alert
}

pub fn alert(mtm: MainThreadMarker, title: &str, text: &str) {
    let alert = new_alert(mtm, title, text);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.addButtonWithTitle(&ns("OK"));
    alert.runModal();
}

/// Ask a question with a button for each choice. The place of the one pressed, or `None` when
/// the dialog was dismissed.
pub fn ask(
    mtm: MainThreadMarker,
    title: &str,
    text: &str,
    choices: &[&str],
    default: usize,
) -> Option<usize> {
    let alert = new_alert(mtm, title, text);
    for (i, choice) in choices.iter().enumerate() {
        let button = alert.addButtonWithTitle(&ns(choice));
        // Return is the first one's unless told otherwise.
        button.setKeyEquivalent(&ns(match (i == default, *choice) {
            (true, _) => "\r",
            (_, "Cancel") => "\u{1b}",
            _ => "",
        }));
    }
    let pressed = alert.runModal();
    if pressed == NSModalResponseCancel {
        return None;
    }
    let place = usize::try_from(pressed - NSAlertFirstButtonReturn).ok()?;
    (place < choices.len()).then_some(place)
}

/// Open a web page in the user's browser. Nothing but a web address is opened.
pub fn open_page(address: &str) -> bool {
    if !(address.starts_with("http://") || address.starts_with("https://")) {
        return false;
    }
    let url = NSURL::URLWithString(&ns(address));
    url.is_some_and(|u| NSWorkspace::sharedWorkspace().openURL(&u))
}

/// Show Full Disk Access in System Settings.
pub fn open_access() {
    let pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
    if let Some(url) = NSURL::URLWithString(&ns(pane)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Show a file in the Finder.
pub fn reveal(path: &Path) {
    let files = NSArray::from_retained_slice(&[url(path)]);
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&files);
}

/// Open a file with the program the user has for it.
pub fn open_file(path: &Path) {
    NSWorkspace::sharedWorkspace().openURL(&url(path));
}

pub fn copy_text(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    // SAFETY: a constant of AppKit.
    board.setString_forType(&ns(text), unsafe { NSPasteboardTypeString });
}

/// A menu at the mouse. Which line was chosen comes by its number, before this returns.
pub fn menu(mtm: MainThreadMarker, labels: &[String]) {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for (i, label) in labels.iter().enumerate() {
        // SAFETY: a plain item; the target is never dropped.
        let item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &ns(label),
                Some(sel!(act:)),
                &ns(""),
            );
            item.setTarget(Some(&target(mtm)));
            item
        };
        item.setTag(TAG_MENU + i as isize);
        menu.addItem(&item);
    }
    menu.popUpMenuPositioningItem_atLocation_inView(None, NSEvent::mouseLocation(), None);
}

/// Show a window that takes everything until it is closed.
pub fn run_modal(mtm: MainThreadMarker, window: &NSWindow) {
    NSApplication::sharedApplication(mtm).runModalForWindow(window);
}
