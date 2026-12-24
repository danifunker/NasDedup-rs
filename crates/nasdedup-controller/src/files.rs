//! The files behind the home screen's lines, one by one: listing them, where each one's copies are,
//! what is wanted twice, and the cleanup lists.

use std::path::PathBuf;
use std::sync::Arc;

use nasdedup_core::cleanup::{self, CleanupItem, CleanupList, Place};
use nasdedup_core::{junk, whereabouts, Db};

use crate::job::{Job, Notify};
use crate::script::{self, Plan, Step};
use crate::share;
use crate::{
    local_time, Controller, Failure, FileCopy, FileRow, Group, JunkRow, Kept, Pick, Reason,
    VolumeStatus,
};

/// Files listed of one group. More would take more memory than a list is worth.
pub const MOST: usize = 200_000;

/// What a page has for a cleanup list.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub picks: Vec<Pick>,
    /// Rows that stand for many small files.
    pub scattered: Vec<JunkRow>,
    /// Folders whose files are all somewhere else as well.
    pub folders: Vec<Place>,
}

impl Wanted {
    pub fn is_empty(&self) -> bool {
        self.picks.is_empty() && self.scattered.is_empty() && self.folders.is_empty()
    }

    /// Every single file or whole folder of it, looked up in `index`.
    pub fn picks(self, index: &Db) -> anyhow::Result<Vec<Pick>> {
        let mut out = self.picks;
        for row in &self.scattered {
            let of = |place| Pick {
                place,
                reason: Reason::Junk,
                ..Pick::default()
            };
            out.extend(junk::gathered(index, row)?.into_iter().map(of));
        }
        for (volume, folder) in &self.folders {
            let of = |place| Pick {
                place,
                ..Pick::default()
            };
            let files = cleanup::files_in(index, volume, folder)?;
            out.extend(files.into_iter().map(of));
        }
        Ok(out)
    }
}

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
    /// Put files on a list, each for its own reason.
    Add {
        list: Option<i64>,
        wanted: Wanted,
        /// The index they are from, when it is not the own one.
        index: Option<PathBuf>,
    },
    /// Write the script for a list into a folder of ours.
    Script {
        list: CleanupList,
        plan: Box<Plan>,
        volumes: Vec<VolumeStatus>,
        for_good: bool,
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
    /// Files were put on a list.
    Added {
        list: i64,
        files: usize,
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

/// This computer's index and, if it has one, its copy of the hub's.
fn indexes<'a>(own: &'a Db, shared: &'a Option<Db>) -> Vec<&'a Db> {
    std::iter::once(own).chain(shared).collect()
}

fn list_of(
    db: &Db,
    shared: &Option<Db>,
    wanted: Option<i64>,
) -> Result<Option<CleanupList>, Failure> {
    let mut all = cleanup::lists_among(db, &indexes(db, shared))?.into_iter();
    Ok(match wanted {
        Some(id) => all.find(|l| l.list_id == id),
        None => all.next(),
    })
}

fn act(path: &std::path::Path, action: FilesAction) -> Result<FilesEffect, Failure> {
    let mut db = Db::open(path)?;
    let shared = share::current(path).and_then(|(p, _)| Db::open(&p).ok());
    let lists = |db: &Db| {
        let all = cleanup::lists_among(db, &indexes(db, &shared))?;
        Ok(FilesEffect::Lists(all))
    };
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
            let list = match list_of(&db, &shared, wanted)? {
                None if wanted.is_none() => {
                    cleanup::create(&db, "Cleanup")?;
                    list_of(&db, &shared, None)?
                }
                found => found,
            };
            let items = match &list {
                Some(list) => cleanup::items_among(&db, &indexes(&db, &shared), list.list_id)?,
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
        FilesAction::Add {
            list,
            wanted,
            index,
        } => {
            let index = index.map(|p| Db::open(&p)).transpose()?;
            let picks = wanted.picks(index.as_ref().unwrap_or(&db))?;
            let id = match list_of(&db, &shared, list)? {
                Some(list) => list.list_id,
                None => cleanup::create(&db, "Cleanup")?,
            };
            cleanup::add(&mut db, id, &picks)?;
            let files = picks.len();
            Ok(FilesEffect::Added { list: id, files })
        }
        FilesAction::Script {
            list,
            plan,
            volumes,
            for_good,
        } => {
            let items = cleanup::items_among(&db, &indexes(&db, &shared), list.list_id)?;
            let all = items.len();
            let steps = items.iter().filter_map(|i| plan.step(i, &volumes).ok());
            let steps: Vec<Step> = steps.collect();
            let folder = path.with_file_name("cleanup");
            let made = local_time().to_string();
            let (text, ending) =
                script::write(plan.runner.shell, &list.name, &made, &steps, for_good);
            let file = folder.join(format!("{}.{ending}", script::file_name(&list.name)));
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
