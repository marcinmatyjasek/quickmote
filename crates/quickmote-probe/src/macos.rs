//! Read-only macOS capability and session feasibility probe.
//!
//! All system queries go through [`SystemInspector`], including strictly read-only,
//! non-prompting TCC permission preflight checks (`CGPreflightScreenCaptureAccess` and
//! `AXIsProcessTrusted` on live macOS hosts).

use crate::inspector::{CommandResult, SystemInspector};
use crate::model::{
    AssessmentBasis, CapabilityCheck, ConfirmationStatus, HostSessionState, Platform, ProbeReport,
    SessionStateAssessment, SupportStatus, SCHEMA_VERSION,
};
use crate::sanitize::sanitize_text;
use crate::tailscale::probe_tailscale;

const VIDEOTOOLBOX_FRAMEWORK: &str = "/System/Library/Frameworks/VideoToolbox.framework";
const SCREENCAPTUREKIT_FRAMEWORK: &str = "/System/Library/Frameworks/ScreenCaptureKit.framework";

/// Runs the read-only macOS host capability probe using the provided inspector.
#[must_use]
pub fn probe_macos(inspector: &dyn SystemInspector) -> ProbeReport {
    let mut warnings = Vec::new();
    let mut capabilities = Vec::new();

    let os_summary = detect_macos_version(inspector, &mut warnings);
    let arch = detect_arch(inspector);

    let display_info = inspect_displays(inspector);
    capabilities.push(display_info.check.clone());

    let videotoolbox_check = inspect_framework(
        inspector,
        "encoder.videotoolbox",
        "encoder",
        "VideoToolbox",
        VIDEOTOOLBOX_FRAMEWORK,
        "Framework presence does not confirm live H.264 hardware encode/decode throughput; requires M5 runtime verification.",
    );
    capabilities.push(videotoolbox_check);

    let sck_present = inspector.path_exists(SCREENCAPTUREKIT_FRAMEWORK);
    let sck_check = inspect_framework(
        inspector,
        "capture.screencapturekit",
        "capture",
        "ScreenCaptureKit",
        SCREENCAPTUREKIT_FRAMEWORK,
        "Framework presence on disk does not establish live capture or session behavior; requires M5 runtime verification.",
    );
    capabilities.push(sck_check);

    let screen_perm = inspector.screen_capture_permission();
    capabilities.push(build_screen_recording_check(screen_perm));

    let access_perm = inspector.accessibility_permission();
    capabilities.push(build_accessibility_check(access_perm));

    let ts = probe_tailscale(inspector, Platform::MacOs);
    capabilities.push(ts.check);
    if let Some(warning) = ts.warning {
        warnings.push(warning);
    }

    let session_matrix =
        build_macos_session_matrix(&display_info, sck_present, screen_perm, access_perm);

    ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform: Platform::MacOs,
        os_summary,
        arch,
        capabilities,
        session_matrix,
        tailscale_path: ts.path_status,
        warnings,
    }
}

fn detect_macos_version(inspector: &dyn SystemInspector, warnings: &mut Vec<String>) -> String {
    let CommandResult::Ok(output) = inspector.run_command("sw_vers", &[]) else {
        warnings.push("Could not run `sw_vers`; macOS version is unknown.".to_string());
        return "macOS (unknown version)".to_string();
    };
    if !output.success {
        warnings.push("`sw_vers` returned a non-zero exit status.".to_string());
        return "macOS (unknown version)".to_string();
    }

    let mut product_name = None;
    let mut product_version = None;
    let mut build_version = None;

    for line in output.stdout.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let value = val.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "ProductName" => product_name = Some(value.to_string()),
            "ProductVersion" => product_version = Some(value.to_string()),
            "BuildVersion" => build_version = Some(value.to_string()),
            _ => {}
        }
    }

    let name = product_name.unwrap_or_else(|| "macOS".to_string());
    match (product_version, build_version) {
        (Some(ver), Some(build)) => sanitize_text(&format!("{name} {ver} ({build})")),
        (Some(ver), None) => sanitize_text(&format!("{name} {ver}")),
        _ => sanitize_text(&name),
    }
}

fn detect_arch(inspector: &dyn SystemInspector) -> String {
    if let CommandResult::Ok(output) = inspector.run_command("uname", &["-m"]) {
        let trimmed = output.stdout.trim();
        if output.success && !trimmed.is_empty() {
            return sanitize_text(trimmed);
        }
    }
    inspector.target_arch()
}

#[derive(Debug, Clone)]
struct MacDisplayInfo {
    active_count: Option<usize>,
    check: CapabilityCheck,
}

