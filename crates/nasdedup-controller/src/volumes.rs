//! Saying which volumes stay put, and which are the reference set. Listing them is in `show`.

use std::path::PathBuf;
use std::sync::Arc;

use nasdedup_core::{volumes, Db};

use crate::job::{Job, Notify};
use crate::{Controller, Failure, FailureKind, Mark, VolumeStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumesAction {
    /// Mark one volume, named by its ID or by any folder on it.
    Mark { target: String, mark: Mark },
    /// Say whether one folder is part of the reference set.
    MarkFolder { folder: PathBuf, reference: bool },
}

#[derive(Debug)]
pub enum VolumesEffect {
    Marked(VolumeStatus),
    Failed(Failure),
}

pub struct VolumesController {
    notify: Arc<dyn Notify>,
    db: PathBuf,
    app_version: String,
    jobs: Vec<Job<(), VolumeStatus>>,
}

impl VolumesController {
    pub fn new(notify: Arc<dyn Notify>, db: PathBuf, app_version: &str) -> Self {
        VolumesController {
            notify,
            db,
            app_version: app_version.to_string(),
            jobs: Vec::new(),
        }
    }
}

impl Controller for VolumesController {
    type Action = VolumesAction;
    type Effect = VolumesEffect;

    fn apply(&mut self, action: VolumesAction) -> Vec<VolumesEffect> {
        let (path, version) = (self.db.clone(), self.app_version.clone());
        self.jobs
            .push(Job::start("volumes", Arc::clone(&self.notify), move |_| {
                let named = match &action {
                    VolumesAction::Mark { target, .. } => PathBuf::from(target),
                    VolumesAction::MarkFolder { folder, .. } => folder.clone(),
                };
                // A name that means nothing should not leave an empty database behind.
                if !path.exists() && !named.exists() {
                    let what = named.display();
                    return Err(Failure::new(
                        FailureKind::NotFound,
                        format!("{what} is not a folder, and there is no database yet"),
                    ));
                }
                let mut db = Db::open(&path)?;
                Ok(match action {
                    VolumesAction::Mark { target, mark } => {
                        volumes::mark(&mut db, &target, mark, &version)?
                    }
                    VolumesAction::MarkFolder { folder, reference } => {
                        volumes::mark_folder(&mut db, &folder, reference, &version)?
                    }
                })
            }));
        Vec::new()
    }

    fn tick(&mut self) -> Vec<VolumesEffect> {
        let mut effects = Vec::new();
        self.jobs.retain(|job| match job.take_outcome() {
            None => true,
            Some(outcome) => {
                effects.push(outcome.map_or_else(VolumesEffect::Failed, VolumesEffect::Marked));
                false
            }
        });
        effects
    }
}
