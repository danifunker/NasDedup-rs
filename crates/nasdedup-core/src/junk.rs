//! What may be tidied up: build output, caches, temporary files, logs and the like.
//!
//! This goes by names alone, and by what lies beside them: a folder `target` counts when
//! there is a `Cargo.toml` next to it. It is a list to look through. Nothing here is marked for
//! removal, and [`Care`] says whether a program makes it again by itself or only
//! the user can know. What is in such a folder is not listed a second time, and programs'
//! own folders (`Program Files` and so on) are left out.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::alike::stored;
use crate::db::Db;
use crate::tree::join;

pub(crate) const NAME: &str = "junk";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum JunkKind {
    /// What a compiler or other tool made and will make again.
    Build,
    /// Downloaded packages and other caches.
    Cache,
    /// Temporary files and downloads that were never finished.
    Temporary,
    /// Logs, and other text files too large to be read by anyone.
    LargeText,
    CrashDump,
    /// Old versions that programs keep beside a file.
    OldVersion,
    /// Installers in a folder for downloads that nobody touched for a year.
    Installer,
    /// Recycle bins and what an old system left.
    Leftover,
    /// The small files each system leaves in every folder.
    Crumbs,
}

impl JunkKind {
    pub fn title(self) -> &'static str {
        match self {
            JunkKind::Build => "Build output",
            JunkKind::Cache => "Caches",
            JunkKind::Temporary => "Temporary files",
            JunkKind::LargeText => "Large logs and text",
            JunkKind::CrashDump => "Crash dumps",
            JunkKind::OldVersion => "Old versions",
            JunkKind::Installer => "Old installers",
            JunkKind::Leftover => "Recycle bins and leftovers",
            JunkKind::Crumbs => "System crumbs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Care {
    /// A program makes it again when it needs it.
    MadeAgain,
    /// Nothing makes it again.
    LookFirst,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JunkRow {
    pub kind: JunkKind,
    pub care: Care,
    pub volume_id: String,
    /// A folder or file; empty for small files all over the volume.
    pub path: String,
    pub folder: bool,
    /// Not all that is there, but single files: [`gathered`] has them. Results from before this
    /// was told apart cannot be read, and are worked out again.
    pub scattered: bool,
    pub files: u64,
    pub bytes: u64,
    /// What gives it away.
    pub why: String,
    /// Unix seconds; the newest file of a folder.
    pub changed_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JunkReport {
    pub rows: Vec<JunkRow>,
    /// Bytes and files of each kind, also of what `rows` has no room for.
    pub kinds: Vec<(JunkKind, u64, u64)>,
}

impl JunkReport {
    pub fn bytes(&self) -> u64 {
        self.kinds.iter().map(|(_, bytes, _)| bytes).sum()
    }
}

const KEPT: usize = 5_000;
const MIB: u64 = 1 << 20;
/// Smaller things are only counted together.
const LEAST: u64 = MIB;
const LARGE_LOG: u64 = 10 * MIB;
const LARGE_TEXT: u64 = 50 * MIB;
const YEAR: i64 = 365 * 86_400;

/// A folder of this name is build output when a file with one of these names or endings is
/// beside it; always when there is none.
const BUILD: &[(&str, &[&str])] = &[
    ("target", &["Cargo.toml", "pom.xml"]),
    ("node_modules", &[]),
    ("__pycache__", &[]),
    (".pytest_cache", &[]),
    (".mypy_cache", &[]),
    (".tox", &[]),
    (".gradle", &[]),
    (".next", &["package.json"]),
    ("CMakeFiles", &[]),
    ("DerivedData", &[]),
    (".vs", &[]),
    (
        "build",
        &[
            "CMakeLists.txt",
            "build.gradle",
            "build.gradle.kts",
            "setup.py",
            "package.json",
        ],
    ),
    ("dist", &["setup.py", "pyproject.toml", "package.json"]),
    (
        "obj",
        &[".csproj", ".vbproj", ".vcxproj", "Makefile", "makefile"],
    ),
    ("Debug", &[".vcxproj", ".sln"]),
    ("Release", &[".vcxproj", ".sln"]),
    ("x64", &[".vcxproj", ".sln"]),
    // FPGA projects: Quartus and Vivado.
    ("db", &[".qpf"]),
    ("incremental_db", &[]),
    ("greybox_tmp", &[]),
];

/// Ends of paths of caches.
const CACHES: &[&str] = &[
    ".cargo/registry",
    ".cargo/git",
    ".npm",
    ".cache",
    ".nuget/packages",
    ".m2/repository",
    ".gradle/caches",
    "go/pkg/mod",
    "Library/Caches",
    "Library/Developer/Xcode/DerivedData",
    "AppData/Local/pip/cache",
    "AppData/Local/npm-cache",
    "AppData/Local/Yarn/Cache",
    "AppData/Local/CrashDumps",
];

const TEMPORARY: &[&str] = &["AppData/Local/Temp", "Temporary Internet Files"];

const LEFTOVERS: &[&str] = &[
    "$RECYCLE.BIN",
    "$Recycle.Bin",
    "RECYCLER",
    "Windows.old",
    "$WINDOWS.~BT",
    "$Windows.~WS",
    ".Trash",
    ".Trashes",
    "found.000",
    ".thumbnails",
];

/// Folders whose files are a program's own.
const PROGRAMS: &[&str] = &[
    "Windows",
    "WinSxS",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "System",
    "Applications",
];

struct Folder {
    volume_id: String,
    path: String,
    files: u64,
    bytes: u64,
    changed_at: Option<i64>,
}

/// What the last scan's refresh found.
pub fn junk(db: &Db) -> Result<JunkReport> {
    match stored(db, NAME)? {
        Some(report) => Ok(report),
        None if db.kept_only => Ok(Default::default()),
        None => work_out(db),
    }
}

/// What a folder is by its path. `beside` tells whether a file of that name or ending is next to it.
fn folder_kind(path: &str, beside: &dyn Fn(&str) -> bool) -> Option<(JunkKind, Care, String)> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ends = |with: &&&str| {
        let before = path.strip_suffix(**with);
        before.is_some_and(|b| b.is_empty() || b.ends_with('/'))
    };
    if let Some(end) = CACHES.iter().find(ends) {
        return Some((
            JunkKind::Cache,
            Care::MadeAgain,
            format!("{end} is a cache"),
        ));
    }
    if TEMPORARY.iter().find(ends).is_some() {
        let why = "for temporary files".to_string();
        return Some((JunkKind::Temporary, Care::MadeAgain, why));
    }
    if LEFTOVERS.contains(&name) {
        let why = "a recycle bin, or left by the system".to_string();
        return Some((JunkKind::Leftover, Care::LookFirst, why));
    }
    let (_, marks) = BUILD.iter().find(|(n, _)| *n == name)?;
    if marks.is_empty() {
        return Some((JunkKind::Build, Care::MadeAgain, format!("a folder {name}")));
    }
    let mark = marks.iter().find(|m| beside(m))?;
    let why = format!(
        "beside {}{mark}",
        if mark.starts_with('.') { "a " } else { "" }
    );
    Some((JunkKind::Build, Care::MadeAgain, why))
}

/// What a file is by its name and size, and what gives it away.
fn file_kind(
    name: &str,
    size: u64,
    old: bool,
    downloads: bool,
) -> Option<(JunkKind, Care, &'static str)> {
    use Care::*;
    use JunkKind::*;
    let lower = name.to_lowercase();
    let end = lower.rsplit_once('.').map_or("", |(_, end)| end);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    Some(match end {
        _ if matches!(lower.as_str(), "thumbs.db" | "ehthumbs.db" | ".ds_store") => {
            (Crumbs, MadeAgain, "made by the system in every folder")
        }
        // The other half of a Mac file: mostly icons and the like, but not always.
        _ if name.starts_with("._") => (Crumbs, LookFirst, "a Mac's notes on the file beside it"),
        _ if name.starts_with("~$") || name.starts_with(".~lock.") => {
            (Temporary, MadeAgain, "left by an office program")
        }
        "tmp" | "temp" | "swp" => (Temporary, LookFirst, "named as temporary"),
        "crdownload" | "part" | "partial" | "opdownload" | "!ut" => {
            (Temporary, LookFirst, "a download that was not finished")
        }
        "dmp" | "mdmp" | "hdmp" | "stackdump" => (CrashDump, LookFirst, "a crash dump"),
        _ if lower.strip_prefix("core.").is_some_and(digits) => {
            (CrashDump, LookFirst, "a crash dump")
        }
        "ilk" | "pch" | "ipch" | "idb" | "tlog" | "o" | "pyc" | "gch" | "iobj" | "ipdb" => {
            (Build, MadeAgain, "made by a compiler")
        }
        "log" | "etl" if size >= LARGE_LOG => (LargeText, LookFirst, "a log over 10 MB"),
        "txt" | "out" | "csv" | "tsv" | "json" | "xml" | "sql" | "trace" | "vcd"
            if size >= LARGE_TEXT =>
        {
            (LargeText, LookFirst, "text over 50 MB")
        }
        "bak" | "old" | "orig" | "backup" => (OldVersion, LookFirst, "an old version"),
        "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" | "msix" if downloads && old => {
            (Installer, LookFirst, "downloaded over a year ago")
        }
        _ => return None,
    })
}

/// The single files a scattered row stands for.
pub fn gathered(db: &Db, of: &JunkRow) -> Result<Vec<(String, String)>> {
    Ok(walk(db, Some(of))?.1)
}

pub(crate) fn work_out(db: &Db) -> Result<JunkReport> {
    Ok(walk(db, None)?.0)
}

fn walk(db: &Db, wanted: Option<&JunkRow>) -> Result<(JunkReport, Vec<(String, String)>)> {
    // Every folder, also one that was only counted as a whole, with what lies directly in it.
    let mut ids: HashMap<i64, usize> = HashMap::new();
    let mut folders: Vec<Folder> = Vec::new();
    let mut stmt = db
        .conn
        .prepare("SELECT dir_id, volume_id, path FROM dirs")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        ids.insert(r.get(0)?, folders.len());
        folders.push(Folder {
            volume_id: r.get(1)?,
            path: r.get(2)?,
            files: 0,
            bytes: 0,
            changed_at: None,
        });
    }
    // Names that say what the folder beside them is.
    let marks: HashSet<&str> = BUILD.iter().flat_map(|(_, m)| m.iter().copied()).collect();
    let mut beside: HashSet<(usize, &str)> = HashSet::new();
    let mut found: Vec<(usize, String, JunkRow)> = Vec::new();
    let mut newest = 0;
    let sql = "SELECT dir_id, name, kind, size, mtime_ns, rollup_bytes, rollup_files FROM entries
               WHERE deleted_in_scan IS NULL AND parent_entry IS NULL
                 AND (kind = 'file' OR rollup_bytes IS NOT NULL)";
    let mut stmt = db.conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let now = crate::scan::now_secs();
    while let Some(r) = rows.next()? {
        let Some(dir) = ids.get(&r.get(0)?).copied() else {
            continue;
        };
        let name: String = r.get(1)?;
        let changed_at = r
            .get::<_, Option<i64>>(4)?
            .map(|ns| ns.div_euclid(1_000_000_000));
        if r.get_ref(2)?.as_str()? != "file" {
            let whole = Folder {
                volume_id: folders[dir].volume_id.clone(),
                path: join(&folders[dir].path, &name),
                files: r.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0) as u64,
                bytes: r.get::<_, i64>(5)?.max(0) as u64,
                changed_at,
            };
            folders.push(whole);
            continue;
        }
        let size = r.get::<_, i64>(3)?.max(0) as u64;
        newest = newest.max(changed_at.unwrap_or(0));
        let folder = &mut folders[dir];
        folder.files += 1;
        folder.bytes += size;
        folder.changed_at = folder.changed_at.max(changed_at);
        let ending = name.rfind('.').map_or("", |at| &name[at..]);
        for mark in [marks.get(name.as_str()), marks.get(ending)]
            .into_iter()
            .flatten()
        {
            beside.insert((dir, mark));
        }
        let old = changed_at.is_some_and(|t| t < now - YEAR);
        let downloads = folder
            .path
            .split('/')
            .any(|p| p.eq_ignore_ascii_case("downloads"));
        if let Some((kind, care, why)) = file_kind(&name, size, old, downloads) {
            let row = JunkRow {
                kind,
                care,
                volume_id: folder.volume_id.clone(),
                path: join(&folder.path, &name),
                folder: false,
                scattered: false,
                files: 1,
                bytes: size,
                why: why.into(),
                changed_at,
            };
            found.push((dir, name, row));
        }
    }
    let dirs: HashMap<(&str, &str), usize> = folders
        .iter()
        .enumerate()
        .map(|(i, f)| ((f.volume_id.as_str(), f.path.as_str()), i))
        .collect();
    let mut order: Vec<usize> = (0..folders.len()).collect();
    // So that whatever is in a folder follows it at once.
    let key = |i: &usize| (&folders[*i].volume_id, folders[*i].path.replace('/', "\0"));
    order.sort_by_cached_key(|i| {
        let (volume, path) = key(i);
        (volume.clone(), path)
    });
    let mut out: Vec<JunkRow> = Vec::new();
    let mut inside: HashSet<usize> = HashSet::new();
    let mut at = 0;
    while at < order.len() {
        let folder = &folders[order[at]];
        let above = folder.path.rsplit_once('/').map_or("", |(above, _)| above);
        let parent = dirs.get(&(folder.volume_id.as_str(), above)).copied();
        let near = |mark: &str| parent.is_some_and(|p| beside.contains(&(p, mark)));
        let kind = folder_kind(&folder.path, &near).filter(|_| !of_a_program(&folder.path));
        let Some((kind, care, why)) = kind else {
            at += 1;
            continue;
        };
        let mut row = JunkRow {
            kind,
            care,
            volume_id: folder.volume_id.clone(),
            path: folder.path.clone(),
            folder: true,
            scattered: false,
            files: 0,
            bytes: 0,
            why,
            changed_at: None,
        };
        let below = format!("{}/", folder.path);
        while let Some(f) = order.get(at).map(|i| &folders[*i]) {
            let here = f.path == row.path || f.path.starts_with(&below);
            if f.volume_id != row.volume_id || !here {
                break;
            }
            row.files += f.files;
            row.bytes += f.bytes;
            row.changed_at = row.changed_at.max(f.changed_at);
            inside.insert(order[at]);
            at += 1;
        }
        if row.files > 0 {
            out.push(row);
        }
    }
    let mut small: BTreeMap<(JunkKind, String, String), JunkRow> = BTreeMap::new();
    let mut files = Vec::new();
    for (dir, _, row) in found {
        if inside.contains(&dir) || of_a_program(&folders[dir].path) {
            continue;
        }
        // What a compiler made is one row for a folder; the rest that is small, one for a volume.
        let place = match row.kind {
            JunkKind::Build => folders[dir].path.clone(),
            _ if row.bytes >= LEAST && row.kind != JunkKind::Crumbs => {
                out.push(row);
                continue;
            }
            _ => String::new(),
        };
        let is_wanted = wanted.is_some_and(|w| {
            let same = (w.kind, &w.volume_id, &w.path, &w.why);
            w.scattered && same == (row.kind, &row.volume_id, &place, &row.why)
        });
        if is_wanted {
            files.push((row.volume_id.clone(), row.path.clone()));
        }
        let key = (
            row.kind,
            row.volume_id.clone(),
            format!("{place}\0{}", row.why),
        );
        let sum = small.entry(key).or_insert_with(|| JunkRow {
            path: place,
            folder: true,
            scattered: true,
            files: 0,
            bytes: 0,
            changed_at: None,
            ..row.clone()
        });
        sum.files += 1;
        sum.bytes += row.bytes;
        sum.changed_at = sum.changed_at.max(row.changed_at);
    }
    out.extend(small.into_values());
    let mut kinds: BTreeMap<JunkKind, (u64, u64)> = BTreeMap::new();
    for row in &out {
        let sum = kinds.entry(row.kind).or_default();
        sum.0 += row.bytes;
        sum.1 += row.files;
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    out.truncate(KEPT);
    let kinds = kinds
        .into_iter()
        .map(|(k, (bytes, files))| (k, bytes, files));
    let report = JunkReport {
        rows: out,
        kinds: kinds.collect(),
    };
    Ok((report, files))
}

fn of_a_program(path: &str) -> bool {
    let mut parts = path.split('/');
    parts.any(|p| PROGRAMS.contains(&p) || p.ends_with(".app"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_needs_more_than_its_name() {
        let kind = |path: &str, beside: &[&str]| {
            folder_kind(path, &|mark| beside.contains(&mark)).map(|(kind, _, _)| kind)
        };
        assert_eq!(kind("a/target", &["Cargo.toml"]), Some(JunkKind::Build));
        assert_eq!(kind("a/target", &[]), None);
        assert_eq!(kind("core/db", &[".qpf"]), Some(JunkKind::Build));
        assert_eq!(kind("a/node_modules", &[]), Some(JunkKind::Build));
        assert_eq!(kind("home/me/.cargo/registry", &[]), Some(JunkKind::Cache));
        assert_eq!(kind("home/me/my.cache", &[]), None);
        assert_eq!(kind("$RECYCLE.BIN", &[]), Some(JunkKind::Leftover));
    }

    #[test]
    fn files_are_known_by_name_size_and_age() {
        let kind = |name: &str, size, old, downloads| {
            file_kind(name, size, old, downloads).map(|(kind, _, _)| kind)
        };
        assert_eq!(kind("Thumbs.db", 1, false, false), Some(JunkKind::Crumbs));
        assert_eq!(kind("run.log", 1, false, false), None);
        assert_eq!(
            kind("run.log", LARGE_LOG, false, false),
            Some(JunkKind::LargeText)
        );
        assert_eq!(
            kind("core.1234", 1, false, false),
            Some(JunkKind::CrashDump)
        );
        assert_eq!(kind("core.rs", 1, false, false), None);
        assert_eq!(kind("setup.exe", 1, true, true), Some(JunkKind::Installer));
        assert_eq!(kind("setup.exe", 1, true, false), None);
        // Models are .obj files too.
        assert_eq!(kind("teapot.obj", 1, false, false), None);
    }
}
