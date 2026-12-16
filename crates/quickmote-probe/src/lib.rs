//! Read-only host capability and session feasibility probe for Quickmote.
//!
//! `quickmote-probe` inspects a local macOS or Linux (Ubuntu) host without modifying OS
//! configuration, prompting for permissions, or emitting private identifiers. It reports
//! confirmed prerequisites separately from untested runtime capture and input behavior.

pub mod inspector;
pub mod linux;
pub mod macos;
pub mod model;
pub mod sanitize;
pub mod tailscale;

use crate::inspector::{LiveSystemInspector, SystemInspector};
use crate::model::{
    AssessmentBasis, CapabilityCheck, ConfirmationStatus, HostSessionState, Platform, ProbeReport,
    SessionStateAssessment, SupportStatus, SCHEMA_VERSION,
};
use crate::tailscale::probe_tailscale;

/// Output serialization format selected by the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable plain text report.
    Text,
    /// Machine-readable RFC 8259 JSON report.
    Json,
}

/// Parsed CLI command action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliAction {
    /// Execute the host probe and emit output in the selected format.
    Run(OutputFormat),
    /// Display help text and exit with status `0`.
    Help,
    /// Display crate version and exit with status `0`.
    Version,
}

/// Returns the formatted CLI help text.
#[must_use]
pub fn help_text() -> &'static str {
    "quickmote-probe - Read-only host capability and session feasibility probe\n\
\n\
USAGE:\n\
    quickmote-probe [OPTIONS]\n\
\n\
OPTIONS:\n\
    --text          Emit a human-readable text report (default)\n\
    --json          Emit a machine-readable RFC 8259 JSON report\n\
    -h, --help      Print help information and exit\n\
    -V, --version   Print version information and exit\n"
}

/// Returns the formatted CLI version line.
#[must_use]
pub fn version_text() -> String {
    format!("quickmote-probe {}", env!("CARGO_PKG_VERSION"))
}

/// Parses command-line arguments (excluding `argv[0]`).
///
/// # Errors
///
/// Returns a concise user-facing error message if conflicting or unknown flags are passed.
pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut selected_format: Option<OutputFormat> = None;

    for raw in args {
        match raw.as_ref() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--text" => {
                if selected_format == Some(OutputFormat::Json) {
                    return Err("cannot specify both `--text` and `--json`".to_string());
                }
                selected_format = Some(OutputFormat::Text);
            }
            "--json" => {
                if selected_format == Some(OutputFormat::Text) {
                    return Err("cannot specify both `--text` and `--json`".to_string());
                }
                selected_format = Some(OutputFormat::Json);
            }
            unknown => {
                return Err(format!(
                    "unrecognized argument `{unknown}` (run with `--help` for usage)"
                ));
            }
        }
    }

    Ok(CliAction::Run(
        selected_format.unwrap_or(OutputFormat::Text),
    ))
}

/// Runs the probe for the specified target [`Platform`] using a [`SystemInspector`].
#[must_use]
pub fn run_probe(inspector: &dyn SystemInspector, platform: Platform) -> ProbeReport {
    match platform {
        Platform::MacOs => macos::probe_macos(inspector),
        Platform::Linux => linux::probe_linux(inspector),
        Platform::Other => probe_other(inspector),
    }
}

/// Runs the probe against the live host OS.
#[must_use]
pub fn run_live_probe() -> ProbeReport {
    let inspector = LiveSystemInspector;
    run_probe(&inspector, Platform::current())
}

/// Runs a minimal fallback probe on unsupported operating systems.
#[must_use]
pub fn probe_other(inspector: &dyn SystemInspector) -> ProbeReport {
    let ts = probe_tailscale(inspector, Platform::Other);
    let mut warnings = vec![
        "Host platform is neither Linux nor macOS; only generic checks were executed.".to_string(),
    ];
    if let Some(warning) = ts.warning {
        warnings.push(warning);
    }

    let capabilities = vec![
        CapabilityCheck {
            id: "platform.support".to_string(),
            category: "platform".to_string(),
            status: SupportStatus::Unavailable,
            summary: "Quickmote M0 capability probe supports Linux (Ubuntu) and macOS hosts"
                .to_string(),
            evidence: format!("os={}", std::env::consts::OS),
            note:
                "No platform-specific capture or hardware encoder checks are defined for this OS."
                    .to_string(),
        },
        ts.check,
    ];

    let session_matrix = HostSessionState::all()
        .into_iter()
        .map(|state| SessionStateAssessment {
            state,
            capture: SupportStatus::Unknown,
            input: SupportStatus::Unknown,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "TBD".to_string(),
            notes: "Platform is outside the current Quickmote Linux/macOS host scope.".to_string(),
        })
        .collect();

    ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform: Platform::Other,
        os_summary: std::env::consts::OS.to_string(),
        arch: inspector.target_arch(),
        capabilities,
        session_matrix,
        tailscale_path: ts.path_status,
        warnings,
    }
}
