//! The computers that may send their index here, in `computers.json` beside it: the hub's own
//! identity and the key of each computer. And those that knock and wait for somebody to let them in
//! on the web pages, which are only in memory.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use nasdedup_link::{write_private, DeviceKey, Identity};
use serde::{Deserialize, Serialize};

/// Computers that may wait at once: anybody on the network can knock.
const MOST_WAITING: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
pub struct Computer {
    pub key: DeviceKey,
    pub machine_id: String,
    pub name: String,
    pub added: i64,
    /// It gets the index of all computers, and not only what is said of its own files.
    #[serde(default = "yes")]
    pub sees_all: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
struct Stored {
    identity: Identity,
    computers: Vec<Computer>,
}

impl Computer {
    /// A short name of its key, by which one can tell two with the same name apart.
    pub fn fingerprint(&self) -> String {
        let id = &self.key.id;
        let parts: Vec<&str> = (0..4).filter_map(|i| id.get(i * 4..i * 4 + 4)).collect();
        parts.join(" ")
    }
}

/// A computer that asks to be let in, and holds the line.
#[derive(Clone)]
pub struct Waiting {
    /// For the form on the page.
    pub id: u64,
    pub machine_id: String,
    pub name: String,
    pub number: String,
    pub from: String,
    /// What was decided.
    verdict: Option<bool>,
}

pub struct Computers {
    path: PathBuf,
    /// One change at a time.
    turn: Mutex<()>,
    waiting: Mutex<(u64, Vec<Waiting>)>,
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

impl Computers {
    pub fn new(path: PathBuf) -> Self {
        Computers {
            path,
            turn: Mutex::new(()),
            waiting: Mutex::new((0, Vec::new())),
        }
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> Result<Option<Stored>> {
        let what = || format!("reading {}", self.path.display());
        match std::fs::read(&self.path) {
            // A damaged file is an error: a new identity would lock every computer out.
            Ok(text) => Ok(Some(serde_json::from_slice(&text).with_context(what)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(what),
        }
    }

    fn change<T>(&self, change: impl FnOnce(&mut Stored) -> T) -> Result<T> {
        let _turn = self.turn();
        let mut stored = match self.read()? {
            Some(stored) => stored,
            None => Stored {
                identity: Identity::generate()?,
                computers: Vec::new(),
            },
        };
        let out = change(&mut stored);
        write_private(&self.path, &serde_json::to_vec_pretty(&stored)?)?;
        Ok(out)
    }

    fn line(&self) -> MutexGuard<'_, (u64, Vec<Waiting>)> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Put a computer in the line. `None` when that is full.
    pub fn knock(&self, machine_id: &str, name: &str, number: &str, from: &str) -> Option<u64> {
        let mut line = self.line();
        // The same one again: its first connection is given up.
        line.1.retain(|w| w.machine_id != machine_id);
        if line.1.len() >= MOST_WAITING {
            return None;
        }
        line.0 += 1;
        let id = line.0;
        line.1.push(Waiting {
            id,
            machine_id: machine_id.to_string(),
            name: name.chars().take(100).collect(),
            number: number.to_string(),
            from: from.to_string(),
            verdict: None,
        });
        Some(id)
    }

    /// Those nobody has decided about.
    pub fn waiting(&self) -> Vec<Waiting> {
        let line = self.line();
        let open = line.1.iter().filter(|w| w.verdict.is_none());
        open.cloned().collect()
    }

    /// Somebody who is signed in decided. False when that computer is gone.
    pub fn decide(&self, id: u64, yes: bool) -> bool {
        let mut line = self.line();
        let found = line.1.iter_mut().find(|w| w.id == id);
        found.map(|w| w.verdict = Some(yes)).is_some()
    }

    /// `Err` when it is not in the line any more.
    pub fn verdict(&self, id: u64) -> Result<Option<bool>, ()> {
        let line = self.line();
        line.1
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.verdict)
            .ok_or(())
    }

    pub fn leave(&self, id: u64) {
        self.line().1.retain(|w| w.id != id);
    }

    /// Give a computer that was let in a key of its own.
    pub fn admit(&self, machine_id: &str, name: &str) -> Result<(Identity, DeviceKey)> {
        let key = DeviceKey::generate()?;
        self.change(|s| {
            // Paired again, it has a new key and the old one is worth nothing.
            s.computers.retain(|c| c.machine_id != machine_id);
            s.computers.push(Computer {
                key: key.clone(),
                machine_id: machine_id.to_string(),
                name: name.chars().take(100).collect(),
                added: now(),
                sees_all: true,
            });
            (s.identity.clone(), key)
        })
    }

    pub fn find(&self, key_id: &str) -> Result<Option<(Identity, Computer)>> {
        let Some(stored) = self.read()? else {
            return Ok(None);
        };
        let mut all = stored.computers.into_iter();
        let found = all.find(|c| c.key.id == key_id);
        Ok(found.map(|c| (stored.identity, c)))
    }

    pub fn all(&self) -> Result<Vec<Computer>> {
        Ok(self.read()?.map_or(Vec::new(), |s| s.computers))
    }

    /// Whether a computer gets the index of all. False when there is no such one.
    pub fn let_see(&self, machine_id: &str, all: bool) -> Result<bool> {
        self.change(|s| {
            let found = s.computers.iter_mut().find(|c| c.machine_id == machine_id);
            found.map(|c| c.sees_all = all).is_some()
        })
    }

    /// Shut a computer out. False when there is no such one.
    pub fn remove(&self, machine_id: &str) -> Result<bool> {
        self.change(|s| {
            let before = s.computers.len();
            s.computers.retain(|c| c.machine_id != machine_id);
            s.computers.len() < before
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_waits_until_somebody_decides() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Computers::new(tmp.path().join("computers.json"));
        let id = store.knock("m1", "PC", "123 456", "10.0.0.2").unwrap();
        assert_eq!(store.verdict(id), Ok(None));
        assert_eq!(store.waiting()[0].number, "123 456");
        // It tries again, and only the later one counts.
        let again = store.knock("m1", "PC", "777 777", "10.0.0.2").unwrap();
        assert_eq!((store.verdict(id), store.waiting().len()), (Err(()), 1));
        assert!(!store.decide(id, true) && store.decide(again, true));
        assert_eq!(store.verdict(again), Ok(Some(true)));
        assert!(store.waiting().is_empty());
        store.leave(again);
        assert_eq!(store.verdict(again), Err(()));
        for n in 0..MOST_WAITING {
            assert!(store.knock(&format!("x{n}"), "", "", "").is_some());
        }
        assert!(store.knock("one more", "", "", "").is_none());
    }

    #[test]
    fn a_computer_has_one_key_and_a_removed_one_none() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Computers::new(tmp.path().join("computers.json"));
        let (_, key) = store.admit("m1", "PC").unwrap();
        let again = Computers::new(tmp.path().join("computers.json"));
        let found = again.find(&key.id).unwrap().unwrap().1;
        assert_eq!((found.name.as_str(), found.fingerprint().len()), ("PC", 19));
        let (_, newer) = store.admit("m1", "PC").unwrap();
        assert!(store.find(&key.id).unwrap().is_none(), "paired again");
        assert!(store.remove("m1").unwrap() && !store.remove("m1").unwrap());
        assert!(store.find(&newer.id).unwrap().is_none());
    }

    #[test]
    fn a_damaged_file_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("computers.json");
        std::fs::write(&path, "{").unwrap();
        let store = Computers::new(path.clone());
        assert!(store.admit("m", "").is_err() && store.all().is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
    }
}
