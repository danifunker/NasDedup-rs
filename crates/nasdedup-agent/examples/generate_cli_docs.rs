//! Regenerates `docs/cli-reference.md` from the clap definitions, so the
//! reference can never drift from the code. Pure Rust and cross-platform; the
//! pre-commit hook runs it whenever `crates/nasdedup-agent/src/cli/` changes.
//!
//! `cargo run -p nasdedup-agent --example generate_cli_docs`
//! `cargo run -p nasdedup-agent --example generate_cli_docs -- --check` (CI: fail on drift)

use std::fmt::Write as _;
use std::path::PathBuf;

use clap::{Command, CommandFactory};

fn render(cmd: &Command, path: &str, depth: usize, out: &mut String) {
    let heading = "#".repeat((depth + 2).min(6));
    let _ = writeln!(out, "{heading} `{path}`\n");
    if let Some(about) = cmd.get_long_about().or_else(|| cmd.get_about()) {
        let _ = writeln!(out, "{about}\n");
    }

    let positionals: Vec<_> = cmd.get_positionals().collect();
    let options: Vec<_> = cmd
        .get_arguments()
        .filter(|a| !a.is_positional() && !a.is_global_set() && !a.is_hide_set())
        .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
        .collect();
    if !positionals.is_empty() || !options.is_empty() {
        let _ = writeln!(out, "| Argument | Description |\n| --- | --- |");
        for a in positionals.iter().chain(options.iter()) {
            let name = match a.get_long() {
                Some(long) => match a.get_value_names() {
                    Some(v) if a.get_action().takes_values() => format!("--{long} <{}>", v[0]),
                    _ => format!("--{long}"),
                },
                None => format!("<{}>", a.get_id().as_str().to_uppercase()),
            };
            let mut help = a
                .get_long_help()
                .or_else(|| a.get_help())
                .map(|h| h.to_string())
                .unwrap_or_default()
                .replace('\n', " ")
                .replace('|', "\\|");
            if a.is_required_set() {
                help.push_str(" Required.");
            }
            let _ = writeln!(out, "| `{name}` | {help} |");
        }
        out.push('\n');
    }
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        render(sub, &format!("{path} {}", sub.get_name()), depth + 1, out);
    }
}

fn main() {
    let mut cmd = nasdedup_agent::cli::Cli::command();
    cmd.build();

    let mut out = String::from(
        "# nasdedup CLI reference\n\n\
         Generated from the clap definitions by\n\
         `cargo run -p nasdedup-agent --example generate_cli_docs`. Do not edit by hand.\n\n\
         Exit codes: 0 success, 1 failure, 2 usage error, 3 not found, 4 permission denied,\n\
         6 scan completed but some paths could not be read, 130 interrupted.\n\
         `--format json` wraps every result as\n\
         `{ \"schema_version\": 1, \"status\": { \"error\", \"code\", \"message\" }, \"result\": ... }`.\n\n\
         ## Global flags\n\n| Argument | Description |\n| --- | --- |\n",
    );
    for a in cmd.get_arguments().filter(|a| a.is_global_set()) {
        let long = a.get_long().unwrap_or_default();
        let value = a
            .get_value_names()
            .map(|v| format!(" <{}>", v[0]))
            .unwrap_or_default();
        let help = a
            .get_long_help()
            .or_else(|| a.get_help())
            .map(|h| h.to_string())
            .unwrap_or_default()
            .replace('\n', " ");
        let _ = writeln!(out, "| `--{long}{value}` | {help} |");
    }
    out.push('\n');
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        render(sub, &format!("nasdedup {}", sub.get_name()), 0, &mut out);
    }

    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/cli-reference.md");
    if std::env::args().any(|a| a == "--check") {
        let current = std::fs::read_to_string(&target).unwrap_or_default();
        if current.replace("\r\n", "\n") != out {
            eprintln!(
                "docs/cli-reference.md is out of date; run the generator and commit the result"
            );
            std::process::exit(1);
        }
        return;
    }
    std::fs::write(&target, out).expect("writing docs/cli-reference.md");
    println!("wrote {}", target.display());
}
