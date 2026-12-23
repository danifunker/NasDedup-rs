//! Who may look: sign-in links, accounts for those who want a password, and the sessions of
//! the browsers that are signed in. All of it is files beside the index.
//!
//! - **Links.** `nasdedup-hub sign-in-link` prints an address that opens a session once and
//!   for a few minutes. Whoever can run it can already do anything here, with an SSH
//!   key for one, so there is nothing more to remember.
//! - **Accounts** are optional, and their passwords are kept as Argon2id hashes. There is no way
//!   to make or change one from the web, only `nasdedup-hub reset-password`. A new
//!   password ends the sessions the old one began.
//! - **Sessions** last for months and outlive a restart. A link and a session are a file each,
//!   named by the hash of its secret, so the files open nothing by themselves, and
//!   the programs that make and use them need no lock between them.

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

/// How long a sign-in link is good for.
pub const LINK_MINUTES: i64 = 15;

/// How often a session in use is noted as such.
const NOTED: i64 = 3600;

/// Wrong passwords an address may give before it has to wait, longer each time.
const FREE_TRIES: u32 = 5;
const LONGEST_WAIT: u64 = 300;

/// The shortest password one may choose.
const SHORTEST: usize = 10;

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

    /// Whether there is an account at all.
    pub fn any(&self) -> bool {
        self.read().is_ok_and(|l| !l.accounts.is_empty())
    }

    /// Give an account a password, and make the account if there is none.
    pub fn set(&self, user: &str, password: &str) -> Result<()> {
        if user.is_empty() || user.chars().any(char::is_control) {
            bail!("an account needs a name");
        }
        if password.chars().count() < SHORTEST {
            bail!("a password needs at least {SHORTEST} characters");
        }
        let mut listed = self.read()?;
        let salt = hex(&random::<16>()?);
        let hash = hash(password, &salt)?;
        listed
            .accounts
            .insert(user.to_string(), Account { salt, hash });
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
    /// The account it was opened with, and its password's hash then; none for a link.
    account: Option<(String, String)>,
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

/// The name of whoever came by a link.
const BY_LINK: &str = "this browser";

impl Sessions {
    pub fn new(folder: PathBuf) -> Self {
        Sessions {
            folder,
            tries: Mutex::default(),
            checking: Mutex::default(),
        }
    }

    fn link_file(&self, key: &str) -> PathBuf {
        self.folder.join("links").join(hashed(key))
    }

    fn session_file(&self, token: &str) -> PathBuf {
        self.folder.join("sessions").join(hashed(token))
    }

    /// The key of a new link, good once and for [`LINK_MINUTES`].
    pub fn new_link(&self) -> Result<String> {
        let key = hex(&random::<SIZE>()?);
        let until = now() + LINK_MINUTES * 60;
        let file = self.link_file(&key);
        write_private(&file, until.to_string().as_bytes())
            .with_context(|| format!("writing {}", file.display()))?;
        Ok(key)
    }

    /// Whether a link would still open a session. It stays as it is.
    pub fn link_is_good(&self, key: &str) -> bool {
        let text = std::fs::read_to_string(self.link_file(key));
        let until = text.ok().and_then(|t| t.trim().parse().ok());
        until.is_some_and(|until: i64| now() < until)
    }

    /// Use up a link: the session's name, for the cookie.
    pub fn use_link(&self, key: &str) -> Option<String> {
        let good = self.link_is_good(key);
        // Of two that come at once, only one gets to remove it.
        std::fs::remove_file(self.link_file(key)).ok()?;
        good.then(|| self.begin(None)).flatten()
    }

    fn begin(&self, account: Option<(String, String)>) -> Option<String> {
        self.clear_away();
        let made = || -> Result<String> {
            let token = hex(&random::<SIZE>()?);
            let (began, used) = (now(), now());
            let session = Session {
                account,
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

    /// Remove the files of links and sessions that are over.
    fn clear_away(&self) {
        for file in files_in(&self.folder.join("links")) {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text
                .trim()
                .parse()
                .map_or(true, |until: i64| until <= now())
            {
                let _ = std::fs::remove_file(&file);
            }
        }
        for file in files_in(&self.folder.join("sessions")) {
            if !read_session(&file).is_some_and(|s| s.valid()) {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    /// Sign every browser out, and take back every link.
    pub fn end_all(&self) -> Result<usize> {
        let sessions = files_in(&self.folder.join("sessions"));
        for file in sessions.iter().chain(&files_in(&self.folder.join("links"))) {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", file.display()))
                }
                _ => {}
            }
        }
        Ok(sessions.len())
    }

    pub fn sign_in(
        &self,
        accounts: &Accounts,
        user: &str,
        password: &str,
        from: Option<IpAddr>,
    ) -> SignIn {
        let _one = lock(&self.checking);
        let now = Instant::now();
        if let Some(t) = lock(&self.tries).get(&from).filter(|t| t.until > now) {
            return SignIn::Wait((t.until - now).as_secs() + 1);
        }
        let account = accounts.get(user);
        // The work is the same for a name nobody has, so the time does not tell which exist.
        let salt = account.as_ref().map_or("0123456789abcdef", |a| &a.salt);
        let made = hash(password, salt);
        match (account, made) {
            (Some(account), Ok(made)) if same(&made, &account.hash) => {
                lock(&self.tries).remove(&from);
                match self.begin(Some((user.to_string(), account.hash))) {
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

    /// Whose session this is, if it is one.
    pub fn user(&self, token: &str, accounts: &Accounts) -> Option<String> {
        let file = self.session_file(token);
        let mut session = read_session(&file)?;
        let holds = match &session.account {
            None => true,
            Some((name, hash)) => accounts.get(name).is_some_and(|a| a.hash == *hash),
        };
        if !session.valid() || !holds {
            let _ = std::fs::remove_file(&file);
            return None;
        }
        if now() - session.used > NOTED {
            session.used = now();
            let text = serde_json::to_vec(&session).ok()?;
            if let Err(e) = write_private(&file, &text) {
                log::warn!("a session's use could not be noted: {e}");
            }
        }
        Some(session.account.map_or(BY_LINK.into(), |(name, _)| name))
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

    // Milestone 7: login required.
    #[test]
    fn only_the_right_password_opens_a_session_and_a_new_one_ends_it() {
        let (tmp, accounts) = accounts();
        let s = sessions(&tmp);
        assert!(!accounts.any());
        assert_eq!(s.sign_in(&accounts, "admin", "", None), SignIn::Wrong);
        accounts.set("admin", "first password").unwrap();
        assert!(accounts.any());
        for (user, password) in [("admin", "First password"), ("Admin", "first password")] {
            assert_eq!(s.sign_in(&accounts, user, password, None), SignIn::Wrong);
        }
        let one = token(s.sign_in(&accounts, "admin", "first password", None));
        assert_eq!(s.user(&one, &accounts).as_deref(), Some("admin"));
        assert_eq!(s.user("", &accounts), None);
        let two = token(s.sign_in(&accounts, "admin", "first password", None));
        assert_ne!(one, two);
        s.end(&two);
        assert_eq!(s.user(&two, &accounts), None);

        accounts.set("admin", "second password").unwrap();
        assert_eq!(s.user(&one, &accounts), None);
        let text = std::fs::read_to_string(&accounts.path).unwrap();
        assert!(!text.contains("password"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&accounts.path).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
    }

    // Milestone 7: login required, without a password to remember.
    #[test]
    fn a_link_signs_one_browser_in_once_and_for_long() {
        let (tmp, accounts) = accounts();
        let s = sessions(&tmp);
        let key = s.new_link().unwrap();
        assert!(s.link_is_good(&key) && s.link_is_good(&key));
        let one = s.use_link(&key).unwrap();
        assert!(!s.link_is_good(&key));
        assert_eq!(s.use_link(&key), None, "it works once");
        assert_eq!(s.use_link("../../accounts.json"), None);
        // A restart ends no session, and no file gives one away.
        let again = sessions(&tmp);
        assert_eq!(again.user(&one, &accounts).as_deref(), Some(BY_LINK));
        for file in files_in(&s.folder.join("sessions")) {
            assert!(!file.to_string_lossy().contains(&one));
            assert!(!std::fs::read_to_string(&file).unwrap().contains(&one));
            let name = file.file_name().unwrap().to_str().unwrap();
            assert_eq!(s.user(name, &accounts), None);
        }

        let old = s.new_link().unwrap();
        std::fs::write(s.link_file(&old), (now() - 1).to_string()).unwrap();
        assert_eq!(s.use_link(&old), None, "it is too old");

        let two = s.use_link(&s.new_link().unwrap()).unwrap();
        let mut unused = read_session(&s.session_file(&two)).unwrap();
        unused.used = now() - IDLE;
        write_private(&s.session_file(&two), &serde_json::to_vec(&unused).unwrap()).unwrap();
        assert_eq!(s.user(&two, &accounts), None, "nobody used it for months");

        let key = s.new_link().unwrap();
        assert_eq!(s.end_all().unwrap(), 1);
        assert_eq!(s.user(&one, &accounts), None);
        assert!(!s.link_is_good(&key));
    }

    #[test]
    fn guessing_is_slowed_down_for_the_one_who_guesses() {
        let (tmp, accounts) = accounts();
        accounts.set("admin", "the password").unwrap();
        let s = sessions(&tmp);
        let (bad, good) = ("10.0.0.1".parse().ok(), "10.0.0.2".parse().ok());
        for _ in 0..FREE_TRIES {
            let tried = s.sign_in(&accounts, "admin", "a guess", bad);
            assert_eq!(tried, SignIn::Wrong);
        }
        // Not even the right one now.
        let tried = s.sign_in(&accounts, "admin", "the password", bad);
        assert!(matches!(tried, SignIn::Wait(1..=6)), "{tried:?}");
        token(s.sign_in(&accounts, "admin", "the password", good));
    }

    #[test]
    fn a_damaged_file_lets_nobody_in_and_is_not_replaced() {
        let (tmp, accounts) = accounts();
        accounts.set("admin", "the password").unwrap();
        std::fs::write(&accounts.path, b"{ not json").unwrap();
        let s = sessions(&tmp);
        let tried = s.sign_in(&accounts, "admin", "the password", None);
        assert_eq!(tried, SignIn::Wrong);
        assert!(accounts.set("admin", "another password").is_err());
    }

    #[test]
    fn invented_passwords_are_long_and_never_the_same() {
        let (a, b) = (invent().unwrap(), invent().unwrap());
        assert_eq!(a.len(), 19);
        assert_ne!(a, b);
    }
}
