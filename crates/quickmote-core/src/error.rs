//! Error types for the Quickmote MVP core crate.

use std::fmt;

/// Errors returned by Quickmote MVP identity, pairing, trust, discovery, lifecycle, and clipboard operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MvpError {
    /// Invalid configuration or malformed input argument.
    InvalidInput(String),
    /// Persistent storage I/O or serialization failure.
    Storage(String),
    /// Cryptographic identity generation or parsing failure.
    Identity(String),
    /// Pairing code invalid, expired, or already consumed.
    Pairing(String),
    /// Device is untrusted, revoked, or lacks required permission.
    Unauthorized(String),
    /// Host already has an active client session and requires transfer confirmation.
    HostBusy(String),
    /// Clipboard operation failed or payload exceeded bounds.
    Clipboard(String),
    /// Host display/lock state query or restoration failed.
    HostState(String),
}

impl fmt::Display for MvpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::Storage(msg) => write!(f, "storage error: {msg}"),
            Self::Identity(msg) => write!(f, "identity error: {msg}"),
            Self::Pairing(msg) => write!(f, "pairing error: {msg}"),
            Self::Unauthorized(msg) => write!(f, "unauthorized: {msg}"),
            Self::HostBusy(msg) => write!(f, "host busy: {msg}"),
            Self::Clipboard(msg) => write!(f, "clipboard error: {msg}"),
            Self::HostState(msg) => write!(f, "host state error: {msg}"),
        }
    }
}

impl std::error::Error for MvpError {}
