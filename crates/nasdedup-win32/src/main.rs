//! NasDedup's native Windows app: a view over `nasdedup_controller::app`.
//!
//! Nothing here decides anything. It draws the controller's view with the
//! system's own controls, turns input into actions and carries out effects.
//! `window` is the main window, `theme` the light and dark colours, `dialogs`
//! the system dialogs, `look` two files beside each other, `text` numbers and dates in the user's format.
//!
//! `NASDEDUP_DB` names another database, as it does for the command line, and
//! `NASDEDUP_THEME` (`light` or `dark`) overrides the system's app theme.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod look;
#[cfg(windows)]
mod scroll;
#[cfg(windows)]
mod text;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    nasdedup_controller::helper::run_if_helper();
    if std::env::args().nth(1).as_deref() == Some(nasdedup_controller::background::ARGUMENT) {
        let done = nasdedup_controller::background::run(
            &window::database(),
            window::VERSION,
            &|| false,
            &mut |_| {},
        );
        std::process::exit(i32::from(done.is_err()));
    }
    if let Err(e) = window::run() {
        dialogs::fatal(&e.to_string());
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("nasdedup-app is the Windows app; use the nasdedup command here.");
    std::process::exit(1);
}
