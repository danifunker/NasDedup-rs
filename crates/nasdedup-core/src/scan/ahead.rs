//! Looking at several folders at once before they are gone through. The disk and, on a share, the
//! other machine answer many questions side by side sooner than one after another.
//!
//! What is seen so is soon used or looked at again ([`Looked::is_fresh`]): hashing the files of one
//! folder can take an hour, in which the next one changes.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use super::{SyncMarks, Walker};
use crate::platform::{self, FileMeta, Kind};
use crate::store::Row;

/// Folders looked at together.
pub(super) const FOLDERS: usize = 16;

/// Files of a folder that are asked for by one thread at least.
const FILES: usize = 4;

const FRESH: Duration = Duration::from_secs(10);

/// What was learned of one thing in a folder.
pub(super) enum Seen {
    /// It is excluded, or the scan was stopped.
    Skipped,
    Whole(FileMeta),
    /// What the folder says of a file: see [`platform::Listed`].
    Told(FileMeta),
    /// It could not be looked at; with what the folder says of it.
    Failed(io::Error, Option<FileMeta>),
}

pub(super) struct Child {
    pub name: String,
    pub path: PathBuf,
    pub slashed: String,
    pub seen: Seen,
}

pub(super) struct Looked {
    at: Instant,
    /// Sorted by name.
    pub children: Vec<Child>,
    pub errors: Vec<io::Error>,
    /// Whose mark is in it, if the scan looks for that.
    pub provider: Option<&'static str>,
}

impl Looked {
    pub fn is_fresh(&self) -> bool {
        self.at.elapsed() < FRESH
    }
}

impl Walker<'_> {
    /// Look at these folders side by side. With `true` every file is asked for all it is, and
    /// else only those of which the folder says nothing.
    pub(super) fn look_at(
        &self,
        folders: &[(&Path, bool)],
        marks: SyncMarks,
    ) -> Vec<io::Result<Looked>> {
        let each = || {
            folders
                .par_iter()
                .map(|(dir, all)| self.look(dir, *all, marks))
        };
        self.pool.install(|| each().collect())
    }

    fn look(&self, dir: &Path, all: bool, marks: SyncMarks) -> io::Result<Looked> {
        if self.opts.fail_dirs.iter().any(|p| p == dir) {
            let text = "permission denied (injected)";
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, text));
        }
        let at = Instant::now();
        let mut listing = platform::list(dir)?;
        if self.opts.vanished_dirs.iter().any(|p| p == dir) {
            listing.entries.clear();
        }
        let entries = listing.entries.into_iter();
        let entries: Vec<_> = entries
            .map(|e| (platform::name_to_text(&e.name), e))
            .collect();
        let provider = match marks {
            SyncMarks::Ignore => None,
            _ => {
                let mut names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
                names.sort_unstable();
                platform::marked(dir, names)
            }
        };
        let out = provider.is_some() && marks == SyncMarks::LeaveOut;
        let see = |(name, e): (String, platform::Listed)| {
            let path = dir.join(&e.name);
            let slashed = platform::slashed(&path);
            let seen = if out || self.monitor.cancelled() || self.is_skipped(&path, &slashed) {
                Seen::Skipped
            } else {
                match e.meta.map(|m| self.trusted(m)) {
                    Some(meta) if e.whole => Seen::Whole(meta),
                    Some(meta) if !all => Seen::Told(meta),
                    told => self.ask(&path, told),
                }
            };
            Child {
                name,
                path,
                slashed,
                seen,
            }
        };
        let entries = entries.into_par_iter().with_min_len(FILES);
        let mut children: Vec<Child> = entries.map(see).collect();
        children.sort_unstable_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
        Ok(Looked {
            at,
            children,
            errors: listing.errors,
            provider,
        })
    }

    fn ask(&self, path: &Path, told: Option<FileMeta>) -> Seen {
        match platform::stat(path) {
            Ok(meta) => Seen::Whole(self.trusted(meta)),
            Err(e) => Seen::Failed(e, told),
        }
    }

    /// Metadata as this volume can be trusted with it.
    fn trusted(&self, mut meta: FileMeta) -> FileMeta {
        if !self.vol.keeps_file_ids() {
            meta.file_id = None;
        }
        meta
    }

    /// Take what a folder says of its files where that shows that nothing changed, and ask for
    /// all others.
    pub(super) fn settle(
        &self,
        children: &mut [Child],
        known: &std::collections::HashMap<String, Row>,
        level: u8,
    ) {
        let settle = |child: &mut Child| {
            let Seen::Told(told) = &mut child.seen else {
                return;
            };
            let row = known.get(&child.name);
            if let Some(row) = row.filter(|r| self.stands(r, told, &child.slashed, level)) {
                // Of a file the system keeps compressed, a folder says more than it takes.
                (told.nlink, told.allocated) = (row.nlink, row.allocated);
                child.seen = Seen::Whole(told.clone());
            } else {
                let told = told.clone();
                child.seen = match self.monitor.cancelled() {
                    true => Seen::Skipped,
                    false => self.ask(&child.path, Some(told)),
                };
            }
        };
        let open = |c: &Child| matches!(c.seen, Seen::Told(_));
        if children.iter().any(open) {
            let each = || children.par_iter_mut().with_min_len(FILES).for_each(settle);
            self.pool.install(each);
        }
    }

    /// Whether a row can stay as it is by what the folder says. That may be old for a file with
    /// several names, and says too little to write a row anew.
    fn stands(&self, row: &Row, told: &FileMeta, slashed: &str, level: u8) -> bool {
        let has_all = || {
            let wanted = self.opts.rules.level_for_file(slashed, level);
            row.content_hash.is_some() || self.opts.quick || wanted < 2
        };
        row.nlink == Some(1)
            && told.file_id.is_some()
            && told.kind == Kind::File
            && super::is_same(row, told)
            && !self.verify_selected(row.entry_id)
            && has_all()
    }
}
