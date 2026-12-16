//! Milestone M1 capture-to-H.264-encode pipeline runner, latency benchmark, and Ubuntu verification CLI.

use std::error::Error;
use std::fmt;

use quickmote_capture::CaptureError;
use quickmote_media::MediaError;

pub mod cli;
pub mod format;
pub mod pipeline;
pub mod verify;

pub use cli::{
    build_linux_session_context, execute_run, execute_verify_ubuntu, help_text, parse_args,
    version_text, CliCommand, EncoderChoice, OutputFormat, PortalSourceChoice, RunOptions,
    SourceChoice, VerifyOptions, WaylandBackendChoice,
};
pub use format::{
    render_pipeline_json, render_pipeline_text, render_ubuntu_verify_json,
    render_ubuntu_verify_text,
};
pub use pipeline::{
    convert_pixel_format, frame_to_media, run_capture_encode_pipeline, PipelineRunReport,
};
pub use verify::{
    evaluate_ubuntu_verification, evaluate_ubuntu_verification_with_result,
    UbuntuVerificationReport, UbuntuVerifyStatus, REPRODUCIBLE_VERIFY_COMMAND,
};

/// Schema version for JSON reports emitted by `quickmote-m1-bench`.
pub const SCHEMA_VERSION: u32 = 1;

/// Structured errors returned by the M1 benchmark pipeline and CLI runner.
#[derive(Debug)]
pub enum BenchError {
    /// Capture source initialization or frame acquisition failure.
    Capture(CaptureError),
    /// Media validation, codec negotiation, or encoding failure.
    Media(MediaError),
    /// Invalid configuration parameter supplied to the pipeline.
    InvalidConfig(String),
    /// Requested capture source is unsupported on the current platform or session.
    UnsupportedSource(String),
    /// Output stream or file I/O failure.
    Io(String),
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture(err) => write!(f, "capture error: {err}"),
            Self::Media(err) => write!(f, "media error: {err}"),
            Self::InvalidConfig(msg) => write!(f, "invalid configuration: {msg}"),
            Self::UnsupportedSource(msg) => write!(f, "unsupported capture source: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl Error for BenchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Capture(err) => Some(err),
            Self::Media(err) => Some(err),
            Self::InvalidConfig(_) | Self::UnsupportedSource(_) | Self::Io(_) => None,
        }
    }
}

impl From<CaptureError> for BenchError {
    fn from(value: CaptureError) -> Self {
        Self::Capture(value)
    }
}

impl From<MediaError> for BenchError {
    fn from(value: MediaError) -> Self {
        Self::Media(value)
    }
}

impl From<std::io::Error> for BenchError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value.to_string())
    }
}
