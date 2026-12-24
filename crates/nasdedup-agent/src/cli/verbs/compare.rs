//! `nasdedup compare [--confirm]` - find copies without reading everything. Files are
//! only looked at when another in the index has the same size.

use anyhow::Result;
use clap::Args;
use nasdedup_controller::compare::{CompareAction, CompareController, CompareEffect};
use nasdedup_controller::{CompareOptions, CompareReport};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, format_size, OutputFormat};

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Then read likely copies in full, to be certain of them. That can take
    /// long: run it without this first, and it says how much there is to read.
    #[arg(long)]
    pub confirm: bool,

    /// And then all other files, so that whatever comes later can be compared for certain at once.
    #[arg(long, requires = "confirm")]
    pub everything: bool,

    /// Leave files smaller than this many MiB alone. Folders that hold such
    /// files are then not compared as a whole.
    #[arg(
        long,
        value_name = "MIB",
        default_value_t = 0,
        hide_default_value = true
    )]
    pub min_size: u64,

    /// Reading threads. Default: the CPU count, at most 4. More can help with a
    /// network share.
    #[arg(long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub threads: usize,

    /// Compete with other programs for the CPU and the disk.
    #[arg(long)]
    pub full_speed: bool,
}

pub fn run(globals: &GlobalFlags, args: CompareArgs) -> Result<i32> {
    let options = CompareOptions {
        confirm: args.confirm,
        everything: args.everything,
        min_size: args.min_size.saturating_mul(1 << 20),
        threads: args.threads,
        low_priority: !args.full_speed,
    };
    let waker = Waker::new();
    let mut controller = CompareController::new(waker.clone());
    let start = CompareAction::Start {
        db: globals.db_path(),
        options,
    };
    match drive::run_cancellable(&mut controller, &waker, start, CompareAction::Cancel) {
        CompareEffect::Finished(report) => {
            let code = if !report.completed {
                exit::SIGINT
            } else if report.errors > 0 {
                exit::COMPLETED_WITH_ERRORS
            } else {
                exit::SUCCESS
            };
            match globals.format {
                OutputFormat::Json => emit_envelope(&report, code)?,
                OutputFormat::Text => print_text(&report),
            }
            Ok(code)
        }
        CompareEffect::Failed(failure) => Err(exit::from_failure(failure)),
        CompareEffect::AlreadyRunning | CompareEffect::Rechecked(_) => {
            unreachable!("this process starts one run")
        }
    }
}

fn print_text(r: &CompareReport) {
    println!(
        "{} files have the size of another one and were not compared yet",
        r.candidates
    );
    println!(
        "  sampled {}, read in full {}; {} read",
        r.sampled,
        r.hashed,
        format_size(r.read_bytes)
    );
    if r.unconfirmed > 0 {
        println!(
            "  {} files are likely copies; reading them in full takes {} (compare --confirm)",
            r.unconfirmed,
            format_size(r.unconfirmed_bytes)
        );
    } else {
        println!("  no likely copies are left to confirm");
    }
    if r.not_connected > 0 {
        println!(
            "  {} are on volumes that are not connected",
            r.not_connected
        );
    }
    if r.changed > 0 {
        println!(
            "  {} are gone or changed; scan again to see them",
            r.changed
        );
    }
    if !r.completed {
        println!("  Stopped early: what was done is kept, and the next run carries on from it");
    }
    if r.errors > 0 {
        println!("  Warning: {} files could not be read", r.errors);
        for e in &r.first_errors {
            println!("    {} {}", e.path, e.message);
        }
    }
}