fn inspect_displays(inspector: &dyn SystemInspector) -> MacDisplayInfo {
    let result = inspector.run_command("system_profiler", &["SPDisplaysDataType"]);
    let CommandResult::Ok(output) = result else {
        return MacDisplayInfo {
            active_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "Could not inspect displays via system_profiler".to_string(),
                evidence: "system_profiler=unavailable".to_string(),
                note: "Display availability could not be observed; verify connected displays on the macOS host."
                    .to_string(),
            },
        };
    };

    if !output.success || output.stdout.trim().is_empty() {
        return MacDisplayInfo {
            active_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "system_profiler SPDisplaysDataType returned no display data".to_string(),
                evidence: "system_profiler=failed_or_empty".to_string(),
                note: "Display availability could not be established from system_profiler."
                    .to_string(),
            },
        };
    }

    let mut chipsets: Vec<String> = Vec::new();
    let mut displays_indent: Option<usize> = None;
    let mut resolution_count = 0usize;
    let mut online_yes_count = 0usize;
    let mut saw_graphics_header = false;

    for raw_line in output.stdout.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();

        if trimmed.starts_with("Graphics/Displays:") {
            saw_graphics_header = true;
        }

        if let Some(d_indent) = displays_indent {
            if indent <= d_indent {
                displays_indent = None;
            }
        }

        if trimmed == "Displays:" {
            displays_indent = Some(indent);
            continue;
        }

        if let Some(model) = trimmed.strip_prefix("Chipset Model:") {
            let model_clean = sanitize_text(model.trim());
            if !model_clean.is_empty() && !chipsets.iter().any(|c| c == &model_clean) {
                chipsets.push(model_clean);
            }
        }

        if displays_indent.is_some() {
            if trimmed.starts_with("Resolution:") {
                resolution_count += 1;
            } else if trimmed.eq_ignore_ascii_case("Online: Yes") {
                online_yes_count += 1;
            }
        }
    }

    let active_displays = resolution_count.max(online_yes_count);
    let chipset_summary = if chipsets.is_empty() {
        "unknown".to_string()
    } else {
        chipsets.join("; ")
    };

    if active_displays > 0 {
        MacDisplayInfo {
            active_count: Some(active_displays),
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Confirmed,
                summary: format!("Detected {active_displays} active display(s) via system_profiler"),
                evidence: format!("active_displays={active_displays}, gpu={chipset_summary}"),
                note: "Active display presence does not guarantee capture while locked or headless; verify both in M5."
                    .to_string(),
            },
        }
    } else if saw_graphics_header || !chipsets.is_empty() {
        MacDisplayInfo {
            active_count: Some(0),
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unavailable,
                summary: "No active physical or virtual displays reported by system_profiler"
                    .to_string(),
                evidence: format!("active_displays=0, gpu={chipset_summary}"),
                note: "Headless macOS operation without an attached display or virtual display requires M5 verification."
                    .to_string(),
            },
        }
    } else {
        MacDisplayInfo {
            active_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "Unrecognized system_profiler SPDisplaysDataType output".to_string(),
                evidence: "system_profiler=unrecognized".to_string(),
                note: "Verify display status directly on the macOS host.".to_string(),
            },
        }
    }
}

fn inspect_framework(
    inspector: &dyn SystemInspector,
    id: &str,
    category: &str,
    name: &str,
    path: &str,
    note: &str,
) -> CapabilityCheck {
    let exists = inspector.path_exists(path);
    if exists {
        CapabilityCheck {
            id: id.to_string(),
            category: category.to_string(),
            status: SupportStatus::Unknown,
            summary: format!(
                "{name} framework bundle is present on disk (runtime support unverified)"
            ),
            evidence: format!("framework_path={path}, present=true"),
            note: note.to_string(),
        }
    } else {
        CapabilityCheck {
            id: id.to_string(),
            category: category.to_string(),
            status: SupportStatus::Unavailable,
            summary: format!("{name} framework bundle was not found"),
            evidence: format!("framework_path={path}, present=false"),
            note: note.to_string(),
        }
    }
}

fn build_screen_recording_check(status: SupportStatus) -> CapabilityCheck {
    let (summary, evidence) = match status {
        SupportStatus::Confirmed => (
            "Screen Recording TCC preflight returned granted for this process".to_string(),
            "api=CGPreflightScreenCaptureAccess, granted=true".to_string(),
        ),
        SupportStatus::MissingPermission => (
            "Screen Recording permission is not granted to this process".to_string(),
            "api=CGPreflightScreenCaptureAccess, granted=false".to_string(),
        ),
        SupportStatus::Unavailable => (
            "Screen Recording permission check reported unavailable".to_string(),
            "api=CGPreflightScreenCaptureAccess, status=unavailable".to_string(),
        ),
        SupportStatus::Unknown => (
            "Screen Recording TCC status could not be determined".to_string(),
            "api=CGPreflightScreenCaptureAccess, status=unknown".to_string(),
        ),
    };

    CapabilityCheck {
        id: "permission.screen_recording".to_string(),
        category: "permission".to_string(),
        status,
        summary,
        evidence,
        note: "Read-only preflight without prompting; the signed Quickmote app bundle will require its own Screen Recording grant and live capture test in M5."
            .to_string(),
    }
}

