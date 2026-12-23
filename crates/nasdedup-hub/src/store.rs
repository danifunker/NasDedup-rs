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
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use nasdedup_core::db::WorkLock;
use nasdedup_core::{siblings, sync, Db};

/// How long to wait for another who brings the indexes together.
const PATIENCE: Duration = Duration::from_secs(30 * 60);

pub struct Store {
    own: PathBuf,
    all: PathBuf,
    computers: PathBuf,
}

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
        }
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
        match self.bring_together() {
            Err(e) if is_damaged(&e) => {
                log::warn!("the combined index was damaged and is made again: {e:#}");
                delete(&self.all)?;
                self.bring_together()
            }
            done => done,
        }
    }

    fn bring_together(&self) -> Result<()> {
        let mut all = Db::open(&self.all)?;
        if self.own.exists() {
            let mut own = Db::open(&self.own)?;
            let me = own.machine_id(nasdedup_agent::cli::APP_VERSION)?;
            sync::combine(&mut own, &me, true, &mut all, &|| false)?;
            // The hub's next comparison samples what other computers have files of the same size of.
            sync::want(&mut own, &sync::wanted(&all, &me)?)?;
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
        siblings::refresh(&all, false, &|| false)
    }

    /// The sizes to ask a computer about.
    pub fn wanted(&self, machine: &str) -> Result<Vec<u64>> {
        sync::wanted(&Db::open(&self.all)?, machine)
    }

    /// Clear a computer out: its index, and all that came from it.
    pub fn clear(&self, machine: &str) -> Result<()> {
        let path = self.of(machine)?;
        let _alone = self.alone()?;
        delete(&path)?;
        if self.known()?.is_empty() {
            return delete(&self.all);
        }
        if self.all.exists() {
            sync::purge(&mut Db::open(&self.all)?, machine)?;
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
}
