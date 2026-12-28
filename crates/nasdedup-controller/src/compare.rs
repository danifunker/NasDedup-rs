//! Finding likely copies by size and samples, and confirming them
//! (`nasdedup_core::compare`). One run at a time, as with a scan.

use std::path::PathBuf;
use std::sync::Arc;

use nasdedup_core::compare::{compare, read_in_full, CompareOptions, CompareReport, Which};
use nasdedup_core::recheck::{recheck, RecheckOptions, RecheckReport};
use nasdedup_core::{figures, whereabouts, Db, ScanMonitor};

use crate::job::{Job, JobCtx, Notify};
use crate::{lock, Controller, Counts, Failure, FailureKind};

#[derive(Debug)]
pub enum CompareAction {
    Start {
        db: PathBuf,
        options: CompareOptions,
    },
    /// Read these entries in full, unless they were.
    ReadInFull {
        db: PathBuf,
        entries: Vec<i64>,
        full_speed: bool,
    },
    /// Read files again to find damaged ones.
    Recheck {
        db: PathBuf,
        options: RecheckOptions,
    },
    /// What was done is kept, and the next run carries on from it.
    Cancel,
}

#[derive(Debug)]
pub enum CompareEffect {
    Finished(CompareReport),
    Rechecked(RecheckReport),
    Failed(Failure),
    AlreadyRunning,
}

pub struct CompareController {
    notify: Arc<dyn Notify>,
    job: Option<Job<Counts, CompareEffect>>,
}

impl CompareController {
    pub fn new(notify: Arc<dyn Notify>) -> Self {
        CompareController { notify, job: None }
    }

    /// Files done and bytes read so far, or `None` when nothing runs.
    pub fn progress(&self) -> Option<Counts> {
        self.job.as_ref().map(Job::progress)
    }
}

struct Monitor<'a>(&'a JobCtx<Counts, CompareEffect>);

impl ScanMonitor for Monitor<'_> {
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }

    fn progress(&self, _: &str, counts: &Counts) {
        self.0.set_progress(counts.clone());
    }
}

impl Controller for CompareController {
    type Action = CompareAction;
    type Effect = CompareEffect;

    fn apply(&mut self, action: CompareAction) -> Vec<CompareEffect> {
        match action {
            CompareAction::Start { .. }
            | CompareAction::ReadInFull { .. }
            | CompareAction::Recheck { .. }
                if self.job.is_some() =>
            {
                return vec![CompareEffect::AlreadyRunning]
            }
            CompareAction::Start { db, options } => {
                let notify = Arc::clone(&self.notify);
                self.job = Some(Job::start("compare", notify, move |ctx| {
                    if !db.exists() {
                        return Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no database at {}; scan something first", db.display()),
                        ));
                    }
                    let _alone = lock(&db)?;
                    let mut db = Db::open(&db)?;
                    let done = compare(&mut db, &options, &Monitor(ctx))?;
                    whereabouts::refresh(&db, false, &|| ctx.cancelled())?;
                    figures::refresh(&db, false, &|| ctx.cancelled())?;
                    Ok(CompareEffect::Finished(done))
                }));
            }
            CompareAction::ReadInFull {
                db,
                entries,
                full_speed,
            } => {
                let notify = Arc::clone(&self.notify);
                self.job = Some(Job::start("compare", notify, move |ctx| {
                    let _alone = lock(&db)?;
                    let mut db = Db::open(&db)?;
                    let options = CompareOptions {
                        low_priority: !full_speed,
                        ..CompareOptions::default()
                    };
                    let which = Which::Entries(entries);
                    let done = read_in_full(&mut db, &which, &options, &Monitor(ctx))?;
                    whereabouts::refresh(&db, false, &|| ctx.cancelled())?;
                    figures::refresh(&db, false, &|| ctx.cancelled())?;
                    Ok(CompareEffect::Finished(done))
                }));
            }
            CompareAction::Recheck { db, options } => {
                let notify = Arc::clone(&self.notify);
                self.job = Some(Job::start("recheck", notify, move |ctx| {
                    if !db.exists() {
                        return Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no database at {}; scan something first", db.display()),
                        ));
                    }
                    let _alone = lock(&db)?;
                    let done = recheck(&mut Db::open(&db)?, &options, &Monitor(ctx))?;
                    Ok(CompareEffect::Rechecked(done))
                }));
            }
            CompareAction::Cancel => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
            }
        }
        Vec::new()
    }

    fn tick(&mut self) -> Vec<CompareEffect> {
        let Some(outcome) = self.job.as_ref().and_then(Job::take_outcome) else {
            return Vec::new();
        };
        self.job = None;
        vec![outcome.unwrap_or_else(CompareEffect::Failed)]
    }
}
