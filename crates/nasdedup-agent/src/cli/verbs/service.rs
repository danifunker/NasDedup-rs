//! `nasdedup service --path DIR ... --at HH:MM` - scan on a schedule. On the machine that
//! runs the hub, `nasdedup-hub serve` does the same with the same options.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use clap::Args;
use nasdedup_controller::control::Control;
use nasdedup_controller::scan::{RulesChoice, ScanRequest};
pub use nasdedup_controller::service::AfterRound;
use nasdedup_controller::service::{
    ServiceAction, ServiceController, ServiceEffect, ServiceRequest, TimeOfDay,
};
use nasdedup_controller::{CompareOptions, SyncMarks, Verify};
use serde::Serialize;

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, OutputFormat};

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

    /// Scan names, sizes and dates only. What --confirm and --everything read later is also
    /// opened: archives, disk images, songs, videos and pictures.
    #[arg(long)]
    pub quick: bool,

    /// After the scans, look for likely copies, as `nasdedup compare` does.
    #[arg(long)]
    pub compare: bool,

    /// And read likely copies in full, to be certain of them.
    #[arg(long, requires = "compare")]
    pub confirm: bool,

    /// And then all other files, over as many rounds as it takes, so that whatever comes later
    /// can be compared for certain at once.
    #[arg(long, requires = "confirm")]
    pub everything: bool,

    /// Read no further file in full after this time; the next round goes on. Files
    /// being read are finished, and a scan is never stopped.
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

    /// Read files again at night, so that all come by once in this many days, and
    /// report those that were damaged on the disk. 0 for never. The hub with its
    /// web pages does it in 30 days unless told otherwise, all else only when told.
    #[arg(long, value_name = "DAYS")]
    pub recheck: Option<u32>,

    /// Write report.html and duplicates.csv into this folder after each round. It
    /// cannot be inside a folder that is scanned.
    #[arg(long, value_name = "DIR")]
    pub report: Option<PathBuf>,

    /// Rules file, as for `scan`.
    #[arg(long, value_name = "FILE")]
    pub rules: Option<PathBuf>,

    /// Leave this folder or file out, besides what the rules leave out. Give it once
    /// for each. A name or part of a path (cache, homes/*/tmp) is left out wherever
    /// it is, a full path only there. `*` and `?` stand for any characters of
    /// one name. What was recorded of it leaves the reports; no file is touched.
    #[arg(long, value_name = "NAME|PATH")]
    pub exclude: Vec<String>,

    /// Compete with other programs for the CPU and the disk.
    #[arg(long)]
    pub full_speed: bool,
}

/// What a run came to, for a script. Without `--once` that is known when it is stopped.
#[derive(Serialize)]
struct Outcome {
    problems: u64,
    stopped: bool,
    log: Vec<String>,
}

pub fn run(globals: &GlobalFlags, args: ServiceArgs) -> Result<i32> {
    let what = What {
        paths: args.paths,
        shares: Vec::new(),
        own_folders: Vec::new(),
        after_round: None,
        say: print,
    };
    run_schedule(globals, what, args.schedule, args.once, None)
}

/// The folders to scan, whichever way they were named.
#[derive(Debug)]
pub struct What {
    pub paths: Vec<PathBuf>,
    /// Scan every folder directly inside these.
    pub shares: Vec<PathBuf>,
    /// Folders this program writes to.
    pub own_folders: Vec<PathBuf>,
    /// What the hub does with what a round found.
    pub after_round: Option<AfterRound>,
    /// Where a line of the log goes: the time, and what is said.
    pub say: fn(&str, &str),
}

/// Onto the screen, and nowhere else.
pub fn print(at: &str, text: &str) {
    println!("{at}  {text}");
}

/// How a round scans one folder.
pub fn request_for(path: PathBuf, db: &Path, own: &[PathBuf], args: &ScheduleArgs) -> ScanRequest {
    ScanRequest {
        path,
        db: db.to_path_buf(),
        rules: args
            .rules
            .clone()
            .map_or(RulesChoice::Builtin, RulesChoice::File),
        exclude: args.exclude.clone(),
        own_folders: own.to_vec(),
        // The hub has the originals of what other computers sync.
        marks: SyncMarks::Ignore,
        verify: Verify::None,
        threads: 0,
        full_speed: args.full_speed,
        quick: args.quick,
        volume_id: None,
        agent_version: env!("APP_VERSION").to_string(),
    }
}

pub fn run_schedule(
    globals: &GlobalFlags,
    what: What,
    args: ScheduleArgs,
    once: bool,
    control: Option<Arc<Control>>,
) -> Result<i32> {
    let db = globals.db_path();
    let scan = |path: PathBuf| request_for(path, &db, &what.own_folders, &args);
    if let (Some(control), Some(days)) = (&control, args.recheck) {
        control.give_recheck(days);
    }
    let request = ServiceRequest {
        scans: what.paths.iter().cloned().map(scan).collect(),
        shares: what.shares.iter().cloned().map(scan).collect(),
        db: db.clone(),
        at: args.at,
        until: args.until,
        once,
        compare: args.compare.then(|| CompareOptions {
            confirm: args.confirm,
            everything: args.everything,
            min_size: args.min_size.saturating_mul(1 << 20),
            threads: 0,
            low_priority: !args.full_speed,
        }),
        recheck: args.recheck,
        report: args.report,
        control,
        after_round: what.after_round,
    };
    let waker = Waker::new();
    let mut controller = ServiceController::new(waker.clone());
    let start = ServiceAction::Start(Box::new(request));
    let json = globals.format == OutputFormat::Json;
    let mut log = Vec::new();
    let each = |effect| match effect {
        ServiceEffect::Said(line) => {
            let at = line.at.to_string();
            if json {
                let line = format!("{at}  {}", line.text);
                log::info!("{line}");
                log.push(line);
            } else {
                (what.say)(&at, &line.text);
            }
            None
        }
        last => Some(last),
    };
    let end = drive::run_until(&mut controller, &waker, start, ServiceAction::Cancel, each);
    let (problems, stopped) = match end {
        ServiceEffect::Ended { problems, stopped } => (problems, stopped),
        ServiceEffect::Failed(failure) => return Err(exit::from_failure(failure)),
        ServiceEffect::Said(_) => unreachable!("handled on the way"),
    };
    let code = match (once, stopped, problems) {
        // Being stopped is how a service ends.
        (false, ..) => exit::SUCCESS,
        (true, true, _) => exit::SIGINT,
        (true, false, 0) => exit::SUCCESS,
        (true, false, _) => exit::COMPLETED_WITH_ERRORS,
    };
    if json {
        let outcome = Outcome {
            problems,
            stopped,
            log,
        };
        emit_envelope(&outcome, code)?;
    }
    Ok(code)
}
