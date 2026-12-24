//! The per-agent rules file: path globs mapped to a scan level, excludes, and
//! intentional-duplicate tags.
//!
//! Rules are versioned by the SHA-256 of their text, and every scan records the
//! version it ran with. Globs match the absolute path with `/` separators, on
//! every platform; a directory's level is inherited by everything below it, and
//! the last rule that matches a path wins. Level 0 is a rollup: once a folder is
//! rolled up, rules for paths inside it are not consulted.
//!
//! `contents` globs name the files to open (level 3), but only where files are
//! hashed anyway: an archive in a level 1 build tree stays closed.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use globset::{Glob, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The highest level a rule may name. Level 3 opens files with handlers.
pub const MAX_LEVEL: u8 = 3;

const BUILTIN: &str = include_str!("default_rules.toml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesFile {
    #[serde(default = "default_level")]
    default_level: u8,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    contents: Vec<String>,
    #[serde(default, rename = "external")]
    externals: Vec<ExternalDef>,
    #[serde(default)]
    limits: Limits,
    #[serde(default)]
    expansion: Expansion,
    #[serde(default, rename = "rule")]
    rules: Vec<RuleDef>,
    #[serde(default, rename = "tag")]
    tags: Vec<TagDef>,
}

fn default_level() -> u8 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDef {
    glob: String,
    level: u8,
}

/// How an outside program's output is read; see `nasdedup-handlers`' `external` module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speaks {
    #[serde(rename = "json")]
    Json,
    #[serde(rename = "7-zip")]
    SevenZip,
}

/// A program the user lets list files no handler here reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalDef {
    pub name: String,
    /// Its full path; it is never looked for.
    pub program: PathBuf,
    pub speaks: Speaks,
    /// `{file}` stands for the file; without it the file comes last.
    #[serde(default)]
    pub args: Vec<String>,
    pub extensions: Vec<String>,
    /// Raise it to have its files listed again, after an update of the program.
    #[serde(default)]
    pub version: u32,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

fn default_timeout() -> u64 {
    300
}

impl ExternalDef {
    pub fn takes(&self, name: &str) -> bool {
        let ending = name.rsplit('/').next().and_then(|n| n.rsplit_once('.'));
        let ending = ending.map(|(_, e)| e);
        ending.is_some_and(|e| self.extensions.iter().any(|x| x.eq_ignore_ascii_case(e)))
    }
}

/// What opening containers may cost (docs/BRIEF.md, "Limits for every container").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Containers inside containers, counting the outermost.
    pub depth: u32,
    pub members: usize,
    pub container_bytes: u64,
    pub scan_bytes: u64,
    /// Expanded bytes per stored byte.
    pub ratio: u64,
    pub scratch_bytes: u64,
    /// Memory one helper may take; a handler that needs more fails on that file.
    pub memory_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            depth: 8,
            members: 1_000_000,
            container_bytes: 256 << 30,
            scan_bytes: 4 << 40,
            // Deflate cannot pass 1032 to 1, so a blank disk image in a ZIP is still honest.
            ratio: 2000,
            scratch_bytes: 10 << 30,
            memory_bytes: 2 << 30,
        }
    }
}

/// When a rolled-up folder is flagged for expansion (docs/BRIEF.md, "Expansion flags").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Expansion {
    pub volume_percent: u64,
    pub largest: usize,
    pub growth_bytes: u64,
    pub growth_percent: u64,
}

impl Default for Expansion {
    fn default() -> Self {
        Expansion {
            volume_percent: 2,
            largest: 20,
            growth_bytes: 1 << 30,
            growth_percent: 25,
        }
    }
}

/// A path marked on purpose, e.g. an intentional duplicate, with the reason why.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagDef {
    pub glob: String,
    #[serde(default = "default_tag")]
    pub tag: String,
    pub reason: String,
}

fn default_tag() -> String {
    "intentional-duplicate".into()
}

#[derive(Debug, Clone)]
pub struct Rules {
    text: String,
    version: String,
    default_level: u8,
    levels: Vec<(GlobMatcher, u8)>,
    exclude: GlobSet,
    /// From [`Self::with_excludes`].
    also_excluded: GlobSet,
    tags: Vec<TagDef>,
    tag_globs: GlobSet,
    contents: GlobSet,
    externals: Vec<ExternalDef>,
    limits: Limits,
    expansion: Expansion,
}

