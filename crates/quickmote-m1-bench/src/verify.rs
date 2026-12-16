//! Pure, deterministic Ubuntu Milestone M1 verification evaluator.

use std::fmt;

use quickmote_capture::{
    select_linux_capture_strategy, CaptureError, ExperimentStatus, LinuxSessionContext,
    M1ExperimentMatrix, M1ScenarioId, M1ScenarioResult,
};
use quickmote_probe::model::{Platform, ProbeReport};
use quickmote_probe::sanitize::sanitize_text;

use crate::pipeline::PipelineRunReport;
use crate::{BenchError, SCHEMA_VERSION};

/// Default reproducible command recorded in [`UbuntuVerificationReport`].
pub const REPRODUCIBLE_VERIFY_COMMAND: &str =
    "cargo run -p quickmote-m1-bench -- verify-ubuntu --json";

/// Overall verification status for an Ubuntu Milestone M1 check run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UbuntuVerifyStatus {
    /// Active Ubuntu desktop verification passed with valid Annex-B H.264 output.
    Pass,
    /// Verification ran on Linux and observed a failure (e.g., invalid stream or unavailable backend).
    Fail,
    /// Live Ubuntu verification could not be executed in the current host or session state.
    Unverified,
}

impl UbuntuVerifyStatus {
    /// Returns the uppercase status string (`"PASS"`, `"FAIL"`, or `"UNVERIFIED"`).
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Unverified => "UNVERIFIED",
        }
    }
}

impl fmt::Display for UbuntuVerifyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complete sanitized Ubuntu Milestone M1 verification report.
#[derive(Debug, Clone, PartialEq)]
pub struct UbuntuVerificationReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Overall verification status (`PASS`, `FAIL`, or `UNVERIFIED`).
    pub status: UbuntuVerifyStatus,
    /// Host platform and CPU architecture string.
    pub platform: String,
    /// Concise explanation of the overall verification status.
    pub reason: String,
    /// Optional sanitized summary of the underlying host capability probe.
    pub probe_summary: Option<String>,
    /// Selected Linux capture strategy when resolved on Linux, or `None`.
    pub capture_strategy: Option<String>,
    /// Optional capture-to-encode benchmark report collected during verification.
    pub benchmark: Option<PipelineRunReport>,
    /// Five-scenario M1 Ubuntu capture session-state matrix.
    pub matrix: M1ExperimentMatrix,
    /// Reproducible CLI command for re-running this verification.
    pub reproducible_command: String,
}

/// Pure, deterministic evaluator for Milestone M1 Ubuntu capture and H.264 verification.
///
/// On non-Linux hosts (`Platform::MacOs` or `Platform::Other`), this always returns
/// [`UbuntuVerifyStatus::Unverified`] with all five M1 scenarios honestly marked unverified.
/// On `Platform::Linux`, it evaluates `probe`, `linux_ctx`, and `bench` without claiming
/// verification for unexercised session states.
#[must_use]
pub fn evaluate_ubuntu_verification(
    platform: Platform,
    probe: &ProbeReport,
    linux_ctx: Option<&LinuxSessionContext>,
    bench: Option<PipelineRunReport>,
) -> UbuntuVerificationReport {
    evaluate_ubuntu_verification_with_result(platform, probe, linux_ctx, bench.map(Ok))
}

/// Evaluates Milestone M1 Ubuntu verification while preserving any Linux benchmark runtime error.
///
/// Unlike passing `None`, passing `Some(Err(err))` on Linux surfaces [`UbuntuVerifyStatus::Fail`]
/// with sanitized error evidence instead of silently downgrading a runtime failure to `UNVERIFIED`.
#[must_use]
pub fn evaluate_ubuntu_verification_with_result(
    platform: Platform,
    probe: &ProbeReport,
    linux_ctx: Option<&LinuxSessionContext>,
    bench_result: Option<Result<PipelineRunReport, BenchError>>,
) -> UbuntuVerificationReport {
    let host_platform = format_host_platform(platform, &probe.arch);
    let probe_summary = Some(sanitize_text(&format!(
        "{} ({}, tailscale={})",
        probe.os_summary, probe.arch, probe.tailscale_path
    )));

    if platform != Platform::Linux {
        let reason = format!(
            "Live Ubuntu desktop capture and hardware H.264 verification requires execution on the target Ubuntu host (<ubuntu-host>); current host platform is `{host_platform}`."
        );
        let matrix = M1ExperimentMatrix::unverified_for_non_linux(&host_platform, &reason);
        let bench = bench_result.and_then(Result::ok);
        return UbuntuVerificationReport {
            schema_version: SCHEMA_VERSION,
            status: UbuntuVerifyStatus::Unverified,
            platform: host_platform,
            reason,
            probe_summary,
            capture_strategy: None,
            benchmark: bench,
            matrix,
            reproducible_command: REPRODUCIBLE_VERIFY_COMMAND.to_string(),
        };
    }

    evaluate_linux(host_platform, probe_summary, linux_ctx, bench_result)
}

