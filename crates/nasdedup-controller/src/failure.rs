//! Why a task failed, as plain data a shell can word, colour or turn into an exit code.

use nasdedup_core::error::{CoreError, Fault};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The request itself is wrong: a rules file that does not parse, a root that is a file.
    BadRequest,
    /// A named thing does not exist.
    NotFound,
    /// Permission denied for the task as a whole.
    PermissionDenied,
    /// Anything else.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Failure {
            kind,
            message: message.into(),
        }
    }

    /// An I/O failure on `what`, sorted by its kind.
    pub fn from_io(e: &std::io::Error, what: &str) -> Self {
        let kind = match e.kind() {
            std::io::ErrorKind::NotFound => FailureKind::NotFound,
            std::io::ErrorKind::PermissionDenied => FailureKind::PermissionDenied,
            _ => FailureKind::Other,
        };
        Failure::new(kind, format!("{what}: {e}"))
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        let fault = e
            .chain()
            .find_map(|c| c.downcast_ref::<CoreError>())
            .map(|c| c.fault);
        let kind = match fault {
            Some(Fault::NotFound) => FailureKind::NotFound,
            Some(Fault::Refused) => FailureKind::BadRequest,
            None => FailureKind::Other,
        };
        Failure::new(kind, format!("{e:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nasdedup_core::error::{not_found, refused};

    #[test]
    fn a_core_fault_keeps_its_kind_under_context() {
        let f = Failure::from(not_found("no scan 4").context("showing errors"));
        assert_eq!(f.kind, FailureKind::NotFound);
        assert_eq!(f.message, "showing errors: no scan 4");
        assert_eq!(Failure::from(refused("no")).kind, FailureKind::BadRequest);
        assert_eq!(
            Failure::from(anyhow::anyhow!("boom")).kind,
            FailureKind::Other
        );
    }

    #[test]
    fn io_errors_are_sorted_by_kind() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let f = Failure::from_io(&missing, "scan root");
        assert_eq!(f.kind, FailureKind::NotFound);
        assert!(f.message.starts_with("scan root: "));
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            Failure::from_io(&denied, "x").kind,
            FailureKind::PermissionDenied
        );
    }
}
