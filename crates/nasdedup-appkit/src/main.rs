//! NasDedup's native Mac app: AppKit over `nasdedup_controller::app`, as nasdedup-win32 is Win32.
//!
//! It decides nothing. A label, a column, a shortcut or an enabled state belongs in the controller,
//! so the Windows and Linux apps have it too (CONTRIBUTING.md § Controllers).
//!
//! `NASDEDUP_DB` names another database, as it does for the command line, and
//! `NASDEDUP_THEME` (`light` or `dark`) overrides the system's appearance.

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod dialogs;
#[cfg(target_os = "macos")]
mod look;
#[cfg(target_os = "macos")]
mod menu;
#[cfg(target_os = "macos")]
mod table;
#[cfg(target_os = "macos")]
mod text;
#[cfg(target_os = "macos")]
mod ui;
#[cfg(target_os = "macos")]
mod window;

#[cfg(target_os = "macos")]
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
    app::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("nasdedup-appkit is the Mac app; use the nasdedup command here.");
    std::process::exit(1);
}
