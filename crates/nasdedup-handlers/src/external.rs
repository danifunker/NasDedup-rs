//! Outside programs that list what no handler here reads, named by the user in
//! the rules file (`[[external]]`). Without any, nothing outside is ever run.
//!
//! The program is given the path of a temporary copy, never of the file itself,
//! and prints one of two things:
//!
//! - `speaks = "json"`: one JSON object per line, either
//!   `{"type": "entry", "path": "a/b.txt", "kind": "file", "size": 5, "crc32": 907060870, "mtime_ns": 0}`
//!   (only `path` is required) or `{"type": "note", "text": "..."}`. Other types
//!   are skipped, so the protocol can grow. A line that is not JSON is an error.
//! - `speaks = "7-zip"`: what 7-Zip's `l -slt` prints; the arguments are supplied.
//!
//! An exit code other than 0 marks the listing as partial. Its members' bytes are
//! not available, so archives inside are not opened.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use nasdedup_core::handler::{Confidence, EntryMeta, Handler, IndexCtx, ReadSeek};
use nasdedup_core::platform::{canonical, run_lines};
use nasdedup_core::rules::{ExternalDef, Speaks};
use serde::Deserialize;

pub struct External {
    id: String,
    version: u32,
    /// The program in the system's own spelling, however the rules file writes it.
    program: PathBuf,
    def: ExternalDef,
}

impl External {
    /// `None` when the program is not there, so its files wait until it is.
    pub fn new(def: &ExternalDef) -> Option<Self> {
        if !def.program.is_file() {
            log::warn!(
                "{} is not there; its files stay closed",
                def.program.display()
            );
            return None;
        }
        Some(External {
            id: format!("external:{}", def.name),
            // Any change to how it is run may change what it says.
            version: crc32fast::hash(format!("{def:?}").as_bytes()),
            program: canonical(&def.program).ok()?,
            def: def.clone(),
        })
    }

    fn arguments(&self, file: &str) -> Vec<String> {
        if self.def.speaks == Speaks::SevenZip {
            let fixed = ["l", "-slt", "-ba", "-sccUTF-8", "--"];
            let fixed = fixed.iter().map(|a| a.to_string());
            return fixed.chain([file.to_string()]).collect();
        }
        let mut args: Vec<String> = self.def.args.clone();
        if !args.iter().any(|a| a.contains("{file}")) {
            args.push("{file}".into());
        }
        args.iter().map(|a| a.replace("{file}", file)).collect()
    }
}

impl Handler for External {
    fn id(&self) -> &str {
        &self.id
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn runs_outside(&self) -> bool {
        true
    }

    // Known by extension alone: the user said which files are the program's.
    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        match (self.def.takes(name), head.is_empty()) {
            (true, false) => Confidence::Yes,
            (true, true) => Confidence::Maybe,
            (false, _) => Confidence::No,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let copy = ctx.scratch_copy(src, name)?;
        // In the system's own spelling: some programs take a `/` for an option.
        let file = canonical(copy.path())?;
        let file = file.to_str().context("the scratch path is not text")?;
        let args = self.arguments(file);
        // Beside the copy: a program that writes where it stands writes in our own folder.
        let at = copy.path().parent().context("the copy is in a folder")?;
        let limit = Duration::from_secs(self.def.timeout_seconds);
        let ctx = std::cell::RefCell::new(ctx);
        let cancelled = || ctx.borrow().cancelled();
        let mut record = Record::default();
        let mut line = |line: &str| match self.def.speaks {
            Speaks::Json => json_line(line, *ctx.borrow_mut()),
            Speaks::SevenZip => record.line(line, *ctx.borrow_mut()),
        };
        let code = run_lines(&self.program, &args, at, limit, &cancelled, &mut line)?;
        record.end(*ctx.borrow_mut())?;
        if code != 0 {
            bail!("{} ended with code {code}", self.def.name);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Line {
    Entry {
        path: String,
        #[serde(default)]
        kind: Option<String>,
        size: Option<u64>,
        crc32: Option<u32>,
        mtime_ns: Option<i64>,
    },
    Note {
        text: String,
    },
    #[serde(other)]
    Other,
}

fn json_line(line: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
    if line.trim().is_empty() {
        return Ok(());
    }
    match serde_json::from_str(line).context("it printed something that is not the protocol")? {
        Line::Entry {
            path,
            kind,
            size,
            crc32,
            mtime_ns,
        } => {
            ctx.emit_entry(EntryMeta {
                path: crate::clean_path(&path),
                kind: match kind.as_deref() {
                    Some("dir") => "dir",
                    Some("symlink") => "symlink",
                    Some("hardlink") => "hardlink",
                    _ => "file",
                },
                size,
                mtime_ns,
                crc32,
                ..EntryMeta::default()
            })?;
        }
        Line::Note { text } => ctx.emit_note(&text),
        Line::Other => {}
    }
    Ok(())
}

/// One `Key = Value` block of 7-Zip's listing; an empty line ends it.
#[derive(Default)]
struct Record {
    path: Option<String>,
    meta: EntryMeta,
    encrypted: bool,
}

impl Record {
    fn line(&mut self, line: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let Some((key, value)) = line.split_once(" = ") else {
            // `Key = ` with nothing after it has lost its last space.
            return if line.is_empty() {
                self.end(ctx)
            } else {
                Ok(())
            };
        };
        match key {
            "Path" => self.path = Some(value.to_string()),
            "Folder" if value == "+" => self.meta.kind = "dir",
            "Size" => self.meta.size = value.parse().ok(),
            "CRC" => self.meta.crc32 = u32::from_str_radix(value, 16).ok(),
            "Encrypted" => self.encrypted = value == "+",
            _ => {}
        }
        Ok(())
    }

    fn end(&mut self, ctx: &mut dyn IndexCtx) -> Result<()> {
        let done = std::mem::take(self);
        let Some(path) = done.path else {
            return Ok(());
        };
        let is_dir = done.meta.kind == "dir";
        let id = ctx.emit_entry(EntryMeta {
            path: crate::clean_path(&path),
            kind: if is_dir { "dir" } else { "file" },
            crc32: done.meta.crc32.filter(|_| !is_dir),
            ..done.meta
        })?;
        if done.encrypted {
            ctx.note_entry(id, "encrypted");
        }
        Ok(())
    }
}
