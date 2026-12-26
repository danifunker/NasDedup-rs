//! The log on disk, beside the index, where it outlives the container: Docker's own goes with the
//! container at every update. One file for each day; those of days gone by are packed, and those
//! older than [`DAYS`] days are removed.
//!
//! What the service says goes in as well as what the code logs. When a run did not end by saying so,
//! the next one says that it was cut off, and what was last heard of it. How much is
//! logged can be changed while it runs, and is kept in a file of its own beside the logs.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use log::{Level, LevelFilter, Log, Metadata, Record};
use nasdedup_controller::local_time;

pub const DAYS: usize = 7;

/// No day has more than this, however much is asked for.
const MOST: u64 = 100 << 20;

const BEFORE: &str = "nasdedup-";
const PLAIN: &str = ".log";
const PACKED: &str = ".log.gz";

/// The last line of a run that ended as it should.
const END: &str = "NasDedup has ended";

/// How much memory more is worth a line.
const GREW: u64 = 256 << 20;

/// What the pages offer, from least to most.
pub const LEVELS: [(LevelFilter, &str); 4] = [
    (LevelFilter::Warn, "Only problems"),
    (LevelFilter::Info, "Normal"),
    (LevelFilter::Debug, "Detailed"),
    (LevelFilter::Trace, "Everything"),
];

struct Open {
    file: File,
    day: String,
    size: u64,
}

pub struct Logbook {
    folder: PathBuf,
    open: Mutex<Option<Open>>,
    level: Mutex<LevelFilter>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The day of one of our files, and whether it is packed.
fn day_of(name: &str) -> Option<(&str, bool)> {
    let rest = name.strip_prefix(BEFORE)?;
    let packed = rest.strip_suffix(PACKED).map(|d| (d, true));
    let (day, packed) = packed.or_else(|| Some((rest.strip_suffix(PLAIN)?, false)))?;
    let plain = day.len() == 10 && day.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    plain.then_some((day, packed))
}

fn pack(path: &Path) -> std::io::Result<()> {
    let to = path.with_extension("log.gz");
    let half = path.with_extension("log.gz.new");
    let mut out = flate2::write::GzEncoder::new(File::create(&half)?, Default::default());
    std::io::copy(&mut File::open(path)?, &mut out)?;
    out.finish()?.sync_all()?;
    fs::rename(&half, &to)?;
    fs::remove_file(path)
}

impl Logbook {
    /// The logs in this folder, which is made if need be.
    pub fn new(folder: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&folder)?;
        let kept = fs::read_to_string(folder.join("level")).ok();
        let kept = kept.and_then(|l| l.trim().parse().ok());
        let book = Logbook {
            open: Mutex::new(None),
            level: Mutex::new(kept.unwrap_or(LevelFilter::Info)),
            folder,
        };
        Ok(book)
    }

    pub fn level(&self) -> LevelFilter {
        *locked(&self.level)
    }

    pub fn set_level(&self, level: LevelFilter) -> std::io::Result<()> {
        *locked(&self.level) = level;
        fs::write(self.folder.join("level"), level.as_str().to_lowercase())
    }

