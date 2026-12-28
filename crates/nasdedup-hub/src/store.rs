//! The databases of the hub, all in its data folder:
//!
//! - **Its own index**, which its scans fill, like any computer's.
//! - **`computers/<id>.db`**, one for each computer that sends its index. Only that computer's sync
//!   writes to it, so a fault in one touches no other, and clearing a computer out is
//!   deleting its file.
//! - **`hub.db`**, everything together, for comparing. It is made from the others and holds nothing
//!   of its own: when it is damaged it is thrown away and made again. The reports read it
//!   as long as there are other computers, and else the hub's own index.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use nasdedup_controller::share;
use nasdedup_core::cleanup::Place;
use nasdedup_core::compare::{compare, read_in_full, CompareOptions, Which};
use nasdedup_core::db::WorkLock;
use nasdedup_core::revisit::{self, Seen};
use nasdedup_core::sync::Others;
use nasdedup_core::{alike, figures, recheck, siblings, songs, sync, whereabouts, Db, ScanMonitor};

/// How long to wait for another who brings the indexes together.
const PATIENCE: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
pub struct Store {
    own: PathBuf,
    all: PathBuf,
    computers: PathBuf,
    /// The hub's own files are being compared with a computer's.
    looking: Arc<AtomicBool>,
    /// Samples of files a computer wants to be certain of.
    asked: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The stamp of the combined index, once somebody asked for it.
    now: Arc<Mutex<Option<String>>>,
    /// The copy of it that computers fetch.
    shot: Arc<Mutex<Option<Snapshot>>>,
    /// How far bringing the indexes together is.
    together: Arc<(Mutex<Together>, Condvar)>,
}

/// Changes are counted, so that one that comes while the indexes are brought together is not
/// taken for one that is in there.
struct Together {
    changes: u64,
    /// So many of them are in the combined index, and since when.
    done: u64,
    at: Option<Instant>,
    running: bool,
    failed: Option<String>,
}

/// The web pages change the hub's own index without a word, so it is looked at again by then.
const OLD: Duration = Duration::from_secs(60 * 60);

/// A copy of the combined index at rest, and what each of its blocks is.
pub struct Snapshot {
    pub stamp: String,
    pub path: PathBuf,
    pub size: u64,
    pub sums: Vec<share::BlockSum>,
}

/// The thread that brings the indexes together ended, and why it failed if it did.
struct Ended(Store, Option<String>);

impl Drop for Ended {
    fn drop(&mut self) {
        let mut now = self.0.together();
        (now.running, now.failed) = (false, self.1.take());
        self.0.together.1.notify_all();
    }
}

/// Whatever becomes of a change, its stamp is looked at again.
struct News<'a>(&'a Store);

impl Drop for News<'_> {
    fn drop(&mut self) {
        self.0.is_news();
    }
}

struct Unwatched;
impl ScanMonitor for Unwatched {}

/// Whether an error means that the file itself is no good any more.
fn is_damaged(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        let text = c.to_string();
        text.contains("malformed") || text.contains("is not a database")
    })
}

/// Delete a database of ours, with what SQLite keeps beside it.
fn delete(db: &Path) -> Result<()> {
    for ending in ["", "-wal", "-shm"] {
        let mut name = db.as_os_str().to_owned();
        name.push(ending);
        match std::fs::remove_file(&name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("deleting {}", Path::new(&name).display()))
            }
            _ => {}
        }
    }
    Ok(())
}

impl Store {
    pub fn new(own: PathBuf, all: PathBuf) -> Self {
        Store {
            computers: own.with_file_name("computers"),
            own,
            all,
            looking: Arc::default(),
            asked: Arc::default(),
            now: Arc::default(),
            shot: Arc::default(),
            // What was there before this program started is not known to be in it.
            together: Arc::new((
                Mutex::new(Together {
                    changes: 1,
                    done: 0,
                    at: None,
                    running: false,
                    failed: None,
                }),
                Condvar::new(),
            )),
        }
    }

