//! The files behind the home screen's lines, one by one: listing them, where each one's copies are,
//! what is wanted twice, and the cleanup lists.

use std::path::PathBuf;
use std::sync::Arc;

use nasdedup_core::cleanup::{self, CleanupItem, CleanupList, Place};
use nasdedup_core::{whereabouts, Db};

use crate::job::{Job, Notify};
use crate::script::{self, Step};
use crate::{local_time, Controller, Failure, FileCopy, FileRow, Group, Kept};

/// Files listed of one group. More would take more memory than a list is worth.
pub const MOST: usize = 200_000;

/// Where a file is on this computer or on the network, if it can be reached from here.
type Whole = Box<dyn Fn(&FileCopy) -> Option<String> + Send>;

pub enum FilesAction {
    List(Group),
    /// Every place of a file.
    Copies(i64),
    Kept,
    Keep {
        which: Vec<Kept>,
        on: bool,
    },
    Lists,
    /// What is on a cleanup list. `None` for the newest, made when there is none.
    Items(Option<i64>),
    Create(String),
    Rename(i64, String),
    Remove(i64),
    Pick {
        list: i64,
        places: Vec<Place>,
        on: bool,
    },
    /// Write the script for a list into a folder of ours.
    Script {
        list: CleanupList,
        whole: Whole,
    },
}

#[derive(Debug)]
pub enum FilesEffect {
    Listed(Group, Vec<FileRow>),
    Copies(i64, Vec<FileCopy>),
    Kept(Vec<Kept>),
    /// What is wanted twice has changed, and with it the groups.
    Changed,
    Lists(Vec<CleanupList>),
    Items {
        list: Option<CleanupList>,
        items: Vec<CleanupItem>,
    },
    /// Where the script is, how many files it has, and how many it leaves out.
    Written {
        path: PathBuf,
        files: usize,
        left_out: usize,
    },
    Failed(Failure),
}

pub struct FilesController {
    notify: Arc<dyn Notify>,
    db: PathBuf,
    /// In the order they were asked for: a change is stored before the list is read.
    jobs: Vec<Job<(), FilesEffect>>,
    next: Vec<FilesAction>,
}

impl FilesController {
    pub fn new(notify: Arc<dyn Notify>, db: PathBuf) -> Self {
        FilesController {
            notify,
            db,
            jobs: Vec::new(),
            next: Vec::new(),
        }
    }

    pub fn working(&self) -> bool {
        !self.jobs.is_empty()
    }

    fn begin(&mut self) {
        if self.jobs.is_empty() && !self.next.is_empty() {
            let (action, db) = (self.next.remove(0), self.db.clone());
            let notify = Arc::clone(&self.notify);
            let job = Job::start("files", notify, move |_| act(&db, action));
            self.jobs.push(job);
        }
    }
}

impl Controller for FilesController {
    type Action = FilesAction;
    type Effect = FilesEffect;

    fn apply(&mut self, action: FilesAction) -> Vec<FilesEffect> {
        // Only the newest look at a file or a group matters.
        self.next.retain(|a| {
            !matches!(
                (a, &action),
                (FilesAction::Copies(_), FilesAction::Copies(_))
                    | (FilesAction::List(_), FilesAction::List(_))
            )
        });
        self.next.push(action);
        self.begin();
        Vec::new()
    }

    fn tick(&mut self) -> Vec<FilesEffect> {
        let mut effects = Vec::new();
        self.jobs.retain(|job| match job.take_outcome() {
            None => true,
            Some(outcome) => {
                effects.push(outcome.unwrap_or_else(FilesEffect::Failed));
                false
            }
        });
        self.begin();
        effects
    }
}

fn list_of(db: &Db, wanted: Option<i64>) -> Result<Option<CleanupList>, Failure> {
    let mut all = cleanup::lists(db)?.into_iter();
    Ok(match wanted {
        Some(id) => all.find(|l| l.list_id == id),
        None => all.next(),
    })
}

fn act(path: &std::path::Path, action: FilesAction) -> Result<FilesEffect, Failure> {
    let mut db = Db::open(path)?;
    let lists = |db: &Db| Ok(FilesEffect::Lists(cleanup::lists(db)?));
    match action {
        FilesAction::List(group) => {
            let files = whereabouts::files(&db, group, MOST)?;
            Ok(FilesEffect::Listed(group, files))
        }
        FilesAction::Copies(id) => Ok(FilesEffect::Copies(id, whereabouts::copies(&db, id)?)),
        FilesAction::Kept => Ok(FilesEffect::Kept(whereabouts::kept(&db)?)),
        FilesAction::Keep { which, on } => {
            whereabouts::set_kept(&db, &which, on)?;
            whereabouts::refresh(&db, false, &|| false)?;
            Ok(FilesEffect::Changed)
        }
        FilesAction::Lists => lists(&db),
        FilesAction::Items(wanted) => {
            let list = match list_of(&db, wanted)? {
                None if wanted.is_none() => {
                    cleanup::create(&db, "Cleanup")?;
                    list_of(&db, None)?
                }
                found => found,
            };
            let items = match &list {
                Some(list) => cleanup::items(&db, list.list_id)?,
                None => Vec::new(),
            };
            Ok(FilesEffect::Items { list, items })
        }
        FilesAction::Create(name) => {
            cleanup::create(&db, &name)?;
            lists(&db)
        }
        FilesAction::Rename(list, name) => {
            cleanup::rename(&db, list, &name)?;
            lists(&db)
        }
        FilesAction::Remove(list) => {
            cleanup::remove(&mut db, list)?;
            lists(&db)
        }
        FilesAction::Pick { list, places, on } => {
            cleanup::pick(&mut db, list, &places, on)?;
            lists(&db)
        }
        FilesAction::Script { list, whole } => {
            let items = cleanup::items(&db, list.list_id)?;
            let all = items.len();
            let step = |item: CleanupItem| {
                let (goes, stay) = *item.go.ok()?;
                let mut stay = stay.into_iter().filter_map(|c| Some((whole(&c)?, c)));
                let (stays_at, stays) = stay.next()?;
                Some(Step {
                    path: whole(&goes)?,
                    size: goes.size,
                    sha256: nasdedup_core::hash::hex(&goes.hash?),
                    stays: stays_at,
                    stays_mtime_ns: stays.mtime_ns,
                    stays_here: stays.also.is_none(),
                })
            };
            let steps: Vec<Step> = items.into_iter().filter_map(step).collect();
            let folder = path.with_file_name("cleanup");
            let file = folder.join(format!("{}.ps1", script::file_name(&list.name)));
            let text = script::powershell(&list.name, &local_time().to_string(), &steps);
            // The app's own folder, never one of the user's.
            #[allow(clippy::disallowed_methods)]
            let written =
                std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&file, text));
            written.map_err(|e| Failure::from_io(&e, "writing the script"))?;
            Ok(FilesEffect::Written {
                path: file,
                files: steps.len(),
                left_out: all - steps.len(),
            })
        }
    }
}
