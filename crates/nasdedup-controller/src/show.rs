//! Read-only views of the agent's database, the built-in rules and this build.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nasdedup_core::figures::Figures;
use nasdedup_core::{
    db, documents, duplicates, figures, junk, only, photos, query, recheck, reference, search,
    siblings, songs, sorting, sync, videos, volumes, whereabouts, Db, Rules,
};
use serde::Serialize;

use crate::job::{Job, Notify};
use crate::{
    ContainerRow, Contents, Controller, DamagedFile, DocumentReport, DuplicateQuery,
    DuplicateReport, ErrorRow, ExtractedRow, Failure, FailureKind, FlagRow, Found, JunkReport,
    MediaFolder, OnlyReport, Overview, PhotoFacts, PhotoReport, ReferenceQuery, ReferenceReport,
    ScanRow, SenderRow, SiblingReport, SongFacts, SongReport, SortedRow, SpaceReport, UsageRow,
    VideoFacts, VideoReport, VolumeStatus,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowAction {
    /// The newest scans, at most this many.
    Scans {
        limit: u32,
    },
    /// Every path one scan could not read.
    Errors {
        scan: i64,
    },
    /// Every volume in the index, and whether it is connected.
    Volumes,
    /// The same as the index has them, for a program that sees none of the disks.
    KnownVolumes,
    /// Where a volume's space went: one scan's, or each volume's latest.
    Space {
        scan: Option<i64>,
    },
    /// Usage per account and per home folder.
    Usage,
    /// Rolled-up folders worth a closer look.
    Flags,
    /// What is there more than once, at most this many items.
    Duplicates(DuplicateQuery),
    /// What is in the reference set already, and what is not.
    Reference(ReferenceQuery),
    /// Archives whose files all lie on disk as well.
    Extracted,
    /// Archives and disk images that hold mostly what another or a folder does, at most this many.
    Siblings {
        limit: usize,
    },
    /// Songs that are there in several versions, and what each music folder has of its own.
    /// Duplicates, unpacked archives and the reference set together, as a page shows them.
    Figures,
    Songs,
    /// Films and episodes in several files.
    Videos,
    /// Pictures in several files.
    Photos,
    /// Every song, video and picture of some folders, and whether others have it.
    SortOut {
        messy: Vec<MediaFolder>,
        tidy: Vec<MediaFolder>,
    },
    /// The same by where the folders are now.
    SortOutPaths {
        messy: Vec<PathBuf>,
        tidy: Vec<PathBuf>,
    },
    /// The user's word on whether two songs are the same.
    Answer {
        one: String,
        other: String,
        same: bool,
    },
    /// Documents with much the same text.
    Documents,
    /// What may be tidied up.
    Junk,
    /// Files that were damaged on the disk, and where a good copy is.
    Damaged,
    /// Files whose copies are all on one disk.
    Only,
    /// Every copy of what has these words in its name or folder.
    Search {
        text: String,
        inside: bool,
        limit: usize,
    },
    /// The computers that send their index here.
    Computers,
    /// Where else the files of each computer are.
    Whereabouts,
    /// Every archive that has been opened.
    Containers,
    /// What is inside one archive.
    Contents {
        file: PathBuf,
    },
    /// The rules compiled into this build.
    Rules,
    Version,
}

#[derive(Debug)]
pub enum ShowEffect {
    Scans(Vec<ScanRow>),
    Errors {
        scan: i64,
        rows: Vec<ErrorRow>,
    },
    Volumes(Vec<VolumeStatus>),
    Space(Vec<SpaceReport>),
    Usage(Vec<UsageRow>),
    Flags(Vec<FlagRow>),
    Duplicates(DuplicateReport),
    Reference(ReferenceReport),
    Extracted(Vec<ExtractedRow>),
    Siblings(SiblingReport),
    /// Kept by the last check; `None` when there are none yet and this only looks on.
    Figures(Option<Box<Figures>>),
    Songs(SongReport),
    Videos(VideoReport),
    Photos(PhotoReport),
    SortedOut(Sorted),
    /// It is stored, and the songs are to be read again.
    Answered,
    Documents(DocumentReport),
    Junk(JunkReport),
    Only(OnlyReport),
    Damaged(Vec<DamagedFile>),
    Found(Found),
    Computers(Vec<SenderRow>),
    Whereabouts(Overview),
    Containers(Vec<ContainerRow>),
    Contents(Contents),
    Rules(RulesInfo),
    Version(VersionInfo),
    Failed(Failure),
}

#[derive(Debug, Clone, Serialize)]
pub struct RulesInfo {
    pub version: String,
    pub toml: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionInfo {
    pub version: String,
    pub schema_version: u32,
    pub handlers: Vec<&'static str>,
}

pub struct ShowController {
    notify: Arc<dyn Notify>,
    db: PathBuf,
    /// Another index to answer from, but for what is about this computer alone.
    other: Option<PathBuf>,
    /// Work nothing out that a round works out at its end.
    kept_only: bool,
    app_version: String,
    /// Queries still running, oldest first; each answers on its own.
    jobs: Vec<Job<(), ShowEffect>>,
    /// Held by a query that reads the whole index.
    turn: Arc<Mutex<()>>,
}

impl ShowController {
    pub fn new(notify: Arc<dyn Notify>, db: PathBuf, app_version: &str) -> Self {
        ShowController {
            notify,
            db,
            other: None,
            kept_only: false,
            app_version: app_version.to_string(),
            jobs: Vec::new(),
            turn: Arc::default(),
        }
    }

    /// For looking on while something else fills the index: it must neither wait for a look at
    /// it, nor be slowed down by one.
    pub fn looking_on(self) -> Self {
        ShowController {
            kept_only: true,
            ..self
        }
    }

    /// Answer from this index from now on, or from the own one again.
    pub fn look_at(&mut self, other: Option<PathBuf>) {
        self.other = other;
    }

    fn query(&mut self, run: impl FnOnce(&Db) -> anyhow::Result<ShowEffect> + Send + 'static) {
        let path = self.other.clone().unwrap_or_else(|| self.db.clone());
        self.query_in(path, run);
    }

    /// For one that reads the whole index and keeps much of it in memory. Looking on, only one at a
    /// time does: a NAS has little of it, and the work looked on at needs it.
    fn large_query(
        &mut self,
        run: impl FnOnce(&Db) -> anyhow::Result<ShowEffect> + Send + 'static,
    ) {
        let turn = self.kept_only.then(|| Arc::clone(&self.turn));
        self.query(move |db| {
            let turn = turn.as_ref().map(|t| t.lock());
            let found = run(db);
            drop(turn);
            found
        });
    }

    fn query_in(
        &mut self,
        path: PathBuf,
        run: impl FnOnce(&Db) -> anyhow::Result<ShowEffect> + Send + 'static,
    ) {
        let kept_only = self.kept_only;
        self.jobs
            .push(Job::start("show", Arc::clone(&self.notify), move |_| {
                let db = open(&path)?;
                Ok(run(&match kept_only {
                    true => db.only_what_is_kept(),
                    false => db,
                })?)
            }));
    }
}

fn open(path: &Path) -> Result<Db, Failure> {
    // Looking must not create an empty database.
    if !path.exists() {
        return Err(Failure::new(
            FailureKind::NotFound,
            format!(
                "no database at {}; nothing has been scanned into it",
                path.display()
            ),
        ));
    }
    Ok(Db::open(path)?)
}

/// The files of folders that are sorted out.
#[derive(Debug, Clone, Default)]
pub struct Sorted {
    pub songs: Vec<SortedRow<SongFacts>>,
    pub videos: Vec<SortedRow<VideoFacts>>,
    pub photos: Vec<SortedRow<PhotoFacts>>,
}

fn sort_out(db: &Db, messy: &[MediaFolder], tidy: &[MediaFolder]) -> anyhow::Result<Sorted> {
    Ok(Sorted {
        songs: songs::sort_out(db, messy, tidy)?,
        videos: videos::sort_out(db, messy, tidy)?,
        photos: photos::sort_out(db, messy, tidy)?,
    })
}

impl Controller for ShowController {
    type Action = ShowAction;
    type Effect = ShowEffect;

    fn apply(&mut self, action: ShowAction) -> Vec<ShowEffect> {
        match action {
            ShowAction::Rules => {
                let rules = Rules::builtin();
                return vec![ShowEffect::Rules(RulesInfo {
                    version: rules.version().to_string(),
                    toml: rules.text().to_string(),
                })];
            }
            ShowAction::Version => {
                return vec![ShowEffect::Version(VersionInfo {
                    version: self.app_version.clone(),
                    schema_version: db::SCHEMA_VERSION,
                    handlers: nasdedup_handlers::compiled_features(),
                })];
            }
            ShowAction::Scans { limit } => {
                self.query(move |db| Ok(ShowEffect::Scans(query::scans(db, limit)?)));
            }
            ShowAction::Volumes => {
                self.query(|db| Ok(ShowEffect::Volumes(volumes::list(db)?)));
            }
            ShowAction::KnownVolumes => {
                self.query(|db| Ok(ShowEffect::Volumes(volumes::list_against(db, &[])?)));
            }
            ShowAction::Space { scan } => {
                self.query(move |db| Ok(ShowEffect::Space(query::space(db, scan)?)));
            }
            ShowAction::Usage => self.query(|db| Ok(ShowEffect::Usage(query::usage(db)?))),
            ShowAction::Flags => self.query(|db| Ok(ShowEffect::Flags(query::flags(db)?))),
            ShowAction::Duplicates(q) => {
                self.large_query(move |db| {
                    Ok(ShowEffect::Duplicates(duplicates::duplicates(db, &q)?))
                });
            }
            ShowAction::Reference(q) => {
                self.large_query(move |db| {
                    Ok(ShowEffect::Reference(reference::reference(db, &q)?))
                });
            }
            ShowAction::Extracted => {
                self.large_query(|db| Ok(ShowEffect::Extracted(duplicates::extracted(db)?)));
            }
            ShowAction::Siblings { limit } => {
                self.query(move |db| Ok(ShowEffect::Siblings(siblings::siblings(db, limit)?)));
            }
            ShowAction::Figures => self.large_query(|db| {
                let found = figures::figures(db)?;
                Ok(ShowEffect::Figures(found.map(Box::new)))
            }),
            ShowAction::Songs => self.query(|db| Ok(ShowEffect::Songs(songs::songs(db)?))),
            ShowAction::Photos => self.query(|db| Ok(ShowEffect::Photos(photos::photos(db)?))),
            ShowAction::Videos => self.query(|db| Ok(ShowEffect::Videos(videos::videos(db)?))),
            ShowAction::SortOut { messy, tidy } => {
                self.query(move |db| Ok(ShowEffect::SortedOut(sort_out(db, &messy, &tidy)?)))
            }
            ShowAction::SortOutPaths { messy, tidy } => self.query(move |db| {
                let of = |all: &[PathBuf]| -> anyhow::Result<Vec<MediaFolder>> {
                    all.iter().map(|p| sorting::folder_at(db, p)).collect()
                };
                let (messy, tidy) = (of(&messy)?, of(&tidy)?);
                Ok(ShowEffect::SortedOut(sort_out(db, &messy, &tidy)?))
            }),
            ShowAction::Answer { one, other, same } => self.query(move |db| {
                songs::answer(db, &one, &other, Some(same))?;
                Ok(ShowEffect::Answered)
            }),
            ShowAction::Documents => {
                self.query(|db| Ok(ShowEffect::Documents(documents::documents(db)?)));
            }
            ShowAction::Junk => self.query(|db| Ok(ShowEffect::Junk(junk::junk(db)?))),
            ShowAction::Damaged => {
                self.query(|db| Ok(ShowEffect::Damaged(recheck::damaged(db)?)));
            }
            ShowAction::Only => self.query(|db| Ok(ShowEffect::Only(only::only(db)?))),
            ShowAction::Search {
                text,
                inside,
                limit,
            } => self
                .query(move |db| Ok(ShowEffect::Found(search::search(db, &text, inside, limit)?))),
            ShowAction::Computers => {
                self.query(|db| Ok(ShowEffect::Computers(sync::senders(db)?)));
            }
            ShowAction::Whereabouts => {
                let own = self.db.clone();
                self.query_in(own, |db| {
                    Ok(ShowEffect::Whereabouts(whereabouts::overview(db)?))
                });
            }
            ShowAction::Containers => {
                self.query(|db| Ok(ShowEffect::Containers(query::containers(db)?)));
            }
            ShowAction::Contents { file } => {
                self.query(move |db| Ok(ShowEffect::Contents(query::contents(db, &file)?)));
            }
            ShowAction::Errors { scan } => self.query(move |db| {
                Ok(ShowEffect::Errors {
                    scan,
                    rows: query::scan_errors(db, scan)?,
                })
            }),
        }
        Vec::new()
    }

    fn tick(&mut self) -> Vec<ShowEffect> {
        let mut effects = Vec::new();
        self.jobs.retain(|job| match job.take_outcome() {
            None => true,
            Some(outcome) => {
                effects.push(outcome.unwrap_or_else(ShowEffect::Failed));
                false
            }
        });
        effects
    }
}
