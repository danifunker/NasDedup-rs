//! `nasdedup mark (--volume ID|DIR | --folder DIR) --as KIND` - say whether a volume is
//! always connected, and what belongs to the reference set.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, ValueEnum};
use nasdedup_controller::volumes::{VolumesAction, VolumesController, VolumesEffect};
use nasdedup_controller::{Failure, FailureKind, Mark, VolumeStatus};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, OutputFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// Always connected; `show volumes` calls it missing when it is not there.
    Permanent,
    /// Comes and goes (the default); it is only "not connected" when absent.
    Removable,
    /// Part of the reference set: files elsewhere are checked against it.
    Reference,
    /// Not part of it (the default).
    NotReference,
}

#[derive(Debug, Args)]
pub struct MarkArgs {
    /// The volume: its ID as `show volumes` prints it, or any folder on it. It
    /// need not have been scanned yet.
    #[arg(long, value_name = "ID|DIR", required_unless_present = "folder")]
    pub volume: Option<String>,

    /// Only this folder and what is in it. For `reference` and `not-reference`.
    #[arg(long, value_name = "DIR", conflicts_with = "volume")]
    pub folder: Option<PathBuf>,

    /// `permanent` for a drive that is always connected, `removable` for one
    /// that comes and goes. Every volume is removable until marked. `reference`
    /// for one that holds the copies that count, such as a NAS.
    #[arg(long = "as", value_name = "KIND", value_enum)]
    pub kind: Kind,
}

pub fn run(globals: &GlobalFlags, args: MarkArgs) -> Result<i32> {
    let waker = Waker::new();
    let mut controller =
        VolumesController::new(waker.clone(), globals.db_path(), env!("APP_VERSION"));
    let action = match (args.folder, args.kind) {
        (Some(folder), Kind::Reference | Kind::NotReference) => VolumesAction::MarkFolder {
            folder,
            reference: args.kind == Kind::Reference,
        },
        (Some(_), _) => {
            return Err(exit::from_failure(Failure::new(
                FailureKind::BadRequest,
                "a folder can only be marked reference or not-reference",
            )))
        }
        (None, kind) => VolumesAction::Mark {
            target: args.volume.unwrap_or_default(),
            mark: match kind {
                Kind::Permanent => Mark::Permanent,
                Kind::Removable => Mark::Removable,
                Kind::Reference => Mark::Reference,
                Kind::NotReference => Mark::NotReference,
            },
        },
    };
    match drive::run(&mut controller, &waker, action) {
        VolumesEffect::Marked(v) => match globals.format {
            OutputFormat::Json => emit_envelope(&v, exit::SUCCESS)?,
            OutputFormat::Text => print_text(&v),
        },
        VolumesEffect::Failed(failure) => return Err(exit::from_failure(failure)),
    }
    Ok(exit::SUCCESS)
}

fn print_text(v: &VolumeStatus) {
    println!(
        "{} is marked {} ({}){}",
        v.volume_id,
        if v.permanent {
            "permanent"
        } else {
            "removable"
        },
        v.state.as_str(),
        if v.reference {
            ", part of the reference set"
        } else {
            ""
        }
    );
    for f in &v.marked_folders {
        let what = if f.is_reference { "in" } else { "not in" };
        println!("  {} is {what} the reference set", f.path);
    }
}
