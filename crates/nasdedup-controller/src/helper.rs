//! Every program that scans is also its own archive helper: it starts a second,
//! confined copy of itself (`nasdedup_core::helper`), so there is nothing extra to
//! install or to mismatch.

use std::path::Path;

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
