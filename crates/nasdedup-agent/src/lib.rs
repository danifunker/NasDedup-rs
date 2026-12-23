//! The NasDedup agent. The binary (`src/bin/nasdedup.rs`) only parses arguments
//! and maps errors to exit codes; everything it does lives in [`cli`], on top
//! of `nasdedup-core`.

pub mod cli;
