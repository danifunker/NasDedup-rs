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
//! With `--web` it shows the index in a browser, and starts, stops and plans its scans from
//! there. Whoever signs in does so with a link that `sign-in-link` prints. The part
//! that is on the network runs shut in: see `front`.
//!
//! The commands that read and mark the local index are the agent's own, so the container
//! needs no second program.

use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nasdedup_agent::cli::logging::GlobalFlags;
use nasdedup_agent::cli::output::OutputFormat;
use nasdedup_agent::cli::verbs::{compare, mark, service, show};
use nasdedup_agent::cli::{exit, logging, output};
use nasdedup_controller::control::Control;
use nasdedup_controller::{Failure, FailureKind};
use nasdedup_core::Db;
use web::accounts::{Accounts, Sessions};

mod front;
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

    /// Only show the index in a browser, and scan nothing. `serve --web` does both.
    Web(WebArgs),

    /// Print a link that signs a browser in, once and within 15 minutes. The browser then stays
    /// signed in for months, so there is no password to remember.
    SignInLink,

    /// Sign every browser out.
    SignOut,

    /// For those who want a password besides: give an account of the web pages a new one, or make
    /// the account. Prints the password, unless you choose it yourself with --stdin.
    ResetPassword {
        /// The account.
        #[arg(value_name = "NAME", default_value = "admin")]
        user: String,

        /// Read the password from standard input instead of making one up.
        #[arg(long)]
        stdin: bool,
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

    /// Show the index in a browser too, at this address and port, and start and plan scans from
    /// there. In a container the address is 0.0.0.0, and what is published decides who
    /// can reach it. It speaks plain HTTP: put it behind a reverse proxy, or keep it
    /// on a network you trust.
    #[arg(long, value_name = "ADDRESS")]
    web: Option<SocketAddr>,

    #[command(flatten)]
    pages: PageArgs,
}

#[derive(Args, Debug)]
struct WebArgs {
    /// The address and port to answer on.
    #[arg(long, value_name = "ADDRESS", default_value = "127.0.0.1:8420")]
    listen: SocketAddr,

    #[command(flatten)]
    pages: PageArgs,
}

/// How the web pages are reached.
#[derive(Args, Debug)]
struct PageArgs {
    /// The address people open, for sign-in links, such as https://nas.example. Without it, the
    /// name of the machine and the port. With https:// browsers never send the sign-in over
    /// anything else.
    #[arg(long, value_name = "URL")]
    url: Option<String>,

    /// What this NAS is called on the network, for paths as other computers write them. Without
    /// it, the name in /etc/nas-hostname, where a container is given its host's; else
    /// the one in the address the browser used.
    #[arg(long, value_name = "NAME", env = "NASDEDUP_NAS_NAME")]
    nas_name: Option<String>,
}

#[derive(serde::Serialize)]
struct SignInLink {
    url: String,
    minutes: i64,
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
            show_pages(args.listen, args.pages, &db, None)?;
            loop {
                std::thread::park();
            }
        }
        Command::SignInLink => sign_in_link(&cli.globals),
        Command::SignOut => {
            let ended = sessions(&cli.globals.db_path()).end_all()?;
            match cli.globals.format {
                OutputFormat::Json => output::emit_envelope(&ended, exit::SUCCESS)?,
                OutputFormat::Text => println!("signed out: {ended}"),
            }
            Ok(exit::SUCCESS)
        }
        Command::ResetPassword { user, stdin } => reset_password(&cli.globals, user, stdin),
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

/// What signs people in, in files beside the index.
fn accounts(db: &Path) -> Accounts {
    Accounts::new(db.with_file_name("accounts.json"))
}

fn sessions(db: &Path) -> Sessions {
    Sessions::new(db.with_file_name("sign-in"))
}

/// Where the running program leaves the address of its pages, for the links.
fn address_file(db: &Path) -> PathBuf {
    db.with_file_name("sign-in").join("address")
}

/// Show the pages from now on, beside whatever else this program does.
fn show_pages(
    listen: SocketAddr,
    args: PageArgs,
    db: &Path,
    scans: Option<(Arc<Control>, nasdedup_controller::service::TimeOfDay)>,
) -> Result<()> {
    let nas_name = args.nas_name.or_else(|| {
        let given = std::fs::read_to_string(HOST_NAME).ok()?;
        network_name(&given)
    });
    let listener = TcpListener::bind(listen).with_context(|| format!("listening on {listen}"))?;
    let at = listener.local_addr()?;
    let host = match (&nas_name, at.ip()) {
        (Some(name), _) => name.clone(),
        (None, ip) if ip.is_unspecified() => "localhost".into(),
        (None, _) if at.is_ipv6() => format!("[{}]", at.ip()),
        (None, ip) => ip.to_string(),
    };
    let url = args
        .url
        .unwrap_or_else(|| format!("http://{host}:{}", at.port()));
    let url = url.trim_end_matches('/').to_string();
    let pages = web::Web::new(web::Options {
        db: db.to_path_buf(),
        accounts: accounts(db),
        sessions: sessions(db),
        https: url.starts_with("https://"),
        nas_name,
        version: nasdedup_agent::cli::APP_VERSION,
        scans,
    });
    front::start(listener, Arc::new(pages))?;
    let file = address_file(db);
    web::accounts::write_private(&file, url.as_bytes())
        .with_context(|| format!("writing {}", file.display()))?;
    println!("the web pages are at {url}");
    Ok(())
}

fn sign_in_link(globals: &GlobalFlags) -> Result<i32> {
    let db = globals.db_path();
    let Ok(at) = std::fs::read_to_string(address_file(&db)) else {
        let why = "the web pages have not run yet with this database; start the hub with --web";
        let failure = Failure::new(FailureKind::BadRequest, why.to_string());
        return Err(exit::from_failure(failure));
    };
    let key = sessions(&db).new_link()?;
    let link = SignInLink {
        url: format!("{at}/sign-in?key={key}"),
        minutes: web::accounts::LINK_MINUTES,
    };
    match globals.format {
        OutputFormat::Json => output::emit_envelope(&link, exit::SUCCESS)?,
        OutputFormat::Text => println!(
            "Open this in the browser to sign in. It works once, within {} minutes:\n\n  {}\n",
            link.minutes, link.url
        ),
    }
    Ok(exit::SUCCESS)
}

fn reset_password(globals: &GlobalFlags, account: String, stdin: bool) -> Result<i32> {
    let password = if stdin {
        let mut text = String::new();
        std::io::stdin().take(4096).read_to_string(&mut text)?;
        text.trim_end_matches(['\r', '\n']).to_string()
    } else {
        web::accounts::invent()?
    };
    accounts(&globals.db_path()).set(&account, &password)?;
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
    let mut control = None;
    if let Some(listen) = args.web {
        let orders = Arc::new(Control::new(db.clone()));
        let scans = Some((Arc::clone(&orders), args.schedule.at));
        show_pages(listen, args.pages, &db, scans)?;
        control = Some(orders);
    }
    service::run_schedule(globals, what, args.schedule, false, control)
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
    // The scanner starts this program again as its confined archive reader, and the web pages
    // as the part of them that is on the network.
    nasdedup_controller::helper::run_if_helper();
    front::run_if_front();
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
