//! The NasDedup hub: the one program on the NAS.
//!
//! It has two jobs, and either can be left out:
//!
//! - **Its own files.** With `--shares` or `--scan`, `serve` scans the disks of the machine it
//!   runs on every day, looks for copies and writes a report. It is the same
//!   scanner every computer runs, with a database of its own (`NASDEDUP_DB`), so the
//!   hub will take it in like any other machine's.
//! - **Everybody else's.** Receiving the other computers' indexes: milestone 5 (docs/PLAN.md).
//!   Not built yet; until then `serve` needs something to scan.
//!
//! `web` shows the index in a browser. It is a process of its own, so that the one that reads
//! the files needs no network and the one on the network sees no files.
//!
//! The commands that read and mark the local index are the agent's own, so the container
//! needs no second program.

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nasdedup_agent::cli::logging::GlobalFlags;
use nasdedup_agent::cli::output::OutputFormat;
use nasdedup_agent::cli::verbs::{compare, mark, service, show};
use nasdedup_agent::cli::{exit, logging, output};
use nasdedup_controller::{Failure, FailureKind};
use nasdedup_core::Db;

mod web;

#[derive(Parser, Debug)]
#[command(
    name = "nasdedup-hub",
    version = nasdedup_agent::cli::APP_VERSION,
    about = "NasDedup hub: scans the NAS it runs on and shows the index in a browser; later the central index",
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

    /// Show the index in a browser, to whoever signs in. Reads only. It speaks plain HTTP: put it
    /// behind a reverse proxy, or keep it on a network you trust.
    Web(WebArgs),

    /// Give an account of the web pages a new password, or make the account. Prints the password,
    /// unless you choose it yourself with --stdin.
    ResetPassword {
        /// The account.
        #[arg(value_name = "NAME", default_value = "admin")]
        user: String,

        /// Read the password from standard input instead of making one up.
        #[arg(long)]
        stdin: bool,

        /// Where the accounts are kept.
        #[arg(long, value_name = "FILE", env = "NASDEDUP_ACCOUNTS")]
        accounts: Option<PathBuf>,
    },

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

#[derive(Args, Debug)]
struct WebArgs {
    /// The address and port to answer on. In a container it has to be 0.0.0.0, and what is
    /// published decides who can reach it.
    #[arg(long, value_name = "ADDRESS", default_value = "127.0.0.1:8420")]
    listen: SocketAddr,

    /// People reach it over HTTPS, through a reverse proxy: their browsers then never send
    /// the sign-in over anything else.
    #[arg(long)]
    https: bool,

    /// What this NAS is called on the network, for paths as other computers write them. Without
    /// it, the name in /etc/nas-hostname, where a container is given its host's; else
    /// the one in the address the browser used.
    #[arg(long, value_name = "NAME", env = "NASDEDUP_NAS_NAME")]
    nas_name: Option<String>,

    /// Where the accounts are kept. Defaults to `accounts.json` beside the database.
    #[arg(long, value_name = "FILE", env = "NASDEDUP_ACCOUNTS")]
    accounts: Option<PathBuf>,
}

#[derive(serde::Serialize)]
struct NewPassword {
    account: String,
    /// Only one that was made up.
    password: Option<String>,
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
        Command::Web(args) => {
            let db = std::path::absolute(cli.globals.db_path())?;
            let options = web::Options {
                listen: args.listen,
                accounts: args.accounts.unwrap_or_else(|| beside(&db)),
                db,
                https: args.https,
                nas_name: args.nas_name.or_else(|| {
                    let given = std::fs::read_to_string(HOST_NAME).ok()?;
                    network_name(&given)
                }),
                version: nasdedup_agent::cli::APP_VERSION,
            };
            web::serve(options, |at| println!("the web pages are at http://{at}"))?;
            Ok(exit::SUCCESS)
        }
        Command::ResetPassword {
            user,
            stdin,
            accounts,
        } => reset_password(&cli.globals, user, stdin, accounts),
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

/// Where compose.yml puts the NAS's own /etc/hostname; the container's says nothing useful.
const HOST_NAME: &str = "/etc/nas-hostname";

/// The name other computers find a machine by, from what it calls itself: a bare one is
/// answered for on a home network with `.local` behind it.
fn network_name(own: &str) -> Option<String> {
    let name = own.trim();
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.';
    if name.is_empty() || !name.bytes().all(plain) {
        return None;
    }
    Some(match name.contains('.') {
        true => name.to_string(),
        false => format!("{name}.local"),
    })
}

/// Where the accounts are unless told otherwise.
fn beside(db: &Path) -> PathBuf {
    db.with_file_name("accounts.json")
}

fn reset_password(
    globals: &GlobalFlags,
    account: String,
    stdin: bool,
    file: Option<PathBuf>,
) -> Result<i32> {
    let password = if stdin {
        let mut text = String::new();
        std::io::stdin().take(4096).read_to_string(&mut text)?;
        text.trim_end_matches(['\r', '\n']).to_string()
    } else {
        web::accounts::invent()?
    };
    let file = file.unwrap_or_else(|| beside(&globals.db_path()));
    web::accounts::Accounts::new(file).set(&account, &password)?;
    match globals.format {
        OutputFormat::Json => {
            let password = (!stdin).then_some(password);
            output::emit_envelope(&NewPassword { account, password }, exit::SUCCESS)?;
        }
        OutputFormat::Text if stdin => println!("{account} has the new password"),
        OutputFormat::Text => println!("name:     {account}\npassword: {password}"),
    }
    Ok(exit::SUCCESS)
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

#[cfg(test)]
mod tests {
    use super::network_name;

    #[test]
    fn a_machine_is_found_by_its_own_name() {
        assert_eq!(network_name("mynas\n").as_deref(), Some("mynas.local"));
        assert_eq!(network_name("nas.example").as_deref(), Some("nas.example"));
        for none in ["", "\n", "two words"] {
            assert_eq!(network_name(none), None);
        }
    }
}
