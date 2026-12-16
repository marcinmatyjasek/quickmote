//! Error types returned by Quickmote input translation, host injection, and latency analysis.

use std::fmt;

/// Errors that can occur during remote input setup, translation, injection, or latency sampling.
#[derive(Debug)]
pub enum InputError {
    /// The requested input backend is not supported on the current operating system or display server.
    UnsupportedPlatform(String),
    /// The desktop compositor or portal denied permission for remote input injection.
    PermissionDenied(String),
    /// Required D-Bus service, portal, or helper executable is unavailable.
    BackendUnavailable(String),
    /// Injecting a specific pointer or keyboard event into the host session failed.
    InjectionFailed(String),
    /// Caller supplied invalid configuration, bounds, or event arguments.
    InvalidArgument(String),
    /// Underlying operating-system I/O error.
    Io(std::io::Error),
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform(msg) => write!(f, "unsupported input platform: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "input permission denied: {msg}"),
            Self::BackendUnavailable(msg) => write!(f, "input backend unavailable: {msg}"),
            Self::InjectionFailed(msg) => write!(f, "input injection failed: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid input argument: {msg}"),
            Self::Io(err) => write!(f, "input I/O error: {err}"),
        }
    }
}

impl std::error::Error for InputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for InputError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}
