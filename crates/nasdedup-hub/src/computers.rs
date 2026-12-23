//! The computers that may send their index here, in `computers.json` beside it: the hub's own
//! identity, the key of each computer, and the code that lets the next one in.
//!
//! The file is read anew whenever it matters, so a command run in the container and the hub that
//! is running see the same.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use nasdedup_link::{write_private, Code, DeviceKey, Identity};
use serde::{Deserialize, Serialize};

/// How long a code lets a computer in.
pub const CODE_LASTS: i64 = 30 * 60;

#[derive(Clone, Serialize, Deserialize)]
pub struct Computer {
    pub key: DeviceKey,
    pub machine_id: String,
    pub name: String,
    pub added: i64,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    identity: Identity,
    computers: Vec<Computer>,
    /// The code that was issued last, and until when it is good.
    code: Option<(String, i64)>,
}

pub struct Computers {
    path: PathBuf,
    /// One change at a time.
    turn: Mutex<()>,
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
                code: None,
            },
        };
        let out = change(&mut stored);
        write_private(&self.path, &serde_json::to_vec_pretty(&stored)?)?;
        Ok(out)
    }

    /// A new code; the one before is no longer good.
    pub fn invite(&self) -> Result<Code> {
        let code = Code::generate()?;
        self.change(|s| s.code = Some((code.to_string(), now() + CODE_LASTS)))?;
        Ok(code)
    }

    /// The code that is good now, and for how many seconds.
    pub fn code(&self) -> Result<Option<(Code, i64)>> {
        let code = self.read()?.and_then(|s| s.code);
        Ok(code.and_then(|(text, until)| {
            let left = until - now();
            (left > 0).then(|| Code::parse(&text).map(|c| (c, left)))?
        }))
    }

    /// Let the computer in that proved it knows `code`, which nobody can use again. `None` when
    /// somebody just did.
    pub fn admit(
        &self,
        code: &Code,
        machine_id: &str,
        name: &str,
    ) -> Result<Option<(Identity, DeviceKey)>> {
        let key = DeviceKey::generate()?;
        self.change(|s| {
            let good = s
                .code
                .take()
                .filter(|(text, until)| Code::parse(text).as_ref() == Some(code) && *until > now());
            good?;
            // Paired again, it has a new key and the old one is worth nothing.
            s.computers.retain(|c| c.machine_id != machine_id);
            s.computers.push(Computer {
                key: key.clone(),
                machine_id: machine_id.to_string(),
                name: name.chars().take(100).collect(),
                added: now(),
            });
            Some((s.identity.clone(), key))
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
    fn a_code_lets_one_computer_in_and_a_removed_one_stays_out() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Computers::new(tmp.path().join("computers.json"));
        assert!(store.code().unwrap().is_none());
        let old = store.invite().unwrap();
        let code = store.invite().unwrap();
        assert!(store.admit(&old, "m0", "PC").unwrap().is_none());
        // A wrong try uses the code up as well.
        assert!(store.code().unwrap().is_none());
        assert!(store.admit(&code, "m0", "PC").unwrap().is_none());

        let code = store.invite().unwrap();
        let (_, key) = store.admit(&code, "m1", "PC").unwrap().unwrap();
        assert!(store.admit(&code, "m2", "Mac").unwrap().is_none());
        let again = Computers::new(tmp.path().join("computers.json"));
        assert_eq!(again.find(&key.id).unwrap().unwrap().1.name, "PC");

        let code = store.invite().unwrap();
        let (_, newer) = store.admit(&code, "m1", "PC").unwrap().unwrap();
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
        assert!(store.invite().is_err() && store.all().is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
    }
}
