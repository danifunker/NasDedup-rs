//! `nasdedup recheck [--days N]` - read files again to find those the disk damaged.

use anyhow::Result;
use clap::Args;
use nasdedup_controller::compare::{CompareAction, CompareController, CompareEffect};
use nasdedup_controller::{RecheckOptions, RecheckReport};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, format_size, OutputFormat};

#[derive(Debug, Args)]
pub struct RecheckArgs {
    /// Read only the share of one day, when all files are to come by in this many.
    /// Those not read for the longest come first. Without it all are read now.
    #[arg(
        long,
        value_name = "DAYS",
        default_value_t = 0,
        hide_default_value = true
    )]
    pub days: u32,

    /// Reading threads. Default: the CPU count, at most 4.
    #[arg(long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub threads: usize,

    /// Compete with other programs for the CPU and the disk.
    #[arg(long)]
    pub full_speed: bool,
}

pub fn run(globals: &GlobalFlags, args: RecheckArgs) -> Result<i32> {
    let waker = Waker::new();
    let mut controller = CompareController::new(waker.clone());
    let start = CompareAction::Recheck {
        db: globals.db_path(),
        options: RecheckOptions {
            days: args.days,
            threads: args.threads,
            low_priority: !args.full_speed,
        },
    };
    match drive::run_cancellable(&mut controller, &waker, start, CompareAction::Cancel) {
        CompareEffect::Rechecked(report) => {
            let code = if !report.completed {
                exit::SIGINT
            } else if report.errors > 0 || !report.damaged.is_empty() {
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
        _ => unreachable!("this process starts one run"),
    }
}

fn print_text(r: &RecheckReport) {
    println!("{} files read again, {}", r.files, format_size(r.bytes));
    if r.passed_over > 0 {
        println!(
            "  {} changed, gone or not connected; scan again to see them",
            r.passed_over
        );
    }
    for (volume, path) in &r.damaged {
        println!("  Warning: {volume}/{path} is damaged");
    }
    match r.damaged.len() {
        0 => println!("  none is damaged"),
        n => println!("  {n} are damaged; `nasdedup show damaged` says where a good copy is"),
    }
    for e in &r.first_errors {
        println!("  Warning: {} could not be read: {}", e.path, e.message);
    }
    if !r.completed {
        println!("  Stopped early: what was read counts");
    }
}
