use crate::maps::GuestMemoryLimitExceeded;
use std::error::Error;

/// Error type returned by emulation operations (load, run, memory access).
#[derive(Debug)]
pub struct MwemuError {
    pub message: String,
    pub guest_memory_limit_exceeded: Option<GuestMemoryLimitExceeded>,
}

impl MwemuError {
    /// Create a new error with the given message.
    pub fn new(message: &str) -> MwemuError {
        MwemuError {
            message: message.to_string(),
            guest_memory_limit_exceeded: None,
        }
    }
}

impl std::fmt::Display for MwemuError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "MWEMU Error: {}", self.message)
    }
}

impl From<GuestMemoryLimitExceeded> for MwemuError {
    fn from(error: GuestMemoryLimitExceeded) -> Self {
        Self {
            message: error.to_string(),
            guest_memory_limit_exceeded: Some(error),
        }
    }
}

impl Error for MwemuError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.guest_memory_limit_exceeded
            .as_ref()
            .map(|error| error as &dyn Error)
    }
}
