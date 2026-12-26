//! Controllers: one per task, shared by every front end (docs/PLAN.md, decision D1).
//!
//! A shell (the CLI today; the web console and a desktop shell later) owns a
//! controller, sends it user intents as actions, draws from its read accessors
//! and carries out the effects it returns. Modelled on rusty-backup's
//! `src/controller` and icon-emu's `icon-gui-core`.
//!
//! Rules, enforced by `scripts/check-boundaries.sh`:
//! - No clap, no UI toolkit and no printing here; a shell decides how things look.
//! - Slow work runs as a [`job::Job`], never on the caller's thread, and nothing
//!   else in this crate starts a thread.
//! - Shells use the plain data re-exported here and never name `nasdedup-core`.
//! - Action and effect enums are exhaustive and shells match them with no `_`
//!   arm, so a new variant fails to compile in every shell that ignores it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![forbid(unsafe_code)]

use std::path::PathBuf;

mod access;
pub mod app;
pub mod background;
pub mod compare;
pub mod control;
mod failure;
pub mod files;
pub mod found;
pub mod helper;
pub mod job;
pub mod link;
pub mod lists;
mod paths;
pub mod peek;
mod report;
pub mod scan;
pub mod script;
pub mod service;
pub mod share;
pub mod show;
pub mod table;
pub mod volumes;

pub use failure::{Failure, FailureKind};
pub use job::{NoNotify, Notify};
pub use paths::{PathNaming, PathStyle};

pub use nasdedup_core::alike::Place as AlikePlace;
pub use nasdedup_core::cleanup::{CleanupItem, CleanupList, Obstacle, Pick, Reason};
pub use nasdedup_core::compare::{CompareOptions, CompareReport};
pub use nasdedup_core::documents::{DocumentReport, Draft, FamilyRow};
pub use nasdedup_core::duplicates::{
    CopyRow, DuplicateItem, DuplicateQuery, DuplicateReport, ExtractedRow, IntentionalRow,
    ItemKind, Place, Role,
};
pub use nasdedup_core::junk::{Care, JunkKind, JunkReport, JunkRow};
pub use nasdedup_core::only::{OnlyFolder, OnlyReport};
pub use nasdedup_core::photos::{
    Facts as PhotoFacts, Kin as PhotoKin, PhotoReport, PhotoRow, Related as RelatedPhoto,
    RelatedRow as PhotoPair, Version as PhotoVersion,
};
pub use nasdedup_core::platform::{local_time, local_time_at, LocalTime, SyncRoot};
pub use nasdedup_core::query::{
    ContainerRow, Contents, ErrorRow, FlagRow, MemberRow, ScanRow, SpaceItem, SpaceReport, UsageRow,
};
pub use nasdedup_core::recheck::{
    DamagedFile, RecheckOptions, RecheckReport, Standing as Rechecked,
};
pub use nasdedup_core::reference::{
    Amount, MarkedFolder, ReferenceItem, ReferenceQuery, ReferenceReport, Standing, VolumeFigures,
};
pub use nasdedup_core::scan::{Counts, ScanError, ScanReport, SyncMarks, Verify};
pub use nasdedup_core::search::{Copy as FoundCopy, Found, Hit};
pub use nasdedup_core::siblings::{SiblingReport, SiblingRow, Side};
pub use nasdedup_core::songs::{
    Facts as SongFacts, Kin, Related, RelatedRow, Relation, SongReport, SongRow,
    Version as SongVersion,
};
pub use nasdedup_core::sorting::{Finding, Folder as MediaFolder, FolderRow, Media, SortedRow};
pub use nasdedup_core::sync::SenderRow;
pub use nasdedup_core::videos::{
    Facts as VideoFacts, Kin as VideoKin, Related as RelatedVideo, RelatedRow as VideoPair,
    Sound as VideoSound, Version as VideoVersion, VideoReport, VideoRow,
};
pub use nasdedup_core::views::LeaveOut;
pub use nasdedup_core::volumes::{Mark, VolumeState, VolumeStatus};
pub use nasdedup_core::whereabouts::{
    ending, Also, FileCopy, FileRow, Group, Kept, Overview, Tally, Whereabouts,
};

/// The shape every controller shares.
pub trait Controller {
    /// A user intent, such as starting a scan or cancelling it.
    type Action;
    /// Something for the shell to act on.
    type Effect;

    /// Take one intent. Returns at once; slow work is reported by a later [`Self::tick`].
    fn apply(&mut self, action: Self::Action) -> Vec<Self::Effect>;

    /// Called by the shell when it is woken: collects what finished since.
    fn tick(&mut self) -> Vec<Self::Effect>;
}

/// One scan or comparison at a time per database, whichever program runs it.
pub(crate) fn lock(db: &std::path::Path) -> Result<nasdedup_core::db::WorkLock, Failure> {
    nasdedup_core::db::WorkLock::take(db)?.ok_or_else(|| {
        Failure::new(
            FailureKind::BadRequest,
            format!(
                "a scan or comparison into {} is already running; wait for it, or stop it first",
                db.display()
            ),
        )
    })
}

/// Store what the user says about two songs, videos or pictures; it counts from the next check on.
pub fn answer_songs(
    db: &std::path::Path,
    one: &str,
    other: &str,
    same: bool,
) -> Result<(), Failure> {
    let db = nasdedup_core::Db::open(db)?;
    Ok(nasdedup_core::songs::answer(&db, one, other, Some(same))?)
}

/// Every copy of what has these words in its name or folder, for a shell that waits for it.
pub fn search(
    db: &std::path::Path,
    text: &str,
    inside: bool,
    limit: usize,
) -> Result<Found, Failure> {
    let db = nasdedup_core::Db::open(db)?;
    Ok(nasdedup_core::search::search(&db, text, inside, limit)?)
}

/// Where this user's agent keeps its database when nothing else is asked for.
pub fn default_db_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nasdedup")
        .join("agent.db")
}