fn build_accessibility_check(status: SupportStatus) -> CapabilityCheck {
    let (summary, evidence) = match status {
        SupportStatus::Confirmed => (
            "Accessibility TCC preflight returned trusted for this process".to_string(),
            "api=AXIsProcessTrusted, trusted=true".to_string(),
        ),
        SupportStatus::MissingPermission => (
            "Accessibility permission is not granted to this process".to_string(),
            "api=AXIsProcessTrusted, trusted=false".to_string(),
        ),
        SupportStatus::Unavailable => (
            "Accessibility permission check reported unavailable".to_string(),
            "api=AXIsProcessTrusted, status=unavailable".to_string(),
        ),
        SupportStatus::Unknown => (
            "Accessibility TCC status could not be determined".to_string(),
            "api=AXIsProcessTrusted, status=unknown".to_string(),
        ),
    };

    CapabilityCheck {
        id: "permission.accessibility".to_string(),
        category: "permission".to_string(),
        status,
        summary,
        evidence,
        note: "Read-only preflight without prompting; Accessibility trust is required for macOS host input injection and must be verified with the app bundle in M5."
            .to_string(),
    }
}

fn build_macos_session_matrix(
    displays: &MacDisplayInfo,
    sck_present: bool,
    screen_perm: SupportStatus,
    access_perm: SupportStatus,
) -> Vec<SessionStateAssessment> {
    let active_capture = if !sck_present {
        SupportStatus::Unavailable
    } else if screen_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };

    let active_input = if access_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };

    let active_confirmation = if screen_perm == SupportStatus::MissingPermission
        || access_perm == SupportStatus::MissingPermission
    {
        ConfirmationStatus::Required
    } else {
        ConfirmationStatus::Unknown
    };

    let active_basis = if displays.active_count.is_some_and(|n| n > 0) {
        AssessmentBasis::Observed
    } else {
        AssessmentBasis::Hypothesis
    };

    let active_notes = format!(
        "Observed Screen Recording={screen_perm}, Accessibility={access_perm}, ScreenCaptureKit_present={sck_present}, active_displays={}. Live ScreenCaptureKit capture, input injection, and periodic macOS consent prompts require M5 testing.",
        displays
            .active_count
            .map_or_else(|| "unknown".to_string(), |n| n.to_string())
    );

    let locked_capture = if !sck_present {
        SupportStatus::Unavailable
    } else if screen_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };
    let locked_input = if access_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };

    let headless_observed = displays.active_count == Some(0);
    let headless_basis = if headless_observed {
        AssessmentBasis::Observed
    } else {
        AssessmentBasis::Hypothesis
    };
    let headless_capture = if !sck_present {
        SupportStatus::Unavailable
    } else if screen_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };
    let headless_input = if access_perm == SupportStatus::MissingPermission {
        SupportStatus::MissingPermission
    } else {
        SupportStatus::Unknown
    };
    let headless_notes = if headless_observed {
        "Observed 0 active displays via system_profiler; headless capture with a virtual display or dummy plug requires M5 verification."
            .to_string()
    } else {
        "Headless macOS capture without a connected physical monitor or virtual display has not been exercised; verify in M5."
            .to_string()
    };

    vec![
        SessionStateAssessment {
            state: HostSessionState::ActiveDesktop,
            capture: active_capture,
            input: active_input,
            local_confirmation_required: active_confirmation,
            basis: active_basis,
            pending_milestone: "M5".to_string(),
            notes: active_notes,
        },
        SessionStateAssessment {
            state: HostSessionState::LockedScreen,
            capture: locked_capture,
            input: locked_input,
            local_confirmation_required: active_confirmation,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "M5".to_string(),
            notes: "macOS typically restricts ScreenCaptureKit frames and synthetic input while the screen is locked; verify lock/unlock behavior in M5."
                .to_string(),
        },
        SessionStateAssessment {
            state: HostSessionState::NoSignedInUser,
            capture: SupportStatus::Unavailable,
            input: SupportStatus::Unavailable,
            local_confirmation_required: ConfirmationStatus::Required,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "M5".to_string(),
            notes: "ScreenCaptureKit and user-level Accessibility grants operate inside a signed-in Aqua GUI session; local interactive sign-in is required before user-session agents can run."
                .to_string(),
        },
        SessionStateAssessment {
            state: HostSessionState::PostRebootPreLogin,
            capture: SupportStatus::Unavailable,
            input: SupportStatus::Unavailable,
            local_confirmation_required: ConfirmationStatus::Required,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "M5".to_string(),
            notes: "After reboot before local sign-in (and FileVault unlock if enabled), user desktop capture and input agents cannot run; verify startup behavior in M5."
                .to_string(),
        },
        SessionStateAssessment {
            state: HostSessionState::HeadlessNoMonitor,
            capture: headless_capture,
            input: headless_input,
            local_confirmation_required: active_confirmation,
            basis: headless_basis,
            pending_milestone: "M5".to_string(),
            notes: headless_notes,
        },
    ]
}
