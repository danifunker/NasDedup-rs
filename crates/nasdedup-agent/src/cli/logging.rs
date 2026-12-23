//! Flags every verb accepts, and logger set-up. Results go to stdout; log
//! lines go to stderr, so `--format json` output stays parseable.

use std::path::PathBuf;

use clap::Args;

use super::output::OutputFormat;

#[derive(Debug, Clone, Args)]
pub struct GlobalFlags {
    /// Output format for the verb's result.
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,

    /// The agent's database. Defaults to the per-user data folder
    /// (`nasdedup/agent.db`), or `NASDEDUP_DB` when set.
    #[arg(long, global = true, value_name = "FILE", env = "NASDEDUP_DB")]
    pub db: Option<PathBuf>,

    /// Log verbosity on stderr.
    #[arg(long, global = true, value_name = "LEVEL", default_value = "warn",
          value_parser = ["off", "error", "warn", "info", "debug", "trace"])]
    pub log_level: String,
}

impl GlobalFlags {
    pub fn db_path(&self) -> PathBuf {
        self.db
            .clone()
            .unwrap_or_else(nasdedup_controller::default_db_path)
    }
}

pub fn init(globals: &GlobalFlags) {
    let level = globals.log_level.parse().unwrap_or(log::LevelFilter::Warn);
    let _ = env_logger::Builder::new()
        .filter_level(level)
        .format_timestamp_secs()
        .try_init();
}
