//! Exit-code table for `nasdedup`. The numbers are part of the public CLI
//! contract - scripts may switch on them. Codes 0-5 and 130 mean what they mean
//! in rusty-backup's `rb-cli`; 6 is ours. This module is the only copy.

use nasdedup_controller::{Failure, FailureKind};

/// Operation completed successfully.
pub const SUCCESS: i32 = 0;

/// Generic failure: I/O, a database error, anything without a more specific code.
pub const GENERIC_FAILURE: i32 = 1;

/// Usage error: bad flag, unknown verb, a rules file that does not parse.
pub const USAGE_ERROR: i32 = 2;

/// A named thing does not exist: the scan root, a rules file, a scan ID.
pub const NOT_FOUND: i32 = 3;

/// Permission denied for the operation as a whole (not for one path inside a scan).
pub const PERMISSION_DENIED: i32 = 4;

/// User declined an interactive prompt. Reserved; nothing prompts before phase 3.
pub const USER_DECLINED: i32 = 5;

/// It finished, but some paths could not be read, or a verify or recheck found a damaged file.
pub const COMPLETED_WITH_ERRORS: i32 = 6;

/// SIGINT (Ctrl-C). Shell convention is 128 + signal number.
pub const SIGINT: i32 = 130;

/// An error that names the exit code it should produce.
#[derive(Debug)]
pub struct CodedError {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for CodedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodedError {}

fn coded(code: i32, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CodedError {
        code,
        message: message.into(),
    })
}

/// A controller's failure, coded by its kind.
pub fn from_failure(f: Failure) -> anyhow::Error {
    let code = match f.kind {
        FailureKind::BadRequest => USAGE_ERROR,
        FailureKind::NotFound => NOT_FOUND,
        FailureKind::PermissionDenied => PERMISSION_DENIED,
        FailureKind::Other => GENERIC_FAILURE,
    };
    coded(code, f.message)
}

/// The exit code an error asks for, or [`GENERIC_FAILURE`].
///
/// Walks the whole `anyhow` chain, so `.context(..)` does not downgrade a coded error.
pub fn code_for(err: &anyhow::Error) -> i32 {
    err.chain()
        .find_map(|e| e.downcast_ref::<CodedError>())
        .map(|c| c.code)
        .unwrap_or(GENERIC_FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_error_is_a_generic_failure() {
        assert_eq!(code_for(&anyhow::anyhow!("boom")), GENERIC_FAILURE);
    }

    #[test]
    fn a_coded_error_keeps_its_code_under_context() {
        let wrapped = from_failure(Failure::new(FailureKind::NotFound, "no such scan"))
            .context("while showing errors");
        assert_eq!(code_for(&wrapped), NOT_FOUND);
        assert!(format!("{wrapped:#}").contains("no such scan"));
    }

    #[test]
    fn a_controller_failure_is_coded_by_kind() {
        for (kind, code) in [
            (FailureKind::BadRequest, USAGE_ERROR),
            (FailureKind::NotFound, NOT_FOUND),
            (FailureKind::PermissionDenied, PERMISSION_DENIED),
            (FailureKind::Other, GENERIC_FAILURE),
        ] {
            assert_eq!(code_for(&from_failure(Failure::new(kind, "x"))), code);
        }
    }
}