    /// The stamp of the combined index, empty while there is none. Asked every few seconds by each
    /// computer that waits for news, so no disk is touched while nothing happened.
    pub fn stamp(&self) -> Result<String> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = &*now {
            return Ok(known.clone());
        }
        let stamp = match self.all.exists() {
            true => share::stamp(&Db::open(&self.all)?)?,
            false => String::new(),
        };
        *now = Some(stamp.clone());
        Ok(stamp)
    }

    fn is_news(&self) {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The copy computers fetch, made anew when the index changed. Held while one is served.
    pub fn snapshot(&self) -> Result<MutexGuard<'_, Option<Snapshot>>> {
        let mut shot = self.shot.lock().unwrap_or_else(PoisonError::into_inner);
        let _alone = self.alone()?;
        if !self.all.exists() {
            bail!("the hub has no combined index yet");
        }
        let db = Db::open(&self.all)?;
        let stamp = share::stamp(&db)?;
        if shot.as_ref().is_none_or(|s| s.stamp != stamp) {
            let path = self.all.with_file_name("hub-snapshot.db");
            *shot = None;
            delete(&path)?;
            share::snapshot(&db, &path)?;
            *shot = Some(Snapshot {
                stamp,
                size: std::fs::metadata(&path)?.len(),
                sums: share::sums(&path)?,
                path,
            });
        }
        Ok(shot)
    }

    /// What the reports read now.
    pub fn shown(&self) -> &Path {
        match self.all.exists() {
            true => &self.all,
            false => &self.own,
        }
    }

    pub fn own(&self) -> &Path {
        &self.own
    }

    /// The index one computer sends. The ID comes from the network, so it must be one.
    fn of(&self, machine: &str) -> Result<PathBuf> {
        let plain = |b: u8| b.is_ascii_hexdigit() || b == b'-';
        if machine.len() != 36 || !machine.bytes().all(plain) {
            bail!("not the ID of a computer");
        }
        Ok(self.computers.join(format!("{machine}.db")))
    }

    pub fn is_id(&self, machine: &str) -> bool {
        self.of(machine).is_ok()
    }

    /// Open a computer's index, made anew when it is damaged: the computer then sends all again.
    pub fn open(&self, machine: &str) -> Result<Db> {
        let path = self.of(machine)?;
        match Db::open(&path) {
            Err(e) if is_damaged(&e) => {
                log::warn!("the index of a computer was damaged and is received anew: {e:#}");
                delete(&path)?;
                Db::open(&path)
            }
            opened => opened,
        }
    }

    /// Throw a computer's index away if that is what is wrong with it.
    pub fn check(&self, machine: &str, e: &anyhow::Error) {
        if is_damaged(e) {
            if let Err(e) = self.of(machine).and_then(|path| delete(&path)) {
                log::error!("a damaged index could not be deleted: {e:#}");
            }
        }
    }

    fn known(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let Ok(files) = std::fs::read_dir(&self.computers) else {
            return Ok(out);
        };
        for file in files {
            let name = file?.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".db").filter(|id| self.is_id(id));
            out.extend(id.map(String::from));
        }
        out.sort();
        Ok(out)
    }

    fn alone(&self) -> Result<WorkLock> {
        let until = Instant::now() + PATIENCE;
        loop {
            if let Some(lock) = WorkLock::take(&self.all)? {
                return Ok(lock);
            }
            if Instant::now() > until {
                bail!("another program has been at the combined index for too long");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Bring all together that changed, of every computer and of the hub itself, and work out
    /// what the pages show. Does nothing while there is no other computer.
    pub fn combine(&self) -> Result<()> {
        if self.known()?.is_empty() {
            return Ok(());
        }
        let _alone = self.alone()?;
        let _news = News(self);
        let changes = self.together().changes;
        match self.bring_together() {
            Err(e) if is_damaged(&e) => {
                log::warn!("the combined index was damaged and is made again: {e:#}");
                delete(&self.all)?;
                self.bring_together()?;
            }
            done => done?,
        }
        let mut now = self.together();
        (now.done, now.at) = (now.done.max(changes), Some(Instant::now()));
        self.together.1.notify_all();
        Ok(())
    }

    fn together(&self) -> MutexGuard<'_, Together> {
        let lock = self.together.0.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }

    /// A computer sent something.
    pub fn changed(&self) {
        self.together().changes += 1;
    }

    /// Whether all that changed until now is in the combined index, after waiting so long for it.
    /// That can take many minutes, and goes on on a thread of its own meanwhile.
    pub fn is_together(&self, within: Duration) -> Result<bool> {
        let until = Instant::now() + within;
        let mut now = self.together();
        if !now.running && now.at.is_some_and(|at| at.elapsed() > OLD) {
            now.changes += 1;
        }
        let wanted = now.changes;
        now.failed = now.failed.take().filter(|_| now.running);
        while now.done < wanted {
            if let Some(why) = &now.failed {
                bail!("the indexes could not be brought together: {why}");
            }
            if !now.running {
                let store = self.clone();
                let work = move || {
                    let mut ended = Ended(store, Some("it broke off".into()));
                    ended.1 = ended.0.combine().err().map(|e| format!("{e:#}"));
                };
                std::thread::Builder::new().spawn(work)?;
                now.running = true;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let waited = self.together.1.wait_timeout(now, left);
            now = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        Ok(true)
    }

    fn bring_together(&self) -> Result<()> {
        let mut all = Db::open(&self.all)?;
        let mut read_own = None;
        if self.own.exists() {
            let mut own = Db::open(&self.own)?;
            let me = own.machine_id(nasdedup_agent::cli::APP_VERSION)?;
            sync::combine(&mut own, &me, true, &mut all, &|| false)?;
            // The hub's next comparison samples what other computers have files of the same size of.
            sync::want(&mut own, &sync::wanted(&all, &me)?)?;
            // They are given on the pages, and kept where they are not made again.
            songs::copy_answers(&own, &mut all)?;
            read_own = Some(own);
        }
        for machine in self.known()? {
            // One that is no good must not keep the others out.
            let one = self
                .open(&machine)
                .and_then(|mut db| sync::combine(&mut db, &machine, false, &mut all, &|| false));
            if let Err(e) = one {
                if is_damaged(&e) && self.open(&machine).is_ok() {
                    return Err(e);
                }
                log::warn!("a computer's index was left out: {e:#}");
            }
        }
        // With the good copies the computers have, which are in there only now.
        if let Some(own) = &read_own {
            recheck::bring(own, &all)?;
        }
        // What the first page and the computers wait for comes first.
        whereabouts::refresh(&all, false, &|| false)?;
        figures::refresh(&all, false, &|| false)?;
        alike::refresh(&all, false, &|| false)?;
        siblings::refresh(&all, false, &|| false)
    }

    /// See whether these files of the hub are still there, and take those that are gone off the lists.
    /// While something else fills an index, one that changed waits for the next check.
    pub fn look_again(&self, places: &[Place]) -> Result<Seen> {
        let look = revisit::look(&Db::open(&self.own)?, places)?;
        let mut indexes = vec![&self.own];
        indexes.extend(Some(&self.all).filter(|all| all.exists()));
        for index in indexes {
            let alone = WorkLock::take(index)?;
            revisit::settle(&mut Db::open(index)?, &look, alone.is_some())?;
        }
        Ok(look.seen)
    }

    /// What to tell a computer of copies elsewhere.
    pub fn others(&self, machine: &str) -> Result<Others> {
        sync::others(&Db::open(&self.all)?, machine)
    }

    /// A computer wants to be certain of files with these samples. Only of those it has itself.
    pub fn ask_for(&self, machine: &str, samples: &[String]) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let db = self.open(machine)?;
        let mut has = db.conn.prepare(
            "SELECT EXISTS (SELECT 1 FROM samples s JOIN entries e ON e.entry_id = s.entry_id
             WHERE s.sample = ?1 AND e.deleted_in_scan IS NULL)",
        )?;
        for text in samples {
            let byte = |i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok();
            let sample: Option<Vec<u8>> = (0..64).step_by(2).map(byte).collect();
            let Some(sample) = sample.filter(|_| text.len() == 64) else {
                bail!("not a sample");
            };
            if has.query_row([&sample], |r| r.get(0))? {
                let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
                if !asked.contains(&sample) {
                    asked.push(sample);
                }
            }
        }
        Ok(())
    }

    /// Sample those of the hub's own files a computer has some of the same size of, on a thread
    /// of its own. Without it the user would only see them after the next round. Says whether
    /// it is at it; a scan that runs does the same at its end.
    pub fn look_closer(&self) -> bool {
        if self.looking.swap(true, Ordering::AcqRel) {
            return true;
        }
        let store = self.clone();
        let look = move || {
            if let Err(e) = store.look() {
                log::warn!("the hub's own files were not compared: {e:#}");
            }
            store.looking.store(false, Ordering::Release);
        };
        match self.left_to_sample() {
            Ok(true) if std::thread::Builder::new().spawn(look).is_ok() => return true,
            Ok(_) => {}
            Err(e) => log::warn!("what is left to compare is not known: {e:#}"),
        }
        self.looking.store(false, Ordering::Release);
        false
    }

    /// Bring together what is left from before, and list the files the pages show, which an index
    /// lacks after an update. On a thread of its own, since that can take minutes and the pages
    /// should be there meanwhile. A scan lists them at its end as well.
    pub fn catch_up(&self) {
        let (own, store) = (self.own.clone(), self.clone());
        let list = move || -> Result<()> {
            // Without a scan there is nothing to list.
            while own.exists() && Db::open(&own)?.meta("machine_id")?.is_some() {
                let db = Db::open(&own)?;
                let listed = whereabouts::is_listed(&db)?;
                if listed && figures::is_known(&db)? {
                    break;
                }
                match WorkLock::take(&own)? {
                    Some(_alone) => {
                        whereabouts::refresh(&db, !listed, &|| false)?;
                        figures::refresh(&db, false, &|| false)?;
                    }
                    None => std::thread::sleep(Duration::from_secs(5)),
                }
            }
            Ok(())
        };
        let list = move || {
            if let Err(e) = store.combine() {
                log::warn!("the indexes could not be brought together: {e:#}");
            }
            if let Err(e) = list() {
                log::warn!("the files that are there more than once were not listed: {e:#}");
            }
        };
        if let Err(e) = std::thread::Builder::new().spawn(list) {
            log::warn!("no thread to list files on: {e}");
        }
    }

    fn left_to_sample(&self) -> Result<bool> {
        let asked = !self
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        Ok(self.own.exists()
            && (asked || nasdedup_core::compare::left_to_sample(&Db::open(&self.own)?)?))
    }

    /// Sample, and read what was asked for, until nothing is left. Waits for a scan to end.
    fn look(&self) -> Result<()> {
        let options = CompareOptions {
            low_priority: true,
            ..CompareOptions::default()
        };
        while self.left_to_sample()? {
            let Some(alone) = WorkLock::take(&self.own)? else {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            };
            let mut own = Db::open(&self.own)?;
            let mut read = compare(&mut own, &options, &Unwatched)?;
            let asked = {
                let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
                std::mem::take(&mut *asked)
            };
            if !asked.is_empty() {
                let more = read_in_full(&mut own, &Which::Samples(asked), &options, &Unwatched)?;
                read.hashed += more.hashed;
            }
            drop((own, alone));
            if read.sampled + read.hashed == 0 {
                // Files that are gone or cannot be read: the next scan sees to them.
                break;
            }
            self.combine()?;
        }
        Ok(())
    }

    /// The sizes to ask a computer about.
    pub fn wanted(&self, machine: &str) -> Result<Vec<u64>> {
        sync::wanted(&Db::open(&self.all)?, machine)
    }

    /// Clear a computer out: its index, and all that came from it.
    pub fn clear(&self, machine: &str) -> Result<()> {
        let path = self.of(machine)?;
        let _alone = self.alone()?;
        let _news = News(self);
        delete(&path)?;
        if self.known()?.is_empty() {
            return delete(&self.all);
        }
        if self.all.exists() {
            let mut all = Db::open(&self.all)?;
            sync::purge(&mut all, machine)?;
            whereabouts::refresh(&all, true, &|| false)?;
            figures::refresh(&all, true, &|| false)?;
            alike::refresh(&all, true, &|| false)?;
            siblings::refresh(&all, true, &|| false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn an_id_from_the_network_is_never_a_path() {
        let store = Store::new("data/own.db".into(), "data/hub.db".into());
        assert!(store.is_id(PC));
        for bad in [
            "",
            "..",
            "../../etc/passwd",
            &PC.replace('1', "/"),
            &PC[1..],
        ] {
            assert!(!store.is_id(bad), "{bad}");
        }
    }

    // After an update nobody has to wait for the next check to see the files again.
    #[test]
    fn the_lists_of_files_are_made_when_the_hub_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("own.db");
        let store = Store::new(own.clone(), tmp.path().join("all.db"));
        let db = Db::open(&own).unwrap();
        db.machine_id("test").unwrap();
        assert!(!whereabouts::is_listed(&db).unwrap());
        store.catch_up();
        let until = Instant::now() + Duration::from_secs(20);
        while !whereabouts::is_listed(&db).unwrap() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // A computer is answered soon, however long the hub is at its indexes.
    #[test]
    fn nobody_waits_for_indexes_that_are_brought_together() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path().join("own.db"), tmp.path().join("hub.db"));
        let pc = store.open(PC).unwrap();
        let sql = "INSERT INTO machines (machine_id, hostname, os, arch, agent_version)
                   VALUES (?1, 'PC', '', '', '')";
        pc.conn.execute(sql, [PC]).unwrap();
        drop(pc);
        let long = Duration::from_secs(30);
        let short = Duration::from_millis(50);
        let busy = store.alone().unwrap();
        assert!(!store.is_together(short).unwrap());
        assert!(!store.is_together(short).unwrap());
        drop(busy);
        assert!(store.is_together(long).unwrap());
        // With nothing new it is not done again, and with something it is.
        let busy = store.alone().unwrap();
        assert!(store.is_together(short).unwrap());
        store.changed();
        assert!(!store.is_together(short).unwrap());
        // This one came too late for the one that runs by now.
        drop(busy);
        store.changed();
        assert!(store.is_together(long).unwrap());
        let now = store.together();
        assert_eq!(now.done, now.changes);
    }

    #[test]
    fn a_damaged_index_is_made_again_and_a_cleared_one_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path().join("own.db"), tmp.path().join("hub.db"));
        store.combine().unwrap();
        assert_eq!(store.shown(), store.own());
        let pc = store.open(PC).unwrap();
        pc.conn
            .execute(
                "INSERT INTO machines (machine_id, hostname, os, arch, agent_version)
                 VALUES (?1, 'PC', '', '', '')",
                [PC],
            )
            .unwrap();
        drop(pc);
        store.combine().unwrap();
        assert!(store.shown().ends_with("hub.db"));
        let noise = vec![b'x'; 9000];
        std::fs::write(tmp.path().join("hub.db"), &noise).unwrap();
        store.combine().unwrap();
        assert!(store.wanted(PC).unwrap().is_empty());
        store.clear(PC).unwrap();
        assert_eq!(store.shown(), store.own());
        assert!(!store.of(PC).unwrap().exists());
    }

    // Asked for on 2026-12-24: the hub's damaged file is shown with the good copy another computer
    // has, and stays shown when the pages are worked out anew.
    #[test]
    fn a_damaged_file_is_shown_with_the_good_copy_of_another_computer() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::new(tmp.path().join("own.db"), tmp.path().join("hub.db"));
        let fill = |db: &Db, volume: &str, hashes: &[u8]| {
            db.conn
                .execute_batch(&format!(
                    "INSERT INTO rules VALUES (1, 'v', '', 0);
                     INSERT INTO volumes (volume_id, last_machine_id, last_scan_id)
                         SELECT '{volume}', machine_id, 1 FROM machines;
                     INSERT INTO scans (scan_id, machine_id, volume_id, root_path, started_at, rules_id,
                         status) SELECT 1, machine_id, '{volume}', '', 1, 1, 'completed' FROM machines;
                     INSERT INTO dirs (dir_id, volume_id, path) VALUES (1, '{volume}', '');"
                ))
                .unwrap();
            for (i, h) in hashes.iter().enumerate() {
                let ended = i + 1 < hashes.len();
                db.conn
                    .execute(
                        "INSERT INTO content (sha256, size, first_scan) VALUES (?1, 5, 1)",
                        [vec![*h; 32]],
                    )
                    .unwrap();
                db.conn
                    .execute(
                        "INSERT INTO entries (volume_id, dir_id, name, kind, size, content_hash,
                             scan_level, first_scan, last_scan, deleted_in_scan, end_reason)
                         VALUES (?1, 1, 'a.jpg', 'file', 5, ?2, 2, 1, 1, ?3, ?4)",
                        (
                            volume,
                            vec![*h; 32],
                            ended.then_some(1),
                            ended.then_some("silent-change"),
                        ),
                    )
                    .unwrap();
            }
        };
        let own = Db::open(store.own()).unwrap();
        own.machine_id("test").unwrap();
        fill(&own, "nas", &[1, 2]);
        own.conn
            .execute(
                "INSERT INTO damage SELECT entry_id, ?1, 1, 7 FROM entries WHERE deleted_in_scan IS NULL",
                [vec![1u8; 32]],
            )
            .unwrap();
        drop(own);
        let pc = store.open(PC).unwrap();
        pc.conn
            .execute(
                "INSERT INTO machines (machine_id, hostname, os, arch, agent_version)
                 VALUES (?1, 'PC', '', '', '')",
                [PC],
            )
            .unwrap();
        fill(&pc, "pc", &[1]);
        drop(pc);
        for _ in 0..2 {
            store.combine().unwrap();
            let all = Db::open(store.shown()).unwrap();
            alike::refresh(&all, true, &|| false).unwrap();
            let told = recheck::damaged(&all).unwrap();
            assert_eq!(told.len(), 1);
            assert_eq!((&told[0].volume_id[..], told[0].good.len()), ("nas", 1));
            assert_eq!(told[0].good[0].volume_id, "pc");
        }
    }
}
