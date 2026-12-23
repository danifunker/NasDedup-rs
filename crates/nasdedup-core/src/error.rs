//! Failures a caller has to tell apart. Everything else is a plain `anyhow` error.

/// Why the engine turned a request down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A named thing does not exist: a scan ID, a volume, a folder.
    NotFound,
    /// The request makes no sense as given, or would damage the index.
    Refused,
}

/// An error that carries its [`Fault`]; found again with `downcast_ref` along the chain.
#[derive(Debug)]
pub struct CoreError {
    pub fault: Fault,
    pub message: String,
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CoreError {}

pub fn not_found(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CoreError {
        fault: Fault::NotFound,
        message: message.into(),
    })
}

pub fn refused(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CoreError {
        fault: Fault::Refused,
        message: message.into(),
    })
}
