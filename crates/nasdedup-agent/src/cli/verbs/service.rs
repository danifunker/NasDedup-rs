//! `nasdedup service --path DIR ... --at HH:MM` - scan on a schedule. On the machine that
//! runs the hub, `nasdedup-hub serve` does the same with the same options.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use nasdedup_controller::scan::{RulesChoice, ScanRequest};
use nasdedup_controller::service::{
    ServiceAction, ServiceController, ServiceEffect, ServiceRequest, TimeOfDay,
};
use nasdedup_controller::{local_time, CompareOptions, Verify};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;

#[derive(Debug, Args)]
pub struct ServiceArgs {
    /// A folder to scan. Give it once for each.
    #[arg(long = "path", value_name = "DIR", required = true)]
    pub paths: Vec<PathBuf>,

    #[command(flatten)]
    pub schedule: ScheduleArgs,

    /// Do one round now and end.
    #[arg(long)]
    pub once: bool,
}

/// What a round does and when, for every program that runs one.
#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// When to start, every day, by this machine's clock. The first round starts
    /// at once, and so does one that was missed or cut off. A round runs until
    /// it is finished; times that pass meanwhile are skipped.
    #[arg(long, value_name = "HH:MM", default_value = "02:00")]
    pub at: TimeOfDay,

    /// Read names, sizes and dates only.
    #[arg(long)]
    pub quick: bool,

    /// After the scans, look for likely copies, as `nasdedup compare` does.
    #[arg(long)]
    pub compare: bool,

    /// And read likely copies in full, to be certain of them.
    #[arg(long, requires = "compare")]
    pub confirm: bool,

    /// Stop reading files in full at this time; the next round goes on. Never
    /// stops a scan.
    #[arg(long, value_name = "HH:MM", requires = "confirm")]
    pub until: Option<TimeOfDay>,

    /// Leave files smaller than this many MiB out of the comparison.
    #[arg(
        long,
        value_name = "MIB",
        default_value_t = 0,
        hide_default_value = true
    )]
    pub min_size: u64,

    /// Write report.html and duplicates.csv into this folder after each round. It
    /// cannot be inside a folder that is scanned.
    #[arg(long, value_name = "DIR")]
    pub report: Option<PathBuf>,

    /// Rules file, as for `scan`.
    #[arg(long, value_name = "FILE")]
    pub rules: Option<PathBuf>,

    /// Compete with other programs for the CPU and the disk.
    #[arg(long)]
    pub full_speed: bool,
}

pub fn run(globals: &GlobalFlags, args: ServiceArgs) -> Result<i32> {
    run_schedule(globals, args.paths, args.schedule, args.once)
}

pub fn run_schedule(
    globals: &GlobalFlags,
    paths: Vec<PathBuf>,
    args: ScheduleArgs,
    once: bool,
) -> Result<i32> {
    let db = globals.db_path();
    let scan = |path: PathBuf| ScanRequest {
        path,
        db: db.clone(),
        rules: args
            .rules
            .clone()
            .map_or(RulesChoice::Builtin, RulesChoice::File),
        verify: Verify::None,
        threads: 0,
        full_speed: args.full_speed,
        quick: args.quick,
        volume_id: None,
        agent_version: env!("APP_VERSION").to_string(),
    };
    let request = ServiceRequest {
        scans: paths.into_iter().map(scan).collect(),
        db: db.clone(),
        at: args.at,
        until: args.until,
        once,
        compare: args.compare.then(|| CompareOptions {
            confirm: args.confirm,
            min_size: args.min_size.saturating_mul(1 << 20),
            threads: 0,
            low_priority: !args.full_speed,
        }),
        report: args.report,
    };
    let waker = Waker::new();
    let mut controller = ServiceController::new(waker.clone());
    let start = ServiceAction::Start(Box::new(request));
    let each = |effect| match effect {
        ServiceEffect::Said(line) => {
            println!("{}  {line}", local_time());
            None
        }
        last => Some(last),
    };
    match drive::run_until(&mut controller, &waker, start, ServiceAction::Cancel, each) {
        ServiceEffect::Failed(failure) => Err(exit::from_failure(failure)),
        ServiceEffect::Ended { problems } if once && problems > 0 => {
            Ok(exit::COMPLETED_WITH_ERRORS)
        }
        _ => Ok(exit::SUCCESS),
    }
}
