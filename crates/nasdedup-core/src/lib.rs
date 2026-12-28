//! Shared engine for the NasDedup agent and hub: the schema and its migrations,
//! the scan-level rules, the scanner with delta scans, hashing, and the handler
//! trait that content handlers implement.
//!
//! Nothing in this crate writes to a scanned tree. Files are opened read-only,
//! symlinks and junctions are never followed, and cloud-only placeholders are
//! never read. See `docs/BRIEF.md` for the requirements and `docs/PLAN.md` for
//! what each milestone adds.

// The write ban (clippy.toml). Raw system calls would get round it, so they stay in `platform`.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![deny(unsafe_code)]

pub mod alike;
pub mod cleanup;
pub mod compare;
mod contents;
pub mod db;
pub mod documents;
pub mod duplicates;
pub mod error;
pub mod figures;
mod flags;
pub mod handler;
pub mod hash;
pub mod helper;
pub mod junk;
#[allow(unsafe_code)]
pub mod lend;
pub mod only;
mod opener;
pub mod peek;
pub mod photos;
#[allow(unsafe_code)]
pub mod platform;
pub mod query;
pub mod recheck;
pub mod reference;
pub mod revisit;
pub mod rules;
pub mod scan;
pub mod search;
pub mod siblings;
pub mod songs;
pub mod sorting;
pub mod space;
pub mod steps;
mod store;
pub mod sync;
mod tree;
pub mod videos;
pub mod views;
pub mod volumes;
pub mod whereabouts;

pub use db::Db;
pub use handler::Registry;
pub use rules::Rules;
pub use scan::{run_scan, run_scan_monitored, ScanMonitor, ScanOptions, ScanReport, Verify};
