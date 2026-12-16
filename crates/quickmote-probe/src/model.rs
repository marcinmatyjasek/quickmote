//! Data model for Quickmote host capability and session feasibility probe reports.
//!
//! All types in this module are pure data structures with zero external dependencies,
//! designed for deterministic text and JSON serialization.

use std::fmt;

/// Current JSON report schema version emitted by `quickmote-probe`.
pub const SCHEMA_VERSION: u32 = 1;

/// Operating system platform classification reported in a [`ProbeReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Apple macOS host.
    MacOs,
    /// Linux host (including Ubuntu).
    Linux,
    /// Any other operating system.
    Other,
}

impl Platform {
    /// Returns the canonical lowercase identifier for the platform.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }

    /// Detects the compile-time target platform.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outcome of a capability or feasibility check.
///
/// A detected binary, framework, or library alone does not establish that live capture
/// or remote input works at runtime; probe checks distinguish verified prerequisites from
/// untested runtime behavior (`Unknown`), absent capabilities (`Unavailable`), and
/// missing OS grants (`MissingPermission`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportStatus {
    /// Directly observed or confirmed available on the host.
    Confirmed,
    /// Directly observed to be absent, disabled, or unsupported in this state.
    Unavailable,
    /// Prerequisite exists, but an OS permission grant is currently missing.
    MissingPermission,
    /// Cannot be determined from read-only inspection or requires a later runtime test.
    Unknown,
}

impl SupportStatus {
    /// Returns the canonical snake_case identifier for serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Unavailable => "unavailable",
            Self::MissingPermission => "missing_permission",
            Self::Unknown => "unknown",
        }
    }

    /// Returns a compact uppercase label for human-readable reports.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "CONFIRMED",
            Self::Unavailable => "UNAVAILABLE",
            Self::MissingPermission => "MISSING_PERMISSION",
            Self::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for SupportStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether reconnecting or starting remote control requires interactive local confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationStatus {
    /// No interactive local confirmation is required.
    NotRequired,
    /// Interactive local approval, sign-in, or permission grant is required at the host.
    Required,
    /// Cannot be established without a live runtime test on the target host.
    Unknown,
    /// Not applicable because capture/input is unavailable in this host session state.
    NotApplicable,
}

impl ConfirmationStatus {
    /// Returns the canonical snake_case identifier for serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Required => "required",
            Self::Unknown => "unknown",
            Self::NotApplicable => "not_applicable",
        }
    }
}

impl fmt::Display for ConfirmationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Epistemic basis for a [`SessionStateAssessment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssessmentBasis {
    /// Grounded in a condition directly observed during this probe run.
    Observed,
    /// Platform assumption or expectation not yet directly exercised on this host.
    Hypothesis,
}

impl AssessmentBasis {
    /// Returns the canonical snake_case identifier for serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Hypothesis => "hypothesis",
        }
    }
}

impl fmt::Display for AssessmentBasis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Host desktop and login lifecycle states evaluated for unattended remote access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostSessionState {
    /// A user is signed in with an active, unlocked graphical desktop session.
    ActiveDesktop,
    /// A user session exists, but the screen is currently locked.
    LockedScreen,
    /// The host is running at a login screen with no signed-in desktop user.
    NoSignedInUser,
    /// The host has just rebooted and no user has logged in yet.
    PostRebootPreLogin,
    /// The host is running without an attached physical monitor.
    HeadlessNoMonitor,
}

impl HostSessionState {
    /// Returns all five canonical host session states in report order.
    #[must_use]
    pub const fn all() -> [Self; 5] {
        [
            Self::ActiveDesktop,
            Self::LockedScreen,
            Self::NoSignedInUser,
            Self::PostRebootPreLogin,
            Self::HeadlessNoMonitor,
        ]
    }

    /// Returns the canonical snake_case identifier for serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActiveDesktop => "active_desktop",
            Self::LockedScreen => "locked_screen",
            Self::NoSignedInUser => "no_signed_in_user",
            Self::PostRebootPreLogin => "post_reboot_pre_login",
            Self::HeadlessNoMonitor => "headless_no_monitor",
        }
    }
}

impl fmt::Display for HostSessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sanitized summary of observed Tailscale peer transport path status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscalePathStatus {
    /// Tailscale is running and at least one peer shows a direct endpoint path.
    Direct,
    /// Tailscale is running and reachable peers show only DERP-relayed paths.
    Relayed,
    /// Tailscale is running, but no online or active peers were observed.
    ConnectedNoPeers,
    /// Tailscale CLI or daemon is absent, stopped, or not logged in.
    Unavailable,
    /// Tailscale status could not be parsed or determined.
    Unknown,
}

impl TailscalePathStatus {
    /// Returns the canonical snake_case identifier for serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relayed => "relayed",
            Self::ConnectedNoPeers => "connected_no_peers",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for TailscalePathStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single read-only host capability check result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityCheck {
    /// Stable dot-separated identifier (for example, `display.outputs`).
    pub id: String,
    /// High-level grouping (for example, `display`, `encoder`, `permission`, `network`).
    pub category: String,
    /// Observed status for this check.
    pub status: SupportStatus,
    /// Concise human-readable summary of what was found.
    pub summary: String,
    /// Sanitized short factual detail backing the summary.
    pub evidence: String,
    /// Caveats and boundaries (for example, noting pending M1 or M5 runtime tests).
    pub note: String,
}

/// Feasibility assessment for a specific [`HostSessionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStateAssessment {
    /// Host session lifecycle state being assessed.
    pub state: HostSessionState,
    /// Expected or observed desktop capture feasibility in this state.
    pub capture: SupportStatus,
    /// Expected or observed remote input injection feasibility in this state.
    pub input: SupportStatus,
    /// Whether connecting or resuming requires interactive local confirmation.
    pub local_confirmation_required: ConfirmationStatus,
    /// Whether this assessment is grounded in direct observation or a hypothesis.
    pub basis: AssessmentBasis,
    /// Milestone responsible for live runtime verification (for example, `M1` or `M5`).
    pub pending_milestone: String,
    /// Concise explanation of observed facts, assumptions, and required tests.
    pub notes: String,
}

/// Complete, sanitized host capability and feasibility report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// Schema version for JSON consumers.
    pub schema_version: u32,
    /// Detected operating system platform.
    pub platform: Platform,
    /// Sanitized operating system name and version summary.
    pub os_summary: String,
    /// CPU architecture reported by the host (for example, `aarch64` or `x86_64`).
    pub arch: String,
    /// Ordered list of read-only capability checks performed on the host.
    pub capabilities: Vec<CapabilityCheck>,
    /// Five-state host session feasibility matrix.
    pub session_matrix: Vec<SessionStateAssessment>,
    /// Sanitized Tailscale transport path status.
    pub tailscale_path: TailscalePathStatus,
    /// Non-fatal warnings collected while inspecting the host.
    pub warnings: Vec<String>,
}
