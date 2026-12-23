//! Entry point for `nasdedup`. Parsing and handlers live in `nasdedup_agent::cli`.

use clap::Parser;
use nasdedup_agent::cli::{self, exit, output};

fn main() {
    nasdedup_controller::helper::run_if_helper();
    let cli = cli::Cli::parse();
    output::record_active_format(cli.globals.format);
    cli::logging::init(&cli.globals);

    let code = match cli::run(cli) {
        Ok(code) => code,
        Err(e) => {
            // A caller who asked for JSON gets the failure in that shape on stdout;
            // the plain line still goes to stderr, the human channel.
            output::emit_error_envelope_for(&e);
            eprintln!("error: {e:#}");
            exit::code_for(&e)
        }
    };
    std::process::exit(code);
}
