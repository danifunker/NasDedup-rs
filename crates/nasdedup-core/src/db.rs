//! The SQLite database an agent (and later the hub) keeps, and its migrations.
//!
//! Migrations are numbered SQL files under `migrations/`, embedded at compile
//! time and applied in order at start-up. The applied version is kept in
//! `meta.schema_version`; a database newer than this binary is refused rather
//! than guessed at, which is also what the sync protocol will do.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rusqlite::{
    params, Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior,
};

/// Every migration, in order. Append only; never edit one that has shipped.
const MIGRATIONS: &[(u32, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_volumes_and_sync.sql")),
    (3, include_str!("../migrations/0003_space_owners_tags.sql")),
    (4, include_str!("../migrations/0004_containers.sql")),
    (
        5,
        include_str!("../migrations/0005_reference_and_samples.sql"),
    ),
    (6, include_str!("../migrations/0006_dates.sql")),
    (7, include_str!("../migrations/0007_results.sql")),
    (8, include_str!("../migrations/0008_sync.sql")),
    (9, include_str!("../migrations/0009_every_copy.sql")),
    (10, include_str!("../migrations/0010_looks.sql")),
    (11, include_str!("../migrations/0011_song_answers.sql")),
    (12, include_str!("../migrations/0012_videos.sql")),
    (13, include_str!("../migrations/0013_photos.sql")),
    (14, include_str!("../migrations/0014_cleanup_reasons.sql")),
    (15, include_str!("../migrations/0015_rechecks.sql")),
    (16, include_str!("../migrations/0016_views.sql")),
];

/// The schema version this binary reads and writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS[MIGRATIONS.len() - 1].0;

pub struct Db {
    pub conn: Connection,
    /// See [`Db::only_what_is_kept`].
    pub(crate) kept_only: bool,
}

impl Db {
    /// Open (creating if needed) a database file and bring it to [`SCHEMA_VERSION`].
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                // The agent's own data folder, never a scan root.
                #[allow(clippy::disallowed_methods)]
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        // The agent's own database, the one file it writes.
        #[allow(clippy::disallowed_methods)]
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // WAL with synchronous=NORMAL: a commit per directory costs no fsync.
        // SQLite does not wait for others with this one step, so we do.
        let patience = Instant::now() + Duration::from_secs(10);
        while let Err(e) = conn.pragma_update(None, "journal_mode", "WAL") {
            if e.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) || Instant::now() > patience {
                return Err(e.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::init(conn)
    }

    /// Answer with what the last round worked out, and with nothing where there is none yet. To
    /// work it out takes minutes on a large index, and some of it is written down meanwhile.
    pub fn only_what_is_kept(self) -> Self {
        Db {
            kept_only: true,
            ..self
        }
    }

    /// An in-memory database, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// Let this connection use up to 128 MiB for pages, for a report that reads the whole index.
    /// With the usual 2 MiB such a report takes several times as long.
    pub(crate) fn large_cache(&self) -> Result<()> {
        self.conn.pragma_update(None, "cache_size", -(128 << 10))?;
        // Temporary tables have a cache of their own.
        Ok(self
            .conn
            .pragma_update(Some("temp"), "cache_size", -(128 << 10))?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        // The hub takes in other machines while it scans its own files. A transaction that began by
        // reading could then fail at its first write; one that asks to write at once waits.
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        conn.busy_timeout(Duration::from_secs(60))?;
        let mut db = Db {
            conn,
            kept_only: false,
        };
        db.migrate()?;
        Ok(db)
    }

    fn current_version(&self) -> Result<u32> {
        let has_meta: bool = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
            [],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has_meta {
            return Ok(0);
        }
        Ok(self
            .meta("schema_version")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    fn migrate(&mut self) -> Result<()> {
        let current = self.current_version()?;
        if current > SCHEMA_VERSION {
            bail!(
                "database schema version {current} is newer than this build supports ({SCHEMA_VERSION})"
            );
        }
        for (version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v > current) {
            // Another program may be opening the same new database: one of them does it.
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            if self.current_version()? >= *version {
                continue;
            }
            tx.execute_batch(sql)
                .with_context(|| format!("applying migration {version}"))?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![version.to_string()],
            )?;
            tx.commit()?;
            log::debug!("applied migration {version}");
        }
        Ok(())
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// This machine's ID, created on first use and kept for the life of the database.
    pub fn machine_id(&self, agent_version: &str) -> Result<String> {
        let id = match self.meta("machine_id")? {
            Some(id) => id,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                self.set_meta("machine_id", &id)?;
                id
            }
        };
        self.conn.execute(
            "INSERT INTO machines (machine_id, hostname, os, arch, agent_version)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (machine_id) DO UPDATE SET
                 hostname = excluded.hostname, os = excluded.os,
                 arch = excluded.arch, agent_version = excluded.agent_version",
            params![
                id,
                crate::platform::hostname(),
                std::env::consts::OS,
                std::env::consts::ARCH,
                agent_version
            ],
        )?;
        Ok(id)
    }
}

/// Held while something fills a database, so that no second scan or comparison does, whichever
/// program started it. It ends with the program, however that ends.
pub struct WorkLock {
    _held: Connection,
}

impl WorkLock {
    /// Added to the database's name for the lock's own file.
    pub const SUFFIX: &'static str = "-lock";
    /// And for what SQLite keeps beside that file while it is held.
    pub const JOURNAL: &'static str = "-lock-journal";

    /// `None` when another program, or another part of this one, holds it.
    pub fn take(db: &Path) -> Result<Option<WorkLock>> {
        let mut name = db.as_os_str().to_owned();
        name.push(Self::SUFFIX);
        if let Some(folder) = db.parent().filter(|p| !p.as_os_str().is_empty()) {
            // The agent's own data folder, never a scan root.
            #[allow(clippy::disallowed_methods)]
            std::fs::create_dir_all(folder)
                .with_context(|| format!("creating {}", folder.display()))?;
        }
        // An empty database whose write lock is the lock: every system frees it by itself.
        #[allow(clippy::disallowed_methods)]
        let held = Connection::open(&name)
            .with_context(|| format!("opening {}", Path::new(&name).display()))?;
        held.busy_timeout(Duration::ZERO)?;
        match held.execute_batch("BEGIN EXCLUSIVE") {
            Ok(()) => Ok(Some(WorkLock { _held: held })),
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_database_is_at_the_current_schema() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.current_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn the_machine_id_is_stable() {
        let db = Db::open_in_memory().unwrap();
        let a = db.machine_id("test").unwrap();
        assert_eq!(a, db.machine_id("test").unwrap());
    }

    #[test]
    fn a_version_1_database_is_upgraded_and_its_volumes_are_removable() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        conn.execute_batch(
            "INSERT INTO meta VALUES ('schema_version', '1');
             INSERT INTO volumes (volume_id, mount_point) VALUES ('win:0000ABCD', 'E:/');",
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        assert_eq!(db.current_version().unwrap(), SCHEMA_VERSION);
        let permanent: bool = db
            .conn
            .query_row("SELECT permanent FROM volumes", [], |r| r.get(0))
            .unwrap();
        assert!(!permanent);
    }

    // The app, the service and a command may all meet a new database at the same moment.
    #[test]
    fn a_new_database_can_be_opened_by_several_at_once() {
        for _ in 0..5 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("new.db");
            let start = std::sync::Barrier::new(6);
            std::thread::scope(|s| {
                let open = || {
                    start.wait();
                    Db::open(&path).map(|db| db.current_version().unwrap())
                };
                let all: Vec<_> = (0..6).map(|_| s.spawn(open)).collect();
                for one in all {
                    assert_eq!(one.join().unwrap().unwrap(), SCHEMA_VERSION);
                }
            });
        }
    }

    #[test]
    fn a_newer_database_is_refused() {
        let mut db = Db::open_in_memory().unwrap();
        db.set_meta("schema_version", "9999").unwrap();
        assert!(db.migrate().is_err());
    }
}
