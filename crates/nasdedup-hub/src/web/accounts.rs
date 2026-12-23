//! Who may look: accounts in a file beside the index, and the sessions of those signed in.
//!
//! Passwords are kept as Argon2id hashes. There is no way to make or change an
//! account from the web: that is `nasdedup-hub reset-password`, for whoever can
//! already run programs in the container. A new password ends the sessions the
//! old one began.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use argon2::Argon2;
use serde::{Deserialize, Serialize};

/// A session ends when it is not used for this long,
const IDLE: Duration = Duration::from_secs(24 * 3600);
/// and in any case after this.
pub const LONGEST: Duration = Duration::from_secs(14 * 24 * 3600);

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
fn write_private(path: &Path, text: &[u8]) -> std::io::Result<()> {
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

struct Session {
    user: String,
    /// The account as it was; another password since then ends the session.
    account: Account,
    began: Instant,
    used: Instant,
}

struct Tries {
    wrong: u32,
    until: Instant,
}

#[derive(Default)]
pub struct Sessions {
    open: Mutex<HashMap<String, Session>>,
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

impl Sessions {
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
        let token = random::<SIZE>().map(|t| hex(&t));
        match (account, made, token) {
            (Some(account), Ok(made), Ok(token)) if same(&made, &account.hash) => {
                lock(&self.tries).remove(&from);
                let mut open = lock(&self.open);
                open.retain(|_, s| s.valid(now));
                let session = Session {
                    user: user.to_string(),
                    account,
                    began: now,
                    used: now,
                };
                open.insert(token.clone(), session);
                SignIn::Welcome(token)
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
        let now = Instant::now();
        let mut open = lock(&self.open);
        let session = open.get_mut(token)?;
        if session.valid(now) && accounts.get(&session.user).as_ref() == Some(&session.account) {
            session.used = now;
            return Some(session.user.clone());
        }
        open.remove(token);
        None
    }

    pub fn end(&self, token: &str) {
        lock(&self.open).remove(token);
    }
}

impl Session {
    fn valid(&self, now: Instant) -> bool {
        now - self.used < IDLE && now - self.began < LONGEST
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

    fn token(s: SignIn) -> String {
        match s {
            SignIn::Welcome(t) => t,
            other => panic!("{other:?}"),
        }
    }

    // Milestone 7: login required.
    #[test]
    fn only_the_right_password_opens_a_session_and_a_new_one_ends_it() {
        let (_tmp, accounts) = accounts();
        let s = Sessions::default();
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

    #[test]
    fn guessing_is_slowed_down_for_the_one_who_guesses() {
        let (_tmp, accounts) = accounts();
        accounts.set("admin", "the password").unwrap();
        let s = Sessions::default();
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
        let (_tmp, accounts) = accounts();
        accounts.set("admin", "the password").unwrap();
        std::fs::write(&accounts.path, b"{ not json").unwrap();
        let s = Sessions::default();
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
