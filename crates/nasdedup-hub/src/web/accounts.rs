//! Who may look: the password, and the sessions of the browsers that gave it. All of it is
//! files beside the index.
//!
//! - **The password** is chosen on the first visit, by whoever comes first; until then nothing
//!   is scanned, so there is nothing to see. It is kept as an Argon2id hash. Who forgets
//!   it makes a new one with `nasdedup-hub reset-password`, which takes a terminal in
//!   the container and ends all sessions.
//! - **Sessions** last for months and outlive a restart. Each is a file, named by the hash of
//!   its secret, so the files open nothing by themselves.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A session ends when it is not used for this long,
const IDLE: i64 = 90 * 24 * 3600;
/// and in any case after this. In seconds, as a cookie has it.
pub const LONGEST: i64 = 365 * 24 * 3600;

/// How often a session in use is noted as such.
const NOTED: i64 = 3600;

/// Wrong passwords an address may give before it has to wait, longer each time.
const FREE_TRIES: u32 = 5;
const LONGEST_WAIT: u64 = 300;

/// There is one account; the file could hold more.
const USER: &str = "admin";

/// The shortest password one may choose.
pub const SHORTEST: usize = 10;

/// Bytes in a salt, a hash and a session's name.
const SIZE: usize = 32;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Account {
    salt: String,
    /// Argon2id with the crate's own settings: 19 MiB, 2 passes.
    hash: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Listed {
    accounts: BTreeMap<String, Account>,
}

pub struct Accounts {
    path: PathBuf,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|e| anyhow!("the system gave no random numbers: {e}"))?;
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(password: &str, salt: &str) -> Result<String> {
    let mut out = [0; SIZE];
    Argon2::default()
        .hash_password_into(password.as_bytes(), salt.as_bytes(), &mut out)
        .map_err(|e| anyhow!("the password could not be hashed: {e}"))?;
    Ok(hex(&out))
}

/// Compared in full, so that the time it takes says nothing.
fn same(a: &str, b: &str) -> bool {
    let differ = a
        .bytes()
        .zip(b.bytes())
        .fold(0, |all, (x, y)| all | (x ^ y));
    a.len() == b.len() && differ == 0
}

/// A password to write down: 79 bits, without letters that look like others.
pub fn invent() -> Result<String> {
    const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let picked = random::<16>()?;
    let letters: Vec<char> = picked
        .map(|b| LETTERS[b as usize % LETTERS.len()] as char)
        .to_vec();
    let groups: Vec<String> = letters.chunks(4).map(|c| c.iter().collect()).collect();
    Ok(groups.join("-"))
}

impl Accounts {
    pub fn new(path: PathBuf) -> Self {
        Accounts { path }
    }

    fn read(&self) -> Result<Listed> {
        match std::fs::read(&self.path) {
            Ok(text) => serde_json::from_slice(&text)
                .with_context(|| format!("reading {}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Listed::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    // A file that cannot be read lets nobody in.
    fn get(&self, user: &str) -> Option<Account> {
        let listed = self.read().map_err(|e| log::error!("{e:#}")).ok()?;
        listed.accounts.get(user).cloned()
    }

    /// Whether a password was set. One that cannot be read was: it is no reason to let the next
    /// visitor choose another.
    pub fn any(&self) -> bool {
        self.read().map_or(true, |l| !l.accounts.is_empty())
    }

    /// Set the password, or another one.
    pub fn set(&self, password: &str) -> Result<()> {
        if password.chars().count() < SHORTEST {
            bail!("a password needs at least {SHORTEST} characters");
        }
        let mut listed = self.read()?;
        let salt = hex(&random::<16>()?);
        let hash = hash(password, &salt)?;
        listed
            .accounts
            .insert(USER.to_string(), Account { salt, hash });
        let text = serde_json::to_vec_pretty(&listed)?;
        write_private(&self.path, &text).with_context(|| format!("writing {}", self.path.display()))
    }
}

/// Written whole and then put in place, and for this account of the system only.
pub fn write_private(path: &Path, text: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("new");
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(text)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, path)
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    /// The password's hash when it was opened: another password ends it.
    password: String,
    began: i64,
    used: i64,
}

struct Tries {
    wrong: u32,
    until: Instant,
}

pub struct Sessions {
    folder: PathBuf,
    tries: Mutex<HashMap<Option<IpAddr>, Tries>>,
    /// One password is checked at a time, since each check takes a good deal of memory.
    checking: Mutex<()>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SignIn {
    /// The session's name, for the cookie.
    Welcome(String),
    Wrong,
    /// Too many wrong ones: seconds to wait.
    Wait(u64),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

/// What a secret's file is called. Any text gives a plain name.
fn hashed(secret: &str) -> String {
    hex(&Sha256::digest(secret.as_bytes()))
}

impl Sessions {
    pub fn new(folder: PathBuf) -> Self {
        Sessions {
            folder,
            tries: Mutex::default(),
            checking: Mutex::default(),
        }
    }

    fn session_file(&self, token: &str) -> PathBuf {
        self.folder.join("sessions").join(hashed(token))
    }

    fn begin(&self, password: String) -> Option<String> {
        self.clear_away();
        let made = || -> Result<String> {
            let token = hex(&random::<SIZE>()?);
            let (began, used) = (now(), now());
            let session = Session {
                password,
                began,
                used,
            };
            write_private(&self.session_file(&token), &serde_json::to_vec(&session)?)?;
            Ok(token)
        };
        made()
            .map_err(|e| log::error!("no session could be made: {e:#}"))
            .ok()
    }

    /// Remove the files of sessions that are over.
    fn clear_away(&self) {
        for file in files_in(&self.folder.join("sessions")) {
            if !read_session(&file).is_some_and(|s| s.valid()) {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    /// Sign every browser out.
    pub fn end_all(&self) -> Result<usize> {
        let sessions = files_in(&self.folder.join("sessions"));
        for file in &sessions {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", file.display()))
                }
                _ => {}
            }
        }
        Ok(sessions.len())
    }

    pub fn sign_in(&self, accounts: &Accounts, password: &str, from: Option<IpAddr>) -> SignIn {
        let _one = lock(&self.checking);
        let now = Instant::now();
        if let Some(t) = lock(&self.tries).get(&from).filter(|t| t.until > now) {
            return SignIn::Wait((t.until - now).as_secs() + 1);
        }
        let account = accounts.get(USER);
        let salt = account.as_ref().map_or("0123456789abcdef", |a| &a.salt);
        let made = hash(password, salt);
        match (account, made) {
            (Some(account), Ok(made)) if same(&made, &account.hash) => {
                lock(&self.tries).remove(&from);
                match self.begin(account.hash) {
                    Some(token) => SignIn::Welcome(token),
                    None => SignIn::Wrong,
                }
            }
            _ => {
                let mut tries = lock(&self.tries);
                // Those who have been quiet for a while start afresh.
                let quiet = Duration::from_secs(LONGEST_WAIT);
                tries.retain(|_, t| t.until + quiet > now);
                let t = tries.entry(from).or_insert(Tries {
                    wrong: 0,
                    until: now,
                });
                t.wrong += 1;
                t.until = now;
                if t.wrong >= FREE_TRIES {
                    let doubled = 5u64 << (t.wrong - FREE_TRIES).min(10);
                    t.until += Duration::from_secs(doubled.min(LONGEST_WAIT));
                }
                SignIn::Wrong
            }
        }
    }

    /// Set the first password, if there is none yet, and sign in whoever set it.
    pub fn set_up(&self, accounts: &Accounts, password: &str) -> Result<Option<String>> {
        // Of two visitors at once, one is first.
        let _one = lock(&self.checking);
        if accounts.any() {
            return Ok(None);
        }
        accounts.set(password)?;
        let account = accounts.get(USER).context("reading it back")?;
        Ok(self.begin(account.hash))
    }

    /// Whether this is the name of an open session.
    pub fn is_open(&self, token: &str, accounts: &Accounts) -> bool {
        let file = self.session_file(token);
        let Some(mut session) = read_session(&file) else {
            return false;
        };
        let holds = accounts
            .get(USER)
            .is_some_and(|a| a.hash == session.password);
        if !session.valid() || !holds {
            let _ = std::fs::remove_file(&file);
            return false;
        }
        if now() - session.used > NOTED {
            session.used = now();
            let text = serde_json::to_vec(&session).unwrap_or_default();
            if let Err(e) = write_private(&file, &text) {
                log::warn!("a session's use could not be noted: {e}");
            }
        }
        true
    }

    pub fn end(&self, token: &str) {
        let _ = std::fs::remove_file(self.session_file(token));
    }
}

fn read_session(file: &Path) -> Option<Session> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.path()).collect()
}

impl Session {
    fn valid(&self) -> bool {
        let now = now();
        // One from the future was made before the clock was set back.
        (self.used - NOTED..self.used + IDLE).contains(&now) && now < self.began + LONGEST
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> (tempfile::TempDir, Accounts) {
        let tmp = tempfile::tempdir().unwrap();
        let accounts = Accounts::new(tmp.path().join("data/accounts.json"));
        (tmp, accounts)
    }

    fn sessions(tmp: &tempfile::TempDir) -> Sessions {
        Sessions::new(tmp.path().join("data/sign-in"))
    }

    fn token(s: SignIn) -> String {
        match s {
            SignIn::Welcome(t) => t,
            other => panic!("{other:?}"),
        }
    }

    // Milestone 7: login required. The first visitor chooses the password.
    #[test]
    fn only_the_first_visitor_sets_a_password_and_only_it_opens_a_session() {
        let (tmp, accounts) = accounts();
        let s = sessions(&tmp);
        assert!(!accounts.any());
        assert_eq!(s.sign_in(&accounts, "", None), SignIn::Wrong);
        assert!(s.set_up(&accounts, "too short").is_err());
        assert!(!accounts.any());
        let one = s.set_up(&accounts, "first password").unwrap().unwrap();
        assert!(accounts.any() && s.is_open(&one, &accounts));
        assert_eq!(s.set_up(&accounts, "a second visitor").unwrap(), None);
        for wrong in ["First password", "a second visitor", ""] {
            assert_eq!(s.sign_in(&accounts, wrong, None), SignIn::Wrong);
        }
        let two = token(s.sign_in(&accounts, "first password", None));
        assert_ne!(one, two);
        assert!(s.is_open(&two, &accounts) && !s.is_open("", &accounts));
        s.end(&two);
        assert!(!s.is_open(&two, &accounts));

        accounts.set("second password").unwrap();
        assert!(!s.is_open(&one, &accounts), "a new password ends it");
        let text = std::fs::read_to_string(&accounts.path).unwrap();
        assert!(!text.contains("second"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&accounts.path).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_session_lasts_over_a_restart_and_no_file_gives_it_away() {
        let (tmp, accounts) = accounts();
        let s = sessions(&tmp);
        let one = s.set_up(&accounts, "the password").unwrap().unwrap();
        assert!(sessions(&tmp).is_open(&one, &accounts));
        for file in files_in(&s.folder.join("sessions")) {
            assert!(!file.to_string_lossy().contains(&one));
            assert!(!std::fs::read_to_string(&file).unwrap().contains(&one));
            let name = file.file_name().unwrap().to_str().unwrap();
            assert!(!s.is_open(name, &accounts));
        }
        let two = token(s.sign_in(&accounts, "the password", None));
        let mut unused = read_session(&s.session_file(&two)).unwrap();
        unused.used = now() - IDLE;
        write_private(&s.session_file(&two), &serde_json::to_vec(&unused).unwrap()).unwrap();
        assert!(!s.is_open(&two, &accounts), "nobody used it for months");
        assert_eq!(s.end_all().unwrap(), 1);
        assert!(!s.is_open(&one, &accounts));
    }

    #[test]
    fn guessing_is_slowed_down_for_the_one_who_guesses() {
        let (tmp, accounts) = accounts();
        accounts.set("the password").unwrap();
        let s = sessions(&tmp);
        let (bad, good) = ("10.0.0.1".parse().ok(), "10.0.0.2".parse().ok());
        for _ in 0..FREE_TRIES {
            let tried = s.sign_in(&accounts, "a guess", bad);
            assert_eq!(tried, SignIn::Wrong);
        }
        // Not even the right one now.
        let tried = s.sign_in(&accounts, "the password", bad);
        assert!(matches!(tried, SignIn::Wait(1..=6)), "{tried:?}");
        token(s.sign_in(&accounts, "the password", good));
    }

    #[test]
    fn a_damaged_file_lets_nobody_in_and_is_not_replaced() {
        let (tmp, accounts) = accounts();
        accounts.set("the password").unwrap();
        std::fs::write(&accounts.path, b"{ not json").unwrap();
        let s = sessions(&tmp);
        let tried = s.sign_in(&accounts, "the password", None);
        assert_eq!(tried, SignIn::Wrong);
        assert!(accounts.set("another password").is_err());
        assert!(
            accounts.any(),
            "nor does it make the next visitor the first"
        );
    }

    #[test]
    fn invented_passwords_are_long_and_never_the_same() {
        let (a, b) = (invent().unwrap(), invent().unwrap());
        assert_eq!(a.len(), 19);
        assert_ne!(a, b);
    }
}
