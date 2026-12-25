//! The app is its own archive helper, like the command line (docs/security.md, layer 3).
#![cfg(all(target_os = "linux", feature = "app"))]

use std::path::Path;

#[test]
fn the_app_starts_as_a_confined_helper() {
    nasdedup_controller::helper::check(Path::new(env!("CARGO_BIN_EXE_nasdedup-gtk"))).unwrap();
}
