//! Cleanup lists for a shell that answers one question at a time, such as the hub's web pages. The
//! lists are in one database and the files they name in another: see `nasdedup_core::cleanup`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nasdedup_core::cleanup::{self, Place};
use nasdedup_core::{sync, volumes, Db};

use crate::files::Wanted;
use crate::script::places::LeftOut;
use crate::script::{self, Owner, Plan, Root, Runner};
use crate::{local_time, CleanupItem, CleanupList, Failure, FailureKind};

/// Where the folders are written, in the database with the lists.
const PREFIXES: &str = "script_prefixes";

type Prefixes = BTreeMap<String, BTreeMap<String, String>>;

pub struct Lists {
    lists: PathBuf,
    index: PathBuf,
    /// What the NAS is called on the network.
    server: String,
}

/// What a script for a list would be like.
pub struct Outlook {
    pub runners: Vec<Runner>,
    pub runner: Runner,
    /// Every drive, share or disk, how it is written there, and whether the user said so.
    pub roots: Vec<(Root, Option<String>, bool)>,
    pub ready: u64,
    pub bytes: u64,
    /// Files that cannot be reached from there.
    pub unreached: u64,
}

pub struct Script {
    pub name: String,
    pub text: String,
}

impl Lists {
    pub fn new(lists: &Path, index: &Path, server: &str) -> Self {
        Lists {
            lists: lists.to_path_buf(),
            index: index.to_path_buf(),
            server: server.to_string(),
        }
    }

    fn open(&self) -> Result<(Db, Db), Failure> {
        Ok((Db::open(&self.lists)?, Db::open(&self.index)?))
    }

    pub fn all(&self) -> Result<Vec<CleanupList>, Failure> {
        let (lists, index) = self.open()?;
        Ok(cleanup::lists_in(&lists, &index)?)
    }

    pub fn one(&self, id: i64) -> Result<(CleanupList, Vec<CleanupItem>), Failure> {
        let (lists, index) = self.open()?;
        let mut all = cleanup::lists_in(&lists, &index)?.into_iter();
        let list = all.find(|l| l.list_id == id);
        let gone = || Failure::new(FailureKind::NotFound, "this cleanup list is gone");
        let list = list.ok_or_else(gone)?;
        Ok((list, cleanup::items_in(&lists, &index, id)?))
    }

    /// Put files on the newest list, made when there is none. Gives the list, and how many.
    pub fn add(&self, wanted: Wanted) -> Result<(i64, usize), Failure> {
        let (mut lists, index) = self.open()?;
        let picks = wanted.picks(&index)?;
        let id = match cleanup::lists(&lists)?.first() {
            Some(newest) => newest.list_id,
            None => cleanup::create(&lists, "Cleanup")?,
        };
        cleanup::add(&mut lists, id, &picks)?;
        Ok((id, picks.len()))
    }

    pub fn create(&self) -> Result<i64, Failure> {
        let lists = Db::open(&self.lists)?;
        let n = cleanup::lists(&lists)?.len() + 1;
        Ok(cleanup::create(&lists, &format!("Cleanup {n}"))?)
    }

    pub fn rename(&self, id: i64, name: &str) -> Result<(), Failure> {
        Ok(cleanup::rename(&Db::open(&self.lists)?, id, name)?)
    }

    pub fn remove(&self, id: i64) -> Result<(), Failure> {
        Ok(cleanup::remove(&mut Db::open(&self.lists)?, id)?)
    }

    pub fn take_off(&self, id: i64, places: &[Place]) -> Result<(), Failure> {
        let mut lists = Db::open(&self.lists)?;
        Ok(cleanup::pick(&mut lists, id, places, false)?)
    }

    /// The NAS, every computer that sends its index, and any other.
    fn runners(index: &Db) -> Result<Vec<Runner>, Failure> {
        let mut out = Runner::all_of(&Owner::Nas, "linux");
        for c in sync::senders(index)? {
            out.extend(Runner::all_of(&Owner::Computer(c.hostname), &c.os));
        }
        for (name, os) in [
            ("another Windows PC", "windows"),
            ("another Mac", "macos"),
            ("another Linux PC", "linux"),
        ] {
            out.extend(Runner::all_of(&Owner::Computer(name.into()), os));
        }
        Ok(out)
    }

    fn prefixes(lists: &Db) -> Result<Prefixes, Failure> {
        let kept = lists.meta(PREFIXES)?;
        Ok(kept
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default())
    }

    fn plan(&self, lists: &Db, index: &Db, runner: &str) -> Result<(Vec<Runner>, Plan), Failure> {
        let all = Self::runners(index)?;
        let chosen = all.iter().find(|r| r.id() == runner).unwrap_or(&all[0]);
        let plan = Plan {
            here: Owner::Nas,
            server: self.server.clone(),
            prefixes: Self::prefixes(lists)?
                .remove(&chosen.id())
                .unwrap_or_default(),
            runner: chosen.clone(),
        };
        Ok((all, plan))
    }

    pub fn outlook(&self, items: &[CleanupItem], runner: &str) -> Result<Outlook, Failure> {
        let (lists, index) = self.open()?;
        let (runners, plan) = self.plan(&lists, &index, runner)?;
        let volumes = volumes::list_against(&index, &[])?;
        let (mut ready, mut bytes, mut unreached) = (0, 0, 0);
        for i in items {
            match plan.step(i, &volumes) {
                Ok(_) => (ready, bytes) = (ready + 1, bytes + i.bytes),
                Err(LeftOut::Obstacle) => {}
                Err(_) => unreached += 1,
            }
        }
        let roots = plan.roots(items, &volumes).into_iter().map(|r| {
            let said = plan.prefixes.contains_key(&r.id());
            let written = plan.prefix(&r);
            (r, written, said)
        });
        Ok(Outlook {
            roots: roots.collect(),
            runner: plan.runner.clone(),
            runners,
            ready,
            bytes,
            unreached,
        })
    }

    /// Remember what folders are called where a script runs; an empty name for the usual one.
    pub fn call(&self, runner: &str, names: &[(String, String)]) -> Result<(), Failure> {
        let (lists, index) = self.open()?;
        let runner = self.plan(&lists, &index, runner)?.1.runner.id();
        let mut all = Self::prefixes(&lists)?;
        let of = all.entry(runner).or_default();
        for (root, name) in names {
            match name.trim() {
                "" => of.remove(root),
                name => of.insert(root.clone(), name.to_string()),
            };
        }
        let text = serde_json::to_string(&all).map_err(anyhow::Error::from)?;
        Ok(lists.set_meta(PREFIXES, &text)?)
    }

    pub fn script(&self, id: i64, runner: &str, for_good: bool) -> Result<Script, Failure> {
        let (list, items) = self.one(id)?;
        let (lists, index) = self.open()?;
        let (_, plan) = self.plan(&lists, &index, runner)?;
        let volumes = volumes::list_against(&index, &[])?;
        let steps = items.iter().filter_map(|i| plan.step(i, &volumes).ok());
        let steps: Vec<_> = steps.collect();
        let made = local_time().to_string();
        let (text, ending) = script::write(plan.runner.shell, &list.name, &made, &steps, for_good);
        Ok(Script {
            name: format!("{}.{ending}", script::file_name(&list.name)),
            text,
        })
    }
}
