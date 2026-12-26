//! The NasDedup hub: the one program on the NAS.
//!
//! It has two jobs, and either can be left out:
//!
//! - **Its own files.** With `--shares` or `--scan`, `serve` scans the disks of the machine it
//!   runs on every day, looks for copies and writes a report. It is the same
//!   scanner every computer runs, with a database of its own (`NASDEDUP_DB`), so the
//!   hub keeps it like any other machine's.
//! - **Everybody else's.** With `--agents`, computers that were let in on the web pages send their
//!   indexes (`agents`). Each has a database of its own, and all are compared (`store`).
//!
//! With `--web` it shows the index in a browser, and starts, stops and plans its scans from
//! there. The first visitor chooses the password, and nothing is scanned before that. The
//! part that is on the network runs shut in: see `front`.
//!
//! The commands that read and mark the local index are the agent's own, so the container
//! needs no second program.

use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents::Hub;
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use computers::Computers;
use nasdedup_agent::cli::logging::GlobalFlags;
use nasdedup_agent::cli::output::OutputFormat;
use nasdedup_agent::cli::verbs::{compare, mark, service, show};
use nasdedup_agent::cli::{exit, logging, output};
use nasdedup_controller::control::Control;
use nasdedup_controller::{Failure, FailureKind};
use nasdedup_core::Db;
use store::Store;
use web::accounts::{Accounts, Sessions};

mod agents;
mod computers;
mod front;
mod logbook;
mod store;
mod web;

#[derive(Parser, Debug)]
#[command(
    name = "nasdedup-hub",
    version = nasdedup_agent::cli::APP_VERSION,
    about = "NasDedup hub: scans the NAS it runs on, takes in the indexes of other computers and shows them in a browser",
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
    /// every day and writes a report. With --agents it takes in the indexes of
    /// other computers. Reads only.
    Serve(Box<ServeArgs>),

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

    /// Sign every browser out.
    SignOut,

    /// Set a new password for the web pages, for when it is forgotten, and sign every browser out.
    /// Prints the password, unless you choose it yourself with --stdin.
    ResetPassword {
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
    /// there. The first visitor chooses the password; nothing is scanned before that.
    /// In a container the address is 0.0.0.0, and what is published decides who
    /// can reach it. It speaks plain HTTP: put it behind a reverse proxy, or keep it
    /// on a network you trust.
    #[arg(long, value_name = "ADDRESS")]
    web: Option<SocketAddr>,

    /// Take in the indexes of other computers at this address and port; 8425 is the one they try.
    /// Encrypted, and only for computers that somebody let in on the web pages, so it needs --web.
    #[arg(long, value_name = "ADDRESS")]
    agents: Option<SocketAddr>,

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
    /// The address people open, such as https://nas.example. Without it, the name of the machine
    /// and the port. With https:// browsers never send the sign-in over anything else.
    #[arg(long, value_name = "URL")]
    url: Option<String>,

    /// What this NAS is called on the network, for paths as other computers write them. Without
    /// it, the name in /etc/nas-hostname, where a container is given its host's; else
    /// the one in the address the browser used.
    #[arg(long, value_name = "NAME", env = "NASDEDUP_NAS_NAME")]
    nas_name: Option<String>,
}

