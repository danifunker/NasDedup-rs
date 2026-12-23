//! Structured output for every verb.
//!
//! `--format text` (default) is for people; `--format json` is for scripts and
//! wraps every result in the same envelope rusty-backup's `rb-cli` uses:
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "status": { "error": false, "code": 0, "message": null },
//!   "result": { ... per-verb payload ... }
//! }
//! ```
//!
//! On failure `status.error` is true, `status.code` is the exit code (see
//! [`crate::cli::exit`]), `status.message` says why and `result` is null. A
//! scan that finishes with unreadable paths is not a failure: it has a result,
//! `error` false, and `code` 6.

use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::Result;
use serde::Serialize;

/// Bump when a field is removed or changes meaning; adding fields does not bump it.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text (default).
    #[default]
    Text,
    /// Pretty-printed JSON, status-wrapped.
    Json,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Text => "text",
            Self::Json => "json",
        })
    }
}

// The format in force, so the error path in `main` can answer in kind.
static ACTIVE_FORMAT: AtomicU8 = AtomicU8::new(0);

pub fn record_active_format(format: OutputFormat) {
    ACTIVE_FORMAT.store(format as u8, Ordering::Relaxed);
}

pub fn active_format() -> OutputFormat {
    if ACTIVE_FORMAT.load(Ordering::Relaxed) == OutputFormat::Json as u8 {
        OutputFormat::Json
    } else {
        OutputFormat::Text
    }
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub error: bool,
    pub code: i32,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Envelope<T: Serialize> {
    pub schema_version: u32,
    pub status: Status,
    pub result: Option<T>,
}

/// Print `result` as the JSON envelope, with the exit code the process will return.
pub fn emit_envelope<T: Serialize>(result: &T, code: i32) -> Result<()> {
    let env = Envelope {
        schema_version: SCHEMA_VERSION,
        status: Status {
            error: false,
            code,
            message: None,
        },
        result: Some(result),
    };
    println!("{}", serde_json::to_string_pretty(&env)?);
    Ok(())
}

/// When JSON was asked for, print the failure as an envelope on stdout.
pub fn emit_error_envelope_for(err: &anyhow::Error) {
    if active_format() != OutputFormat::Json {
        return;
    }
    let env: Envelope<()> = Envelope {
        schema_version: SCHEMA_VERSION,
        status: Status {
            error: true,
            code: crate::cli::exit::code_for(err),
            message: Some(format!("{err:#}")),
        },
        result: None,
    };
    if let Ok(text) = serde_json::to_string_pretty(&env) {
        println!("{text}");
    }
}

pub use nasdedup_controller::table::format_size;