    /// Our files with their sizes, the newest first.
    pub fn files(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let (Some(_), Ok(meta)) = (day_of(&name), entry.metadata()) {
                out.push((name, meta.len()));
            }
        }
        out.sort_by(|a, b| b.0.cmp(&a.0));
        out
    }

    /// One of them. Never a path: only a name that [`Self::files`] gives.
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        let known = self.files().into_iter().any(|(n, _)| n == name);
        known.then(|| fs::read(self.folder.join(name)).ok())?
    }

    /// The last line of the newest day, whichever it is.
    fn last_line(&self) -> Option<String> {
        let (name, _) = self.files().into_iter().next()?;
        let file = File::open(self.folder.join(&name)).ok()?;
        let text: Box<dyn Read> = match day_of(&name)?.1 {
            true => Box::new(flate2::read::GzDecoder::new(file)),
            false => Box::new(file),
        };
        let lines = BufReader::new(text).split(b'\n').map_while(Result::ok);
        let last = lines.filter(|l| !l.is_empty()).last()?;
        Some(String::from_utf8_lossy(&last).into_owned())
    }

    /// Pack the days before this one, and remove those that are too old.
    fn tidy(&self, today: &str) {
        for (name, _) in self.files() {
            let Some((day, packed)) = day_of(&name) else {
                continue;
            };
            if !packed && day < today {
                if let Err(e) = pack(&self.folder.join(&name)) {
                    eprintln!("the log {name} could not be packed: {e}");
                }
            }
        }
        let days = self.files();
        for (name, _) in days.iter().skip(DAYS) {
            if let Err(e) = fs::remove_file(self.folder.join(name)) {
                eprintln!("the old log {name} could not be removed: {e}");
            }
        }
    }

    fn write(&self, at: &str, level: Level, text: &str) {
        let (day, _) = at.split_at(at.len().min(10));
        let mut open = locked(&self.open);
        if open.as_ref().is_none_or(|o| o.day != day) {
            *open = None;
            let path = self.folder.join(format!("{BEFORE}{day}{PLAIN}"));
            let file = OpenOptions::new().create(true).append(true).open(path);
            // A full disk must not stop the program: Docker's own log goes on.
            let Ok(file) = file else { return };
            let size = file.metadata().map_or(0, |m| m.len());
            let day = day.to_string();
            self.tidy(&day);
            *open = Some(Open { file, day, size });
        }
        if let Some(o) = open.as_mut().filter(|o| o.size < MOST) {
            let mut line = format!("{at} {level:<5} {}\n", text.replace('\n', "\n    "));
            o.size += line.len() as u64;
            if o.size >= MOST {
                line.push_str("There is too much for one day; the rest of it is left out.\n");
            }
            let _ = o.file.write_all(line.as_bytes());
        }
    }

    /// What the service says, which is for everybody whatever the level.
    fn say(&self, text: &str) {
        let level = match text.contains("Warning:") {
            true => Level::Warn,
            false => Level::Info,
        };
        self.write(&now(), level, text);
    }

    /// The program ends because of this.
    pub fn failed(&self, why: &str) {
        self.write(&now(), Level::Error, why);
        self.say(END);
    }

    fn begin(&self, version: &str) {
        let last = self.last_line().filter(|l| !l.contains(END));
        self.say(&format!("NasDedup {version} starts"));
        if let Some(last) = last {
            self.say(&format!(
                "Warning: it was cut off last time, by a crash, an update or because the machine \
                 ran out of memory. The last that was heard of it: {last}"
            ));
        }
    }
}

fn now() -> String {
    // With seconds, which the service's own lines do not have.
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let seconds = unix.map_or(0, |d| d.as_secs() % 60);
    format!("{}:{seconds:02}", local_time())
}

static BOOK: OnceLock<Logbook> = OnceLock::new();

/// The program's own, once [`start`] has made it.
pub fn book() -> Option<&'static Logbook> {
    BOOK.get()
}

/// What the code logs goes to the book, and to where it always went.
struct Both {
    screen: env_logger::Logger,
}

/// Other people's code says little of use, and at the lowest level very much.
fn is_ours(target: &str) -> bool {
    target.starts_with("nasdedup")
}

impl Log for Both {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        let level = book().map_or(LevelFilter::Off, Logbook::level);
        let most = if is_ours(m.target()) {
            level
        } else {
            level.min(LevelFilter::Warn)
        };
        m.level() <= most || self.screen.enabled(m)
    }

    fn log(&self, r: &Record<'_>) {
        self.screen.log(r);
        let Some(book) = book() else { return };
        let level = book.level();
        let most = if is_ours(r.target()) {
            level
        } else {
            level.min(LevelFilter::Warn)
        };
        if r.level() <= most {
            let of = r.target().split("::").last().unwrap_or_default();
            book.write(&now(), r.level(), &format!("{of}: {}", r.args()));
        }
    }

    fn flush(&self) {}
}

