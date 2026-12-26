//! `nasdedup hub {pair|sync|status|leave}` - this computer and the hub it sends its index to.

use anyhow::Result;
use clap::Subcommand;
use nasdedup_controller::link::{LinkAction, LinkController, LinkEffect, LinkStatus, SyncReport};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, OutputFormat};

#[derive(Debug, Subcommand)]
pub enum HubCommand {
    /// Join a hub, such as the one on your NAS. It holds the line while you let this computer in on
    /// its web pages; the address to open is shown here, and a number that
    /// has to be the same there. From then on `hub sync` sends this computer's index
    /// to it, and `service` does so after every round.
    Pair {
        /// The hub's name or address, such as nas.local, with :PORT if it is not 8425.
        address: String,
    },
    /// Send the hub what changed since the last time: names, sizes, dates, owners and
    /// checksums, never what is in a file. Then read small samples of
    /// the files the hub has some of the same size of, so that copies on two
    /// computers are found. Network drives are left out; the computer they are on sends its own.
    Sync {
        /// Read no samples.
        #[arg(long)]
        no_compare: bool,
    },
    /// Say which hub this computer has.
    Status,
    /// Forget the hub. What it has of this computer stays there until it is removed there too.
    Leave,
}

pub fn run(globals: &GlobalFlags, cmd: HubCommand) -> Result<i32> {
    let action = match cmd {
        HubCommand::Pair { address } => LinkAction::Pair { address },
        HubCommand::Sync { no_compare } => LinkAction::Sync {
            compare: !no_compare,
            confirm: Vec::new(),
            wait: true,
        },
        HubCommand::Status => LinkAction::Status,
        HubCommand::Leave => LinkAction::Leave,
    };
    let waker = Waker::new();
    let mut controller = LinkController::new(waker.clone(), globals.db_path(), env!("APP_VERSION"));
    let json = globals.format == OutputFormat::Json;
    let mut each = |effect| match effect {
        LinkEffect::Approve(a) => {
            // On the error stream, so that the answer stays JSON.
            eprintln!("Open {} and let this computer in.", a.page);
            eprintln!("The number there has to be {}. Waiting...", a.number);
            None
        }
        last => Some(last),
    };
    let effect = drive::run_until(
        &mut controller,
        &waker,
        action,
        LinkAction::Cancel,
        &mut each,
    );
    match effect {
        LinkEffect::Approve(_) | LinkEffect::Watched(_) => unreachable!("not asked for here"),
        LinkEffect::Failed(failure) => return Err(exit::from_failure(failure)),
        LinkEffect::Synced(report) if json => emit_envelope(&report, exit::SUCCESS)?,
        LinkEffect::Synced(report) => print_sync(&report),
        LinkEffect::Paired(s) | LinkEffect::Status(s) | LinkEffect::Left(s) if json => {
            emit_envelope(&s, exit::SUCCESS)?
        }
        LinkEffect::Paired(s) => {
            let address = s.address.unwrap_or_default();
            println!("paired with {address}; `nasdedup hub sync` sends it this computer's index");
        }
        LinkEffect::Status(LinkStatus { address: Some(at) }) => println!("the hub is {at}"),
        LinkEffect::Status(_) => println!("this computer has no hub"),
        LinkEffect::Left(_) => println!("the hub is forgotten"),
    }
    Ok(exit::SUCCESS)
}

fn print_sync(r: &SyncReport) {
    if r.anew {
        println!("the hub has a new index, so everything was sent again");
    }
    println!(
        "sent to {}: {} folders with {} entries, and what is in {} archives",
        r.address, r.folders, r.entries, r.listings
    );
    if r.sampled > 0 {
        println!(
            "{} files were sampled, since the hub has some of the same size",
            r.sampled
        );
    }
    if r.busy {
        println!("the hub is still bringing the indexes together; sync again later");
    }
    for (volume, why) in &r.refused {
        println!("Warning: volume {volume} was left out: {why}");
    }
}