fn format_host_platform(platform: Platform, arch: &str) -> String {
    let clean_arch = sanitize_text(arch.trim());
    if clean_arch.is_empty() {
        platform.as_str().to_string()
    } else {
        format!("{}-{clean_arch}", platform.as_str())
    }
}

fn evaluate_linux(
    host_platform: String,
    probe_summary: Option<String>,
    linux_ctx: Option<&LinuxSessionContext>,
    bench_result: Option<Result<PipelineRunReport, BenchError>>,
) -> UbuntuVerificationReport {
    let (capture_strategy, strategy_err) = match linux_ctx {
        Some(ctx) => match select_linux_capture_strategy(ctx) {
            Ok(kind) => (Some(kind.as_str().to_string()), None),
            Err(err) => (None, Some(err)),
        },
        None => (None, None),
    };

    let (bench, bench_err) = match bench_result {
        Some(Ok(report)) => (Some(report), None),
        Some(Err(err)) => (None, Some(err)),
        None => (None, None),
    };

    let (status, reason, active_result, reconnect_result) =
        classify_linux_outcome(strategy_err.as_ref(), bench.as_ref(), bench_err.as_ref());

    let scenarios = vec![
        active_result,
        reconnect_result,
        unverified_scenario(
            M1ScenarioId::HeadlessNoMonitor,
            "Headless host state without a physical monitor was not exercised in this run.",
        ),
        unverified_scenario(
            M1ScenarioId::LockedScreen,
            "Locked desktop session state was not exercised in this run.",
        ),
        unverified_scenario(
            M1ScenarioId::NoActiveSessionAndPostReboot,
            "Post-reboot / no-active-session login state was not exercised in this run.",
        ),
    ];

    let matrix = M1ExperimentMatrix {
        host_platform: host_platform.clone(),
        scenarios,
    };

    UbuntuVerificationReport {
        schema_version: SCHEMA_VERSION,
        status,
        platform: host_platform,
        reason,
        probe_summary,
        capture_strategy,
        benchmark: bench,
        matrix,
        reproducible_command: REPRODUCIBLE_VERIFY_COMMAND.to_string(),
    }
}

fn is_live_desktop_source(source_kind: &str) -> bool {
    matches!(
        source_kind,
        "wayland-portal-pipewire" | "x11grab" | "headless-virtual"
    )
}

