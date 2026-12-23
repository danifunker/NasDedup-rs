//! The NasDedup hub: the one program on the NAS.
//!
//! It has two jobs, and either can be left out:
//!
//! - **Its own files.** With `--shares` or `--scan`, `serve` scans the disks of the machine it
//!   runs on every day, looks for copies and writes a report. It is the same
//!   scanner every computer runs, with a database of its own (`NASDEDUP_DB`), so the
//!   hub will take it in like any other machine's.
//! - **Everybody else's.** Receiving the other computers' indexes, and the console: milestones
//!   5 and 7 (docs/PLAN.md). Not built yet; until then `serve` needs something to scan.
//!
//! The commands that read and mark the local index are the agent's own, so the container
//! needs no second program.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nasdedup_agent::cli::logging::GlobalFlags;
use nasdedup_agent::cli::output::OutputFormat;
use nasdedup_agent::cli::verbs::{compare, mark, service, show};
use nasdedup_agent::cli::{exit, logging, output};
use nasdedup_controller::{Failure, FailureKind};
use nasdedup_core::Db;

#[derive(Parser, Debug)]
#[command(
    name = "nasdedup-hub",
    version = nasdedup_agent::cli::APP_VERSION,
    about = "NasDedup hub: scans the NAS it runs on; later the central index and console",
    disable_help_subcommand = true,
    arg_required_else_help = true
)]
struct Cli {
    #[command(flatten)]
    globals: GlobalFlags,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the hub. With --shares or --scan it scans this machine's own files
    /// every day and writes a report. Reads only. Receiving other computers'
    /// indexes is not built yet.
    Serve(ServeArgs),

    /// Read the index of this machine's own files: copies, past scans, errors.
    Show {
        #[command(subcommand)]
        cmd: show::ShowCommand,
    },

    /// Compare files of the same size now, instead of waiting for the next round.
    Compare(compare::CompareArgs),

    /// Mark a volume or folder of this machine, for one as the reference set.
    Mark(mark::MarkArgs),

    /// Create the central database, or bring an existing one to this build's schema.
    Migrate {
        /// The central index. In the container this lives on the data volume.
        #[arg(
            long,
            value_name = "FILE",
            env = "NASDEDUP_HUB_DB",
            default_value = "/data/hub.db"
        )]
        hub_db: PathBuf,
    },
}

#[derive(Args, Debug)]
struct ServeArgs {
    /// Scan every folder directly inside this one, such as the shares of a NAS's volume.
    /// It is listed again every day, so new ones are found. Folders whose name
    /// begins with @ or # (a Synology's own) are left out, and so is the folder of
    /// the database. See --exclude for others. Give it once for each volume.
    #[arg(long, value_name = "DIR")]
    shares: Vec<PathBuf>,

    /// Scan this folder. Give it once for each.
    #[arg(long, value_name = "DIR")]
    scan: Vec<PathBuf>,

    #[command(flatten)]
    schedule: service::ScheduleArgs,
}

#[derive(serde::Serialize)]
struct Migrated {
    database: String,
    schema_version: u32,
}

fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Command::Serve(args) => serve(&cli.globals, args),
        Command::Show { cmd } => show::run(&cli.globals, cmd),
        Command::Compare(args) => compare::run(&cli.globals, args),
        Command::Mark(args) => mark::run(&cli.globals, args),
        Command::Migrate { hub_db } => {
            Db::open(&hub_db)?;
            let (path, version) = (hub_db.display(), nasdedup_core::db::SCHEMA_VERSION);
            match cli.globals.format {
                OutputFormat::Json => {
                    let result = Migrated {
                        database: path.to_string(),
                        schema_version: version,
                    };
                    output::emit_envelope(&result, exit::SUCCESS)?;
                }
                OutputFormat::Text => println!("{path} is at schema version {version}"),
            }
            Ok(exit::SUCCESS)
        }
    }
}

fn serve(globals: &GlobalFlags, args: ServeArgs) -> Result<i32> {
    let mut nothing = (args.shares.is_empty() && args.scan.is_empty()).then(|| {
        "receiving other computers' indexes is not built yet, so there is nothing to \
         do; name this machine's own files with --shares or --scan"
            .to_string()
    });
    for folder in &args.shares {
        // Later rounds may find it empty; at the start that is a mistake in the setup.
        if !any_folder_in(folder)? {
            nothing = Some(format!("there is no folder in {}", folder.display()));
        }
    }
    if let Some(why) = nothing {
        return Err(exit::from_failure(Failure::new(
            FailureKind::BadRequest,
            why,
        )));
    }
    let db = std::path::absolute(globals.db_path())?;
    let own = db.parent().map(Path::to_path_buf);
    let what = service::What {
        paths: args.scan,
        shares: args.shares,
        own_folders: own.into_iter().collect(),
    };
    service::run_schedule(globals, what, args.schedule, false)
}

fn any_folder_in(folder: &Path) -> Result<bool> {
    let list = || format!("listing {}", folder.display());
    let entries =
        std::fs::read_dir(folder).map_err(|e| exit::from_failure(Failure::from_io(&e, &list())))?;
    for entry in entries {
        if entry
            .with_context(list)?
            .file_type()
            .with_context(list)?
            .is_dir()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn main() {
    // The scanner starts this program again as its confined archive reader.
    nasdedup_controller::helper::run_if_helper();
    let cli = Cli::parse();
    output::record_active_format(cli.globals.format);
    logging::init(&cli.globals);
    let code = run(cli).unwrap_or_else(|e| {
        output::emit_error_envelope_for(&e);
        eprintln!("error: {e:#}");
        exit::code_for(&e)
    });
    std::process::exit(code);
}
