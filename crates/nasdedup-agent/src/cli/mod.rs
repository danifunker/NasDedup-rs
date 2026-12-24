//! Command-line surface for the NasDedup agent (`nasdedup`).
//!
//! The grammar is flat verbs, one module each under `verbs/`, as in
//! rusty-backup's `rb-cli`: `scan` does the work, `show` reads the database,
//! `mark` records what only the user knows about a volume.
//! Every verb takes the global flags in [`logging::GlobalFlags`] (`--format`,
//! `--db`, `--log-level`). A handler returns the process exit code so a scan
//! that finished with unreadable paths can report 6 without being an error.
//!
//! Phases 1 and 2 have no verb that modifies a scanned file. `restore` and the
//! plan verbs arrive with phase 3.

use anyhow::Result;
use clap::{Parser, Subcommand};

pub mod drive;
pub mod exit;
pub mod logging;
pub mod output;
pub mod verbs;

/// The version of this build; the hub, which is built with it, has the same.
pub const APP_VERSION: &str = env!("APP_VERSION");

#[derive(Parser, Debug)]
#[command(
    name = "nasdedup",
    version = APP_VERSION,
    about = "Index files across machines and a NAS to find duplicates and near-duplicates",
    disable_help_subcommand = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(flatten)]
    pub globals: logging::GlobalFlags,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Scan a folder into the agent's database. A repeat scan is a delta: only
    /// new and changed files are read, renames keep their hash, and missing
    /// files are marked deleted (rows are never removed). Reads only; nothing
    /// under PATH is modified.
    Scan(verbs::scan::ScanArgs),

    /// Find copies without reading everything: files that have the same size as
    /// another are compared by three small samples, and with --confirm in full.
    /// Works on what was scanned before, also at level 1. Reads only.
    Compare(verbs::compare::CompareArgs),

    /// Read files again whose contents are known, to find those that were damaged on
    /// the disk: changed though nobody wrote to them, or unreadable. Reports only.
    Recheck(verbs::recheck::RecheckArgs),

    /// Say whether a volume is always connected (permanent) or comes and goes
    /// (removable, the default), and which volumes or folders are the reference
    /// set, where the copies that count are kept. Changes the agent's database
    /// only.
    Mark(verbs::mark::MarkArgs),

    /// Scan on a schedule and write a report: the one command a NAS container or
    /// a background service runs. Reads only.
    Service(verbs::service::ServiceArgs),

    /// Check chosen folders every day without a window, from when you sign in. It uses the same
    /// folders, database and hub as the app, and needs no administrator. Reads only.
    Background {
        #[command(subcommand)]
        cmd: verbs::background::BackgroundCommand,
    },

    /// Join the hub on your NAS, and send it this computer's index, so that copies on two computers
    /// are found.
    Hub {
        #[command(subcommand)]
        cmd: verbs::hub::HubCommand,
    },

    /// Read the agent's database: past scans, the paths a scan could not read,
    /// the volumes it knows, and the scan rules in force.
    Show {
        #[command(subcommand)]
        cmd: verbs::show::ShowCommand,
    },
}

/// Run the parsed command. `Ok` carries the exit code.
pub fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Command::Scan(args) => verbs::scan::run(&cli.globals, args),
        Command::Compare(args) => verbs::compare::run(&cli.globals, args),
        Command::Recheck(args) => verbs::recheck::run(&cli.globals, args),
        Command::Mark(args) => verbs::mark::run(&cli.globals, args),
        Command::Service(args) => verbs::service::run(&cli.globals, args),
        Command::Background { cmd } => verbs::background::run(&cli.globals, cmd),
        Command::Hub { cmd } => verbs::hub::run(&cli.globals, cmd),
        Command::Show { cmd } => verbs::show::run(&cli.globals, cmd),
    }
}
