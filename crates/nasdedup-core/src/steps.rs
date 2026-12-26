//! The steps after a scan that work out what the pages show, each so that it cannot do harm by failing.
//!
//! A step reads the whole index and keeps a part of it in memory, so on a small machine the system
//! may end the program in the middle of one. The next start would do the same again, and
//! again. So a step is noted before it begins and that note goes when it ends, whatever
//! comes of it: one that was cut off [`TRIES`] times is left out until the next day, and what it had
//! found before stays.

use std::time::Instant;

use anyhow::Result;
use rusqlite::params;

use crate::db::Db;
use crate::platform;
use crate::scan::now_secs;

/// How often a step may be cut off before it is left out for a while.
pub const TRIES: u32 = 2;
/// Less than a day, so that the next night tries again.
const WHILE: i64 = 20 * 3600;

fn key(name: &str) -> String {
    format!("step_begun:{name}")
}

/// How often it was begun and never ended, and when that was last.
fn cut_off(db: &Db, name: &str) -> Result<(u32, i64)> {
    let kept = db.meta(&key(name))?;
    let read = |v: String| {
        let (tries, at) = v.split_once(' ')?;
        Some((tries.parse().ok()?, at.parse().ok()?))
    };
    Ok(kept.and_then(read).unwrap_or_default())
}

/// The program's memory now and at most, for the log.
pub fn memory() -> String {
    match platform::memory() {
        Some((now, most)) => format!("; memory {} MB, at most {} MB", now >> 20, most >> 20),
        None => String::new(),
    }
}

/// Do a step, unless it was cut off too often of late; then `otherwise` is the answer.
pub fn attempt<T>(
    db: &Db,
    name: &str,
    otherwise: T,
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let (tries, at) = cut_off(db, name)?;
    if tries >= TRIES && (0..WHILE).contains(&(now_secs() - at)) {
        log::warn!(
            "{name} is left out until tomorrow: the program was ended {tries} times while it was at it"
        );
        return Ok(otherwise);
    }
    if tries > 0 {
        log::warn!("the program was ended while it was at {name}, which is tried again");
    }
    db.set_meta(&key(name), &format!("{} {}", tries + 1, now_secs()))?;
    log::info!("working out {name}{}", memory());
    let begun = Instant::now();
    let done = work();
    db.conn
        .execute("DELETE FROM meta WHERE key = ?1", params![key(name)])?;
    let seconds = begun.elapsed().as_secs();
    match &done {
        Ok(_) => log::info!("{name}: done after {seconds} s{}", memory()),
        Err(e) => log::warn!("{name}: failed after {seconds} s: {e:#}"),
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    // A step the program does not survive is not what every later start ends with.
    #[test]
    fn a_step_that_is_cut_off_again_and_again_is_left_out_for_a_day() {
        let db = Db::open_in_memory().unwrap();
        let cut = |tries: u32, ago: i64| {
            let told = format!("{tries} {}", now_secs() - ago);
            db.set_meta(&key("songs"), &told).unwrap();
        };
        let run = || attempt(&db, "songs", false, || Ok(true)).unwrap();
        assert!(run() && run(), "nothing happened to it");
        cut(1, 60);
        assert!(run(), "it is tried again");
        cut(TRIES, 60);
        assert!(!run() && !run());
        assert!(attempt(&db, "videos", false, || Ok(true)).unwrap());
        cut(TRIES, WHILE + 1);
        assert!(run() && run());
        // One that says what is wrong was not cut off.
        for _ in 0..5 {
            let failed = attempt(&db, "songs", (), || anyhow::bail!("no"));
            assert!(failed.is_err());
        }
        assert!(run());
    }
}