/// Log into this folder from now on, and to the screen at the level that was asked for.
pub fn start(folder: PathBuf, screen: LevelFilter, version: &str) {
    let made = Logbook::new(folder.clone());
    let screen = env_logger::Builder::new()
        .filter_level(screen)
        .format_timestamp_secs()
        .build();
    if log::set_boxed_logger(Box::new(Both { screen })).is_ok() {
        // Each of the two decides for itself, and the level may change.
        log::set_max_level(LevelFilter::Trace);
    }
    match made {
        Ok(made) => {
            made.begin(version);
            let _ = BOOK.set(made);
        }
        Err(e) => log::warn!("no log is kept in {}: {e}", folder.display()),
    }
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |why| {
        if let Some(book) = book() {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("without a name").to_string();
            book.write(
                &now(),
                Level::Error,
                &format!("a thread, {name}, failed: {why}"),
            );
        }
        usual(why);
    }));
    let _ = std::thread::Builder::new().spawn(watch_memory);
}

/// Say when it has much more memory than when that was last said: the system ends a program that
/// takes too much without giving it a chance to say anything.
fn watch_memory() {
    let mut said = 0;
    while let Some((now, most)) = nasdedup_core::platform::memory() {
        if now >= said + GREW {
            log::info!("memory {} MB, at most {} MB so far", now >> 20, most >> 20);
            said = now;
        } else if now + GREW < said {
            said = now;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Print a line, as the service does, and put it into the book.
pub fn say(text: &str) {
    println!("{text}");
    if let Some(book) = book() {
        book.say(text);
    }
}

/// The same for a line of the service, which has a time of its own.
pub fn said(at: &str, text: &str) {
    println!("{at}  {text}");
    if let Some(book) = book() {
        book.say(text);
    }
}

/// The program is about to end because it was told to, or has nothing more to do.
pub fn end() {
    if let Some(book) = book() {
        book.say(END);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(book: &Logbook) -> Vec<String> {
        book.files().into_iter().map(|(n, _)| n).collect()
    }

    // A week of days is kept, those gone by packed, and nothing else in the folder is touched.
    #[test]
    fn a_week_of_logs_is_kept_and_old_days_are_packed() {
        let tmp = tempfile::tempdir().unwrap();
        let book = Logbook::new(tmp.path().join("logs")).unwrap();
        fs::write(tmp.path().join("logs/mine.log"), "x").unwrap();
        for day in 1..=9 {
            let at = format!("2026-12-0{day} 10:00:00");
            book.write(&at, Level::Info, &format!("of day {day}"));
            book.write(&at, Level::Warn, "two\nlines");
        }
        let all = names(&book);
        assert_eq!(all.len(), DAYS);
        assert_eq!(all[0], "nasdedup-2026-12-09.log");
        assert_eq!(all[6], "nasdedup-2026-12-03.log.gz");
        let mut text = String::new();
        let packed = book.read(&all[6]).unwrap();
        let mut packed = flate2::read::GzDecoder::new(&packed[..]);
        packed.read_to_string(&mut text).unwrap();
        assert!(text.contains("INFO  of day 3") && text.contains("WARN  two\n    lines"));
        assert!(tmp.path().join("logs/mine.log").exists());
        for bad in ["mine.log", "level", "../logs/mine.log", ""] {
            assert!(book.read(bad).is_none(), "{bad}");
        }
    }

    // The next run says that the last one was cut off, and what it was at.
    #[test]
    fn a_run_that_was_cut_off_is_told_of() {
        let tmp = tempfile::tempdir().unwrap();
        let text = || {
            let book = Logbook::new(tmp.path().into()).unwrap();
            let name = names(&book).remove(0);
            String::from_utf8(book.read(&name).unwrap()).unwrap()
        };
        let run = |last: &str| {
            let book = Logbook::new(tmp.path().into()).unwrap();
            book.begin("1");
            book.say(last);
        };
        run("working out songs");
        assert!(!text().contains("cut off"));
        run(END);
        assert!(text().contains("cut off last time") && text().contains("heard of it: "));
        assert_eq!(text().matches("working out songs").count(), 2);
        run(END);
        assert_eq!(text().matches("cut off").count(), 1);
    }

    #[test]
    fn how_much_is_logged_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let book = Logbook::new(tmp.path().into()).unwrap();
        assert_eq!(book.level(), LevelFilter::Info);
        book.set_level(LevelFilter::Debug).unwrap();
        let again = Logbook::new(tmp.path().into()).unwrap();
        assert_eq!(again.level(), LevelFilter::Debug);
    }
}