fn classify_linux_outcome(
    strategy_err: Option<&CaptureError>,
    bench: Option<&PipelineRunReport>,
    bench_err: Option<&BenchError>,
) -> (
    UbuntuVerifyStatus,
    String,
    M1ScenarioResult,
    M1ScenarioResult,
) {
    let default_reconnect = unverified_scenario(
        M1ScenarioId::ReconnectWithoutDisplayPicker,
        "Reconnect reusing a persisted restore_token without display picker was not exercised in this run.",
    );

    if let Some(err) = strategy_err {
        let sanitized_err = sanitize_text(&err.to_string());
        let is_session_state_block = matches!(
            err,
            CaptureError::NoActiveSession(_)
                | CaptureError::SessionLocked(_)
                | CaptureError::HeadlessNoVirtualOutput(_)
        );
        if is_session_state_block {
            let reason = format!(
                "Active Ubuntu desktop capture could not be exercised in current session state: {sanitized_err}"
            );
            let active = M1ScenarioResult {
                scenario: M1ScenarioId::ActiveDesktopWithMonitor,
                status: ExperimentStatus::Unverified,
                evidence: String::new(),
                reason: reason.clone(),
            };
            return (
                UbuntuVerifyStatus::Unverified,
                reason,
                active,
                default_reconnect,
            );
        }

        let reason = format!("Linux desktop capture strategy unavailable: {sanitized_err}");
        let active = M1ScenarioResult {
            scenario: M1ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Failed,
            evidence: sanitized_err,
            reason: reason.clone(),
        };
        return (UbuntuVerifyStatus::Fail, reason, active, default_reconnect);
    }

    if let Some(err) = bench_err {
        let sanitized_err = sanitize_text(&err.to_string());
        let reason = format!("Linux capture-to-H.264 benchmark failed: {sanitized_err}");
        let active = M1ScenarioResult {
            scenario: M1ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Failed,
            evidence: sanitized_err,
            reason: reason.clone(),
        };
        return (UbuntuVerifyStatus::Fail, reason, active, default_reconnect);
    }

    match bench {
        Some(report)
            if is_live_desktop_source(&report.source_kind)
                && report.valid_annex_b_stream
                && report.metrics.frames_encoded > 0 =>
        {
            let evidence = sanitize_text(&format!(
                "source={}, backend={}, hardware={}, frames_encoded={}, valid_annex_b=true, p95_total_ms={:.3}",
                report.source_kind,
                report.encoder_backend,
                report.hardware_accelerated,
                report.metrics.frames_encoded,
                report.metrics.total_ms.p95_ms
            ));
            let active = M1ScenarioResult {
                scenario: M1ScenarioId::ActiveDesktopWithMonitor,
                status: ExperimentStatus::Passed,
                evidence: evidence.clone(),
                reason: "Active Linux capture-to-H.264 pipeline produced valid Annex-B output."
                    .to_string(),
            };
            let reconnect = if !report.display_picker_shown {
                let reason = if report.used_restore_token {
                    "Capture reused persisted restore_token without showing display picker."
                } else {
                    "Capture connected directly without showing an interactive display picker."
                };
                M1ScenarioResult {
                    scenario: M1ScenarioId::ReconnectWithoutDisplayPicker,
                    status: ExperimentStatus::Passed,
                    evidence,
                    reason: reason.to_string(),
                }
            } else {
                default_reconnect
            };
            let reason =
                "Linux capture-to-H.264 verification passed for active desktop; remaining host session states remain UNVERIFIED until exercised separately."
                    .to_string();
            (UbuntuVerifyStatus::Pass, reason, active, reconnect)
        }
        Some(report) if report.valid_annex_b_stream && report.metrics.frames_encoded > 0 => {
            let evidence = sanitize_text(&format!(
                "source={}, backend={}, hardware={}, frames_encoded={}, valid_annex_b=true, p95_total_ms={:.3}",
                report.source_kind,
                report.encoder_backend,
                report.hardware_accelerated,
                report.metrics.frames_encoded,
                report.metrics.total_ms.p95_ms
            ));
            let reason = format!(
                "Linux H.264 encoder benchmark succeeded using `{}` frames only; live Ubuntu desktop capture was not exercised and remains UNVERIFIED.",
                report.source_kind
            );
            let active = M1ScenarioResult {
                scenario: M1ScenarioId::ActiveDesktopWithMonitor,
                status: ExperimentStatus::Unverified,
                evidence,
                reason: reason.clone(),
            };
            (
                UbuntuVerifyStatus::Unverified,
                reason,
                active,
                default_reconnect,
            )
        }
        Some(report) => {
            let reason = format!(
                "Linux benchmark run failed H.264 validation (frames_encoded={}, valid_annex_b={}).",
                report.metrics.frames_encoded, report.valid_annex_b_stream
            );
            let active = M1ScenarioResult {
                scenario: M1ScenarioId::ActiveDesktopWithMonitor,
                status: ExperimentStatus::Failed,
                evidence: sanitize_text(&format!(
                    "source={}, backend={}, frames_encoded={}, valid_annex_b={}",
                    report.source_kind,
                    report.encoder_backend,
                    report.metrics.frames_encoded,
                    report.valid_annex_b_stream
                )),
                reason: reason.clone(),
            };
            (UbuntuVerifyStatus::Fail, reason, active, default_reconnect)
        }
        None => {
            let reason =
                "No live Linux capture-to-H.264 benchmark run was executed; active desktop verification remains UNVERIFIED."
                    .to_string();
            let active = M1ScenarioResult {
                scenario: M1ScenarioId::ActiveDesktopWithMonitor,
                status: ExperimentStatus::Unverified,
                evidence: String::new(),
                reason: reason.clone(),
            };
            (
                UbuntuVerifyStatus::Unverified,
                reason,
                active,
                default_reconnect,
            )
        }
    }
}

fn unverified_scenario(scenario: M1ScenarioId, reason: &str) -> M1ScenarioResult {
    M1ScenarioResult {
        scenario,
        status: ExperimentStatus::Unverified,
        evidence: String::new(),
        reason: reason.to_string(),
    }
}