impl Rules {
    /// The rules compiled into the binary (`default_rules.toml`).
    pub fn builtin() -> Self {
        Self::from_toml(BUILTIN).expect("the built-in rules parse")
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        let file: RulesFile = toml::from_str(text).context("parsing the rules file")?;
        if file.default_level > MAX_LEVEL {
            bail!(
                "default_level {} is not 0..={MAX_LEVEL}",
                file.default_level
            );
        }
        let mut levels = Vec::with_capacity(file.rules.len());
        for r in &file.rules {
            if r.level > MAX_LEVEL {
                bail!(
                    "rule {:?}: level {} is not 0..={MAX_LEVEL}",
                    r.glob,
                    r.level
                );
            }
            levels.push((glob(&r.glob)?.compile_matcher(), r.level));
        }
        let mut exclude = GlobSetBuilder::new();
        for g in &file.exclude {
            exclude.add(glob(g)?);
        }
        for x in &file.externals {
            if !x.program.is_absolute() {
                bail!("external {:?}: program must be a full path", x.name);
            }
        }
        let mut contents = GlobSetBuilder::new();
        for g in &file.contents {
            // `.ZIP` is an archive on every system, whatever its file names do about case.
            contents.add(GlobBuilder::new(g).case_insensitive(true).build()?);
        }
        let mut tag_globs = GlobSetBuilder::new();
        for t in &file.tags {
            tag_globs.add(glob(&t.glob)?);
        }
        Ok(Rules {
            text: text.to_string(),
            version: version_of(text),
            default_level: file.default_level,
            levels,
            exclude: exclude.build()?,
            also_excluded: GlobSet::empty(),
            tags: file.tags,
            tag_globs: tag_globs.build()?,
            contents: contents.build()?,
            externals: file.externals,
            limits: file.limits,
            expansion: file.expansion,
        })
    }

    /// The same rules, leaving out more. Unlike globs in the file, these are written by hand on a
    /// command line: a bare name or partial path matches anywhere, a full path only itself, and
    /// of the special characters only `*` and `?` (within one name) and `**` mean anything.
    pub fn with_excludes(mut self, more: &[String]) -> Result<Self> {
        if more.is_empty() {
            return Ok(self);
        }
        let mut added = GlobSetBuilder::new();
        self.text.push_str("\n# Left out as well (--exclude):\n");
        for given in more {
            let path = given.trim().trim_end_matches('/');
            if path.is_empty() {
                bail!("cannot leave out {given:?}: it names no folder");
            }
            let path = if cfg!(windows) {
                path.replace('\\', "/")
            } else {
                path.to_string()
            };
            let mut pattern = String::new();
            if !path.starts_with('/') && !std::path::Path::new(&path).is_absolute() {
                pattern.push_str("**/");
            }
            for c in path.chars() {
                match c {
                    '[' | ']' | '{' | '}' => pattern.extend(['[', c, ']']),
                    '\\' => pattern.push_str("[\\]"),
                    c => pattern.push(c),
                }
            }
            let glob = GlobBuilder::new(&pattern)
                .literal_separator(true)
                .backslash_escape(false)
                .case_insensitive(cfg!(any(windows, target_os = "macos")))
                .build()
                .with_context(|| format!("cannot leave out {given:?}"))?;
            added.add(glob);
            self.text.push_str(&format!("# {path:?}\n"));
        }
        self.also_excluded = added.build()?;
        self.version = version_of(&self.text);
        Ok(self)
    }

    /// A rules set with one level for everything and no excludes; for tests and `--level`.
    pub fn uniform(level: u8) -> Self {
        Self::from_toml(&format!("default_level = {level}\n")).expect("a uniform rules file parses")
    }

    /// The text these rules were parsed from, stored with each rules version.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn tags(&self) -> &[TagDef] {
        &self.tags
    }

    pub fn externals(&self) -> &[ExternalDef] {
        &self.externals
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The level for a file: its folder's rules, raised to 3 for a hashed file to be opened.
    pub fn level_for_file(&self, path: &str, folder: u8) -> u8 {
        match self.level_for(path, Some(folder)) {
            2 if self.contents.is_match(path) || self.externals.iter().any(|x| x.takes(path)) => 3,
            level => level,
        }
    }

    pub fn expansion(&self) -> Expansion {
        self.expansion
    }

    /// The tags whose glob matches `path`, as indexes into [`Self::tags`].
    pub fn tags_for(&self, path: &str) -> Vec<usize> {
        self.tag_globs.matches(path)
    }

    /// The level for `path`: the last matching rule, else what its folder has, else the default.
    pub fn level_for(&self, path: &str, inherited: Option<u8>) -> u8 {
        self.levels
            .iter()
            .rev()
            .find(|(m, _)| m.is_match(path))
            .map(|(_, level)| *level)
            .or(inherited)
            .unwrap_or(self.default_level)
    }

    pub fn is_excluded(&self, path: &str) -> bool {
        self.exclude.is_match(path) || self.also_excluded.is_match(path)
    }
}

fn version_of(text: &str) -> String {
    crate::hash::hex(&Sha256::digest(text.as_bytes())[..8])
}

