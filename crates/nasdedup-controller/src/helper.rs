//! Every program that scans is also its own archive helper: it starts a second,
//! confined copy of itself (`nasdedup_core::helper`), so there is nothing extra to
//! install or to mismatch.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Result};
use nasdedup_core::helper::{helper_main, probe, Escapes, Launch, Probe, HELPER_ARG};
use nasdedup_core::rules::Limits;

/// Become the helper when this process was started as one, and never return. A shell calls
/// this first of all in `main`; one that does not cannot open archives.
pub fn run_if_helper() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == HELPER_ARG)
    {
        helper_main(nasdedup_handlers::registry(&[]));
    }
}

/// The program to start as the confined helper. A Mac app cannot be its own: what it is linked with
/// wants more of the system at its start than a confined process has. The command is beside it.
pub fn program() -> PathBuf {
    let own = std::env::current_exe().unwrap_or_default();
    choose(std::env::consts::OS, own, &|p| p.exists())
}

fn choose(os: &str, own: PathBuf, there: &dyn Fn(&Path) -> bool) -> PathBuf {
    let name = own.file_stem().unwrap_or_default().to_string_lossy();
    let command = own.with_file_name("nasdedup");
    match os == "macos" && name.starts_with("nasdedup-app") && there(&command) {
        true => command,
        false => own,
    }
}

/// Start `program` as a helper, and make sure it is confined: it may not read the program's
/// own file. For the tests of each shell, whose programs start up differently.
#[doc(hidden)]
pub fn check(program: &Path) -> Result<()> {
    let own = program.to_string_lossy().into_owned();
    let attempt = Probe {
        read: vec![own.clone()],
        write: format!("{own}.new"),
        run: own,
        connect: String::new(),
    };
    let limits = Limits::default();
    let (escapes, _) = probe(&Launch::new(program.into()), &limits, attempt)?;
    ensure!(escapes == Escapes::default(), "it got out: {escapes:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/security.md, layer 3: the Mac app opens archives through the command beside it.
    #[test]
    fn a_mac_app_has_the_command_for_its_helper() {
        let of = |os, own: &str, there: bool| choose(os, Path::new("bin").join(own), &|_| there);
        let bin = |name: &str| Path::new("bin").join(name);
        assert_eq!(of("macos", "nasdedup-app", true), bin("nasdedup"));
        assert_eq!(of("macos", "nasdedup-app", false), bin("nasdedup-app"));
        assert_eq!(of("macos", "nasdedup", true), bin("nasdedup"));
        assert_eq!(of("linux", "nasdedup-app", true), bin("nasdedup-app"));
    }
}
