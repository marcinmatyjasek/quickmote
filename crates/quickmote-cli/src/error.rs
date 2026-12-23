//! Unified error taxonomy for Milestone M2 host streaming, client receiving, sinks, and CLI.

use std::error::Error;
use std::fmt;

use quickmote_capture::CaptureError;
use quickmote_core::MvpError;
use quickmote_input::InputError;
use quickmote_media::MediaError;
use quickmote_transport::TransportError;

/// Top-level error type for `quickmote-cli` operations.
#[derive(Debug)]
pub enum M2Error {
    /// Command-line argument parsing or configuration validation error.
    Cli(String),
    /// Desktop or synthetic capture source failure.
    Capture(CaptureError),
    /// Remote input translation, host injection, or click-to-display latency measurement failure.
    Input(InputError),
    /// Video encoding, decoding, or pixel-buffer validation failure.
    Media(MediaError),
    /// QUIC transport, TLS trust, address policy, or control-stream failure.
    Transport(TransportError),
    /// Milestone M6 MVP identity, pairing, trust, discovery, reconnect, host-state, or clipboard error.
    Mvp(MvpError),
    /// Frame sink, binary viewer pipe, or native viewer subprocess error.
    Sink(String),
    /// Underlying operating-system I/O error.
    Io(std::io::Error),
}

impl fmt::Display for M2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cli(msg) => write!(f, "CLI error: {msg}"),
            Self::Capture(err) => write!(f, "capture error: {err}"),
            Self::Input(err) => write!(f, "input error: {err}"),
            Self::Media(err) => write!(f, "media error: {err}"),
            Self::Transport(err) => write!(f, "transport error: {err}"),
            Self::Mvp(err) => write!(f, "MVP error: {err}"),
            Self::Sink(msg) => write!(f, "sink error: {msg}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl Error for M2Error {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Capture(err) => Some(err),
            Self::Input(err) => Some(err),
            Self::Media(err) => Some(err),
            Self::Transport(err) => Some(err),
            Self::Mvp(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::Cli(_) | Self::Sink(_) => None,
        }
    }
}

impl From<CaptureError> for M2Error {
    fn from(err: CaptureError) -> Self {
        Self::Capture(err)
    }
}

impl From<InputError> for M2Error {
    fn from(err: InputError) -> Self {
        Self::Input(err)
    }
}

impl From<MediaError> for M2Error {
    fn from(err: MediaError) -> Self {
        Self::Media(err)
    }
}

impl From<TransportError> for M2Error {
    fn from(err: TransportError) -> Self {
        Self::Transport(err)
    }
}

impl From<MvpError> for M2Error {
    fn from(err: MvpError) -> Self {
        Self::Mvp(err)
    }
}

impl From<std::io::Error> for M2Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}