fn glob(pattern: &str) -> Result<Glob> {
    GlobBuilder::new(pattern)
        // Windows and default macOS volumes fold case; matching must not be stricter than they are.
        .case_insensitive(cfg!(any(windows, target_os = "macos")))
        .build()
        .with_context(|| format!("bad glob {pattern:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_rules_parse_and_carry_the_nas_excludes() {
        let r = Rules::builtin();
        assert!(r.is_excluded("/volume1/Media/#snapshot"));
        assert!(r.is_excluded("/volume1/Software/@eaDir"));
        assert!(!r.is_excluded("/volume1/Media/Films"));
        assert_eq!(r.level_for("/volume1/Media/Films", None), 2);
        assert_eq!(r.level_for("/home/d/proj/target", None), 1);
        assert_eq!(r.level_for("C:/Windows", None), 0);
        assert_eq!(r.level_for("D:/$Recycle.Bin", None), 0);
        assert_eq!(r.expansion(), Expansion::default());
    }

    // The exclude list of the hub: names as a person writes them, not globs.
    #[test]
    fn folders_can_be_left_out_by_name_or_by_path() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let given = list(&[
            "/volume1/Time Machine/",
            "cache",
            "homes/*/tmp",
            "[Old] {x}",
            "*.bak",
        ]);
        let r = Rules::builtin().with_excludes(&given).unwrap();
        for out in [
            "/volume1/Time Machine",
            "/volume1/Media/cache",
            "/volume1/homes/dani/tmp",
            "/volume1/Games/[Old] {x}",
            "/volume1/a/b.bak",
            "/volume1/Media/@eaDir",
        ] {
            assert!(r.is_excluded(out), "{out}");
        }
        for kept in [
            "/volume1/Time Machine 2",
            "/volume2/Time Machine",
            "/volume1/caches",
            "/volume1/homes/dani/x/tmp",
            "/volume1/Games/O x",
        ] {
            assert!(!r.is_excluded(kept), "{kept}");
        }
        assert_ne!(r.version(), Rules::builtin().version());
        assert!(r.text().contains("Time Machine"));
        assert!(
            Rules::from_toml(r.text()).is_ok(),
            "what is stored still parses"
        );
        assert!(Rules::builtin().with_excludes(&list(&["/"])).is_err());
    }

    #[test]
    fn the_last_matching_rule_wins_and_levels_are_inherited() {
        let r = Rules::from_toml(
            r#"
            default_level = 1
            [[rule]]
            glob = "**/build"
            level = 0
            [[rule]]
            glob = "/src/keep/build"
            level = 2
            "#,
        )
        .unwrap();
        assert_eq!(r.level_for("/src/a/build", None), 0);
        assert_eq!(r.level_for("/src/keep/build", None), 2);
        assert_eq!(r.level_for("/src/keep/build/obj", Some(2)), 2);
        assert_eq!(r.level_for("/src/other", None), 1);
    }

    #[test]
    fn archives_are_opened_only_where_files_are_hashed() {
        let r = Rules::builtin();
        assert_eq!(r.limits(), Limits::default());
        assert_eq!(r.level_for_file("/volume1/Software/a.ZIP", 2), 3);
        assert_eq!(r.level_for_file("/volume1/Software/a.tar.gz", 2), 3);
        assert_eq!(r.level_for_file("/volume1/Software/a.dat", 2), 2);
        assert_eq!(r.level_for_file("/src/target/a.zip", 1), 1);
    }

    #[test]
    fn an_external_program_needs_a_full_path_and_brings_its_extensions() {
        let program = if cfg!(windows) {
            "C:/x/7z.exe"
        } else {
            "/x/7z"
        };
        let text = |program: &str| {
            format!(
                "[[external]]\nname = \"7-zip\"\nprogram = \"{program}\"\n\
                 speaks = \"7-zip\"\nextensions = [\"arj\"]\n"
            )
        };
        let r = Rules::from_toml(&text(program)).unwrap();
        assert_eq!(r.level_for_file("/a/x.ARJ", 2), 3);
        assert_eq!(r.level_for_file("/a.arj/x", 2), 2);
        assert_eq!(r.level_for_file("/a/x.arj", 1), 1);
        assert!(Rules::from_toml(&text("7z")).is_err());
    }

    #[test]
    fn the_version_follows_the_text() {
        let a = Rules::from_toml("default_level = 2\n").unwrap();
        let b = Rules::from_toml("default_level = 1\n").unwrap();
        assert_ne!(a.version(), b.version());
        assert_eq!(a.version(), Rules::uniform(2).version());
    }

    #[test]
    fn bad_levels_and_unknown_keys_are_rejected() {
        assert!(Rules::from_toml("default_level = 4\n").is_err());
        assert!(Rules::from_toml("defualt_level = 2\n").is_err());
        assert!(Rules::from_toml("[[rule]]\nglob = \"[\"\nlevel = 1\n").is_err());
    }

    #[test]
    fn tags_keep_their_reason() {
        let r = Rules::from_toml(
            "[[tag]]\nglob = \"/volume1/Media/Masters/**\"\nreason = \"kept on purpose\"\n",
        )
        .unwrap();
        assert_eq!(r.tags()[0].tag, "intentional-duplicate");
        assert_eq!(r.tags()[0].reason, "kept on purpose");
    }
}