#[derive(serde::Serialize)]
struct NewPassword {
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
        Command::Serve(args) => serve(&cli.globals, *args),
        Command::Show { cmd } => {
            // Of all computers, if there are others.
            let mut globals = cli.globals.clone();
            globals.db = Some(store(&cli.globals.db_path()).shown().to_path_buf());
            show::run(&globals, cmd)
        }
        Command::Compare(args) => {
            let code = compare::run(&cli.globals, args)?;
            store(&cli.globals.db_path()).combine()?;
            Ok(code)
        }
        Command::Mark(args) => {
            let code = mark::run(&cli.globals, args)?;
            store(&cli.globals.db_path()).combine()?;
            Ok(code)
        }
        Command::Web(args) => {
            let db = std::path::absolute(cli.globals.db_path())?;
            let (listener, _, url) = page_address(args.listen, &args.pages)?;
            let hub = Arc::new(Hub {
                store: store(&db),
                computers: Computers::new(db.with_file_name("computers.json")),
                compares: false,
                pages: None,
            });
            show_pages(listener, args.pages, &url, hub, None, None)?;
            loop {
                std::thread::park();
            }
        }
        Command::SignOut => {
            let ended = sessions(&cli.globals.db_path()).end_all()?;
            match cli.globals.format {
                OutputFormat::Json => output::emit_envelope(&ended, exit::SUCCESS)?,
                OutputFormat::Text => println!("signed out: {ended}"),
            }
            Ok(exit::SUCCESS)
        }
        Command::ResetPassword { stdin } => reset_password(&cli.globals, stdin),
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

/// The indexes in the data folder. The combined one is where the central index was always to be.
fn store(own: &Path) -> Store {
    let all = std::env::var_os("NASDEDUP_HUB_DB").map(PathBuf::from);
    let all = all.unwrap_or_else(|| own.with_file_name("hub.db"));
    Store::new(own.to_path_buf(), all)
}

fn sessions(db: &Path) -> Sessions {
    Sessions::new(db.with_file_name("sign-in"))
}

fn nas_name(args: &PageArgs) -> Option<String> {
    args.nas_name.clone().or_else(|| {
        let given = std::fs::read_to_string(HOST_NAME).ok()?;
        network_name(&given)
    })
}

/// Where the pages answer, the port, and the address people open.
fn page_address(listen: SocketAddr, args: &PageArgs) -> Result<(TcpListener, u16, String)> {
    let listener = TcpListener::bind(listen).with_context(|| format!("listening on {listen}"))?;
    let at = listener.local_addr()?;
    let host = match (nas_name(args), at.ip()) {
        (Some(name), _) => name,
        (None, ip) if ip.is_unspecified() => "localhost".into(),
        (None, _) if at.is_ipv6() => format!("[{}]", at.ip()),
        (None, ip) => ip.to_string(),
    };
    let url = args.url.clone();
    let url = url.unwrap_or_else(|| format!("http://{host}:{}", at.port()));
    Ok((listener, at.port(), url.trim_end_matches('/').to_string()))
}

/// Show the pages from now on, beside whatever else this program does.
fn show_pages(
    listener: TcpListener,
    args: PageArgs,
    url: &str,
    hub: Arc<Hub>,
    scans: Option<(Arc<Control>, nasdedup_controller::service::TimeOfDay)>,
    agents: Option<u16>,
) -> Result<()> {
    let db = hub.store.own().to_path_buf();
    let pages = web::Web::new(web::Options {
        accounts: accounts(&db),
        sessions: sessions(&db),
        https: url.starts_with("https://"),
        nas_name: nas_name(&args),
        version: nasdedup_agent::cli::APP_VERSION,
        scans,
        hub,
        agents,
    });
    front::start(listener, Arc::new(pages))?;
    logbook::say(&format!("the web pages are at {url}"));
    Ok(())
}

fn reset_password(globals: &GlobalFlags, stdin: bool) -> Result<i32> {
    let password = if stdin {
        let mut text = String::new();
        std::io::stdin().take(4096).read_to_string(&mut text)?;
        text.trim_end_matches(['\r', '\n']).to_string()
    } else {
        web::accounts::invent()?
    };
    accounts(&globals.db_path()).set(&password)?;
    match globals.format {
        OutputFormat::Json => {
            let password = (!stdin).then_some(password);
            output::emit_envelope(&NewPassword { password }, exit::SUCCESS)?;
        }
        OutputFormat::Text if stdin => println!("the new password is set"),
        OutputFormat::Text => println!("password: {password}"),
    }
    Ok(exit::SUCCESS)
}

fn serve(globals: &GlobalFlags, args: ServeArgs) -> Result<i32> {
    let logs = std::path::absolute(globals.db_path())?.with_file_name("logs");
    let level = globals.log_level.parse().unwrap_or(log::LevelFilter::Warn);
    logbook::start(logs, level, nasdedup_agent::cli::APP_VERSION);
    let own_files = !args.shares.is_empty() || !args.scan.is_empty();
    let mut nothing = (!own_files && args.agents.is_none()).then(|| {
        "there is nothing to do; name this machine's own files with --shares or --scan, or take \
         in other computers with --agents"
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
    let pages = match args.web {
        Some(listen) => Some(page_address(listen, &args.pages)?),
        None => None,
    };
    let hub = Arc::new(Hub {
        store: store(&db),
        computers: Computers::new(db.with_file_name("computers.json")),
        compares: own_files && args.schedule.compare,
        pages: pages
            .as_ref()
            .map(|(_, port, _)| (args.pages.url.clone(), *port)),
    });
    let mut agents = None;
    if let Some(at) = args.agents {
        if pages.is_none() {
            return Err(exit::from_failure(Failure::new(
                FailureKind::BadRequest,
                "--agents needs --web: other computers are let in on the web pages",
            )));
        }
        let listener = TcpListener::bind(at).with_context(|| format!("listening on {at}"))?;
        let port = listener.local_addr()?.port();
        agents::start(listener, Arc::clone(&hub));
        logbook::say(&format!("other computers can connect at port {port}"));
        agents = Some(port);
    }
    // What was left half done when it was last stopped, or is new with an update.
    hub.store.catch_up();
    let own = db.parent().map(Path::to_path_buf);
    let what = service::What {
        paths: args.scan,
        shares: args.shares,
        own_folders: own.into_iter().collect(),
        after_round: Some(after_round(&hub)),
        say: logbook::said,
    };
    let mut control = None;
    if let Some((listener, _, url)) = pages {
        let password = accounts(&db);
        let own = &what.own_folders;
        let asked = what.shares.iter().cloned();
        let shares = asked.map(|path| service::request_for(path, &db, own, &args.schedule));
        let orders = Control::new(db.clone())
            .with_shares(shares.collect())
            .hold_until(move || password.any());
        let orders = Arc::new(orders);
        let scans = Some((Arc::clone(&orders), args.schedule.at));
        let scans = scans.filter(|_| own_files);
        show_pages(listener, args.pages, &url, hub, scans, agents)?;
        control = Some(orders);
    }
    if !own_files {
        loop {
            std::thread::park();
        }
    }
    let code = service::run_schedule(globals, what, args.schedule, false, control);
    logbook::end();
    code
}

/// Bring what the hub's own scans found together with the other computers' files.
fn after_round(hub: &Arc<Hub>) -> service::AfterRound {
    let hub = Arc::clone(hub);
    service::AfterRound::new(move || hub.store.combine().map_err(|e| format!("{e:#}")))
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
    // What runs all the time keeps a log of its own beside the index.
    if !matches!(cli.command, Command::Serve(_)) {
        logging::init(&cli.globals);
    }
    let code = run(cli).unwrap_or_else(|e| {
        output::emit_error_envelope_for(&e);
        eprintln!("error: {e:#}");
        if let Some(book) = logbook::book() {
            book.failed(&format!("{e:#}"));
        }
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
