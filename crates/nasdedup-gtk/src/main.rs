//! NasDedup's native Linux app: GTK 4 and libadwaita over `nasdedup_controller::app`, as
//! nasdedup-win32 is Win32.
//!
//! It decides nothing. A label, a column, a shortcut or an enabled state belongs in the controller,
//! so the Windows and Mac apps have it too (CONTRIBUTING.md § Controllers).
//!
//! `NASDEDUP_DB` names another database, as it does for the command line, and
//! `NASDEDUP_THEME` (`light` or `dark`) overrides the desktop's preference.
//!
//! It is only there with the feature `app`, since GTK is a library of the system.

#[cfg(all(target_os = "linux", feature = "app"))]
mod dialogs;
#[cfg(all(target_os = "linux", feature = "app"))]
mod files;
#[cfg(all(target_os = "linux", feature = "app"))]
mod look;
#[cfg(all(target_os = "linux", feature = "app"))]
mod screen;
#[cfg(all(target_os = "linux", feature = "app"))]
mod table;
#[cfg(all(target_os = "linux", feature = "app"))]
mod text;
#[cfg(all(target_os = "linux", feature = "app"))]
mod window;
#[cfg(all(target_os = "linux", feature = "app"))]
mod wrap;

#[cfg(all(target_os = "linux", feature = "app"))]
fn main() -> gtk::glib::ExitCode {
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
    window::run()
}

#[cfg(not(all(target_os = "linux", feature = "app")))]
fn main() {
    eprintln!(
        "nasdedup-gtk is the Linux app, built with --features app; use the nasdedup command here."
    );
    std::process::exit(1);
}
