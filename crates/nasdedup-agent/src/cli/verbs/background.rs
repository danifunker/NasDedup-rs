//! `nasdedup background {on|off|status|run}` - check every day while no window is open.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::Subcommand;
use nasdedup_controller::background;
use nasdedup_controller::service::TimeOfDay;
use serde::Serialize;

use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, OutputFormat};
use crate::cli::APP_VERSION;

#[derive(Debug, Subcommand)]
pub enum BackgroundCommand {
    /// Start it now and whenever you sign in.
    On {
        /// A folder to check, in place of those chosen before. Give it once for each.
        #[arg(long = "path", value_name = "DIR")]
        paths: Vec<PathBuf>,
        /// When to check, every day. One that was missed is made up for.
        #[arg(long, value_name = "HH:MM")]
        at: Option<TimeOfDay>,
    },
    /// End it, and do not start it any more.
    Off,
    /// Say whether it is on, and what it checks.
    Status,
    /// Be that program. This is what the system starts; it ends when it is turned off.
    Run,
}

#[derive(Serialize)]
struct Status {
    on: bool,
    folders: Vec<PathBuf>,
}

pub fn run(globals: &GlobalFlags, cmd: BackgroundCommand) -> Result<i32> {
    let db = globals.db_path();
    let db = std::path::absolute(&db).unwrap_or(db);
    match cmd {
        BackgroundCommand::On { paths, at } => {
            background::turn_on(&db, &paths, at).map_err(exit::from_failure)?;
        }
        BackgroundCommand::Off => background::turn_off(&db).map_err(exit::from_failure)?,
        BackgroundCommand::Status => {}
        BackgroundCommand::Run => {
            static STOP: AtomicBool = AtomicBool::new(false);
            // A second one would only be the first again.
            let _ = ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed));
            let stopped = || STOP.load(Ordering::Relaxed);
            let mut log = |line: String| println!("{line}");
            let ran = background::run(&db, APP_VERSION, &stopped, &mut log);
            if !ran.map_err(exit::from_failure)? {
                println!("it runs already");
            }
            return Ok(exit::SUCCESS);
        }
    }
    let status = Status {
        on: background::is_on(&db),
        folders: background::folders(&db),
    };
    if globals.format == OutputFormat::Json {
        emit_envelope(&status, exit::SUCCESS)?;
        return Ok(exit::SUCCESS);
    }
    println!(
        "checking in the background is {}",
        if status.on { "on" } else { "off" }
    );
    for f in &status.folders {
        println!("  {}", f.display());
    }
    Ok(exit::SUCCESS)
}
