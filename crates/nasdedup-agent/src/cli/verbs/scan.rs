//! `nasdedup scan --path DIR` - scan one tree at levels 0-3 into the agent's
//! database.
//!
//! The first scan of a tree records everything; later scans are deltas (see
//! `nasdedup-core`'s `scan` module). `--path` may name any folder, so rescanning one
//! subtree after a cleanup does not walk the whole volume, and nothing outside
//! the subtree is judged. Exit code 6 means the scan finished but some paths
//! could not be read or `--verify` found a mismatch; the report lists them.
//! Exit code 130 means Ctrl-C stopped it; the next scan carries on from there.
//! A scan runs at low CPU and disk priority unless `--full-speed` is given.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use nasdedup_controller::scan::{RulesChoice, ScanAction, ScanController, ScanEffect, ScanRequest};
use nasdedup_controller::{ScanReport, SyncMarks, Verify};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, format_size, OutputFormat};

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// The folder to scan. Symlinks, junctions and mount points below it are
    /// recorded but never followed.
    #[arg(long, value_name = "DIR")]
    pub path: PathBuf,

    /// Rules file (TOML): path globs mapped to scan levels, excludes and tags.
    /// Defaults to the built-in rules; print those with `nasdedup show rules`.
    #[arg(long, value_name = "FILE")]
    pub rules: Option<PathBuf>,

    /// Scan everything at one level (0 rollup, 1 metadata, 2 hash, 3 contents), ignoring
    /// the rules' levels and excludes. For tests and one-off checks.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=3),
          conflicts_with = "rules")]
    pub level: Option<u8>,

    /// Re-hash files the delta scan would trust, to catch content that changed
    /// without a metadata change. Add `--verify-sample` to check only a share.
    #[arg(long)]
    pub verify: bool,

    /// With `--verify`: the percentage of unchanged hashed files to re-read.
    #[arg(long, value_name = "PERCENT", requires = "verify",
          value_parser = clap::value_parser!(u8).range(1..=100))]
    pub verify_sample: Option<u8>,

    /// Read names, sizes and dates only, and nothing inside any file. The way to
    /// begin with a large network share: follow it with `nasdedup compare`, which
    /// reads a little of the files that have the size of another one.
    #[arg(long, conflicts_with = "verify")]
    pub quick: bool,

    /// Hashing threads. Default: the CPU count, at most 4.
    #[arg(long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub threads: usize,

    /// Compete with other programs for the CPU and the disk. By default a scan
    /// gives way to them, which also makes it slower on an idle machine.
    #[arg(long)]
    pub full_speed: bool,

    /// Use this volume ID instead of the detected one. Needed where the mount's
    /// device cannot be seen, as inside the hub's container.
    #[arg(long, value_name = "ID")]
    pub volume_id: Option<String>,
}

pub fn run(globals: &GlobalFlags, args: ScanArgs) -> Result<i32> {
    let request = ScanRequest {
        path: args.path,
        db: globals.db_path(),
        rules: match (args.rules, args.level) {
            (Some(path), _) => RulesChoice::File(path),
            (None, Some(level)) => RulesChoice::Level(level),
            (None, None) => RulesChoice::Builtin,
        },
        exclude: Vec::new(),
        own_folders: Vec::new(),
        marks: SyncMarks::Label,
        verify: match (args.verify, args.verify_sample) {
            (false, _) => Verify::None,
            (true, None) | (true, Some(100)) => Verify::All,
            (true, Some(pct)) => Verify::Sample(pct),
        },
        threads: args.threads,
        full_speed: args.full_speed,
        quick: args.quick,
        volume_id: args.volume_id,
        agent_version: env!("APP_VERSION").to_string(),
    };
    let waker = Waker::new();
    let mut controller = ScanController::new(waker.clone());
    let start = ScanAction::Start(Box::new(request));
    match drive::run_cancellable(&mut controller, &waker, start, ScanAction::Cancel) {
        ScanEffect::Finished(report) => render(globals, &report),
        ScanEffect::Failed(failure) => Err(exit::from_failure(failure)),
        ScanEffect::AlreadyRunning => unreachable!("this process starts one scan"),
    }
}

fn render(globals: &GlobalFlags, report: &ScanReport) -> Result<i32> {
    let code = if !report.completed {
        exit::SIGINT
    } else if report.counts.errors > 0 {
        exit::COMPLETED_WITH_ERRORS
    } else {
        exit::SUCCESS
    };
    match globals.format {
        OutputFormat::Json => emit_envelope(report, code)?,
        OutputFormat::Text => print_text(report),
    }
    Ok(code)
}

fn print_text(r: &ScanReport) {
    let c = &r.counts;
    println!("Scan {} of {} {}", r.scan_id, r.root, r.status);
    println!(
        "  volume          {} (mounted at {})",
        r.volume_id, r.mount_root
    );
    println!("  rules version   {}", r.rules_version);
    println!("  folders         {}", c.dirs);
    println!(
        "  files           {} ({}, {} with hard links counted once)",
        c.files,
        format_size(c.bytes_logical),
        format_size(c.bytes_unique)
    );
    println!(
        "  on disk         {}, folders included",
        format_size(c.bytes_allocated)
    );
    println!(
        "  new {}  changed {}  unchanged {}  touched {}  renamed {}  deleted {}",
        c.new, c.changed, c.unchanged, c.touched, c.renamed, c.deleted
    );
    println!(
        "  hashed          {} files, {}",
        c.hashed_files,
        format_size(c.hashed_bytes)
    );
    if c.rollup_dirs > 0 {
        println!(
            "  rolled up       {} folders: {} files, {}",
            c.rollup_dirs,
            c.rollup_files,
            format_size(c.rollup_bytes)
        );
    }
    if c.containers > 0 {
        println!(
            "  archives        {} opened, {} members, {} listed only in part",
            c.containers, c.members, c.containers_incomplete
        );
    }
    if c.verified > 0 {
        println!(
            "  verified        {} files, {} mismatches",
            c.verified, c.verify_mismatches
        );
    }
    if c.symlinks + c.placeholders + c.hardlinks > 0 {
        println!(
            "  not read        {} links (not followed), {} cloud placeholders; {} hard links",
            c.symlinks, c.placeholders, c.hardlinks
        );
    }
    for root in &r.sync_roots {
        println!("  synced          {} through {}", root.path, root.provider);
    }
    println!("  elapsed         {:.1} s", r.elapsed_ms as f64 / 1000.0);
    if !r.completed {
        println!("  Stopped early: what was scanned is kept, and the next scan carries on from it");
    }
    for note in &r.notes {
        println!("  Note: {note}");
    }
    if c.errors > 0 {
        println!(
            "  Warning: {} paths could not be read; {} folders are incomplete and nothing under them was marked deleted",
            c.errors, c.incomplete_dirs
        );
        for e in &r.errors {
            println!("    {} [{}] {}", e.path, e.kind, e.message);
        }
        if r.errors_truncated {
            println!("    ... more: nasdedup show errors {}", r.scan_id);
        }
    }
}
