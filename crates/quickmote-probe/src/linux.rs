//! Read-only Linux / Ubuntu capability and session feasibility probe.
//!
//! All inspection is performed through [`SystemInspector`], enabling live execution on
//! Ubuntu/Linux hosts and deterministic unit testing on any platform.

use crate::inspector::{CommandResult, SystemInspector};
use crate::model::{
    AssessmentBasis, CapabilityCheck, ConfirmationStatus, HostSessionState, Platform, ProbeReport,
    SessionStateAssessment, SupportStatus, SCHEMA_VERSION,
};
use crate::sanitize::sanitize_text;
use crate::tailscale::probe_tailscale;

/// Runs the read-only Linux host capability probe using the provided inspector.
#[must_use]
pub fn probe_linux(inspector: &dyn SystemInspector) -> ProbeReport {
    let mut warnings = Vec::new();
    let mut capabilities = Vec::new();

    let os_summary = detect_os_summary(inspector, &mut warnings);
    let arch = detect_arch(inspector);

    let session_info = inspect_session(inspector);
    capabilities.push(session_info.check.clone());

    let display_info = inspect_displays(inspector);
    capabilities.push(display_info.check.clone());

    let gpu_check = inspect_gpu_and_render_nodes(inspector);
    capabilities.push(gpu_check);

    let encoder_check = inspect_h264_encoders(inspector);
    capabilities.push(encoder_check);

    let capture_prereq = inspect_capture_prerequisites(inspector, &session_info);
    capabilities.push(capture_prereq.check.clone());

    let input_prereq = inspect_input_prerequisites(inspector, &session_info);
    let input_prereq_status = input_prereq.status;
    capabilities.push(input_prereq);

    let ts = probe_tailscale(inspector, Platform::Linux);
    capabilities.push(ts.check);
    if let Some(warning) = ts.warning {
        warnings.push(warning);
    }

    let session_matrix = build_linux_session_matrix(
        &session_info,
        &display_info,
        &capture_prereq,
        input_prereq_status,
    );

    ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform: Platform::Linux,
        os_summary,
        arch,
        capabilities,
        session_matrix,
        tailscale_path: ts.path_status,
        warnings,
    }
}

fn detect_os_summary(inspector: &dyn SystemInspector, warnings: &mut Vec<String>) -> String {
    let Some(content) = inspector.read_to_string("/etc/os-release") else {
        warnings.push("Could not read /etc/os-release; OS version is unknown.".to_string());
        return "Linux (unknown distribution)".to_string();
    };

    let mut pretty_name = None;
    let mut name = None;
    let mut version_id = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            pretty_name = Some(unquote_os_release(val));
        } else if let Some(val) = line.strip_prefix("NAME=") {
            name = Some(unquote_os_release(val));
        } else if let Some(val) = line.strip_prefix("VERSION_ID=") {
            version_id = Some(unquote_os_release(val));
        }
    }

    if let Some(pretty) = pretty_name.filter(|s| !s.is_empty()) {
        return sanitize_text(&pretty);
    }
    match (name, version_id) {
        (Some(n), Some(v)) if !n.is_empty() && !v.is_empty() => sanitize_text(&format!("{n} {v}")),
        (Some(n), _) if !n.is_empty() => sanitize_text(&n),
        _ => "Linux (unparsed /etc/os-release)".to_string(),
    }
}

fn unquote_os_release(value: &str) -> String {
    let trimmed = value.trim();
    let double_quoted = trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"');
    let single_quoted = trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'');
    if double_quoted || single_quoted {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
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
struct LinuxSessionInfo {
    session_type: String,
    desktop_env: String,
    active_graphical: bool,
    locked_observed: bool,
    no_user_session_observed: bool,
    check: CapabilityCheck,
}

#[derive(Debug, Default)]
struct LoginctlSession {
    session_type: Option<String>,
    state: Option<String>,
    active: Option<bool>,
    locked_hint: Option<bool>,
    class: Option<String>,
}

fn inspect_session(inspector: &dyn SystemInspector) -> LinuxSessionInfo {
    let desktop_env = inspector
        .env_var("XDG_CURRENT_DESKTOP")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_session_type = inspector
        .env_var("XDG_SESSION_TYPE")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let has_wayland_display = inspector
        .env_var("WAYLAND_DISPLAY")
        .is_some_and(|s| !s.trim().is_empty());
    let has_x11_display = inspector
        .env_var("DISPLAY")
        .is_some_and(|s| !s.trim().is_empty());

    let loginctl = inspect_loginctl_sessions(inspector);
    let loginctl_type = loginctl
        .primary
        .as_ref()
        .and_then(|s| s.session_type.clone());

    let resolved_type = if matches!(env_session_type.as_deref(), Some("wayland" | "x11")) {
        env_session_type.clone().unwrap_or_default()
    } else if matches!(loginctl_type.as_deref(), Some("wayland" | "x11")) {
        loginctl_type.clone().unwrap_or_default()
    } else if has_wayland_display {
        "wayland".to_string()
    } else if has_x11_display {
        "x11".to_string()
    } else {
        env_session_type
            .clone()
            .or(loginctl_type)
            .unwrap_or_else(|| "unknown".to_string())
    };

    let is_graphical_type = matches!(resolved_type.as_str(), "wayland" | "x11");
    let locked_observed = loginctl
        .primary
        .as_ref()
        .and_then(|s| s.locked_hint)
        .unwrap_or(false);
    let session_active = loginctl
        .primary
        .as_ref()
        .map(|s| s.active.unwrap_or(false) || s.state.as_deref() == Some("active"))
        .unwrap_or(has_wayland_display || has_x11_display);

    let no_user_session_observed =
        loginctl.available && loginctl.graphical_session_count == 0 && !is_graphical_type;
    let active_graphical = is_graphical_type && session_active && !locked_observed;

    let desktop_label = desktop_env.unwrap_or_else(|| "unknown".to_string());

    let (status, summary) = if no_user_session_observed {
        (
            SupportStatus::Unavailable,
            "No signed-in user graphical session observed via loginctl".to_string(),
        )
    } else if is_graphical_type && locked_observed {
        (
            SupportStatus::Confirmed,
            format!("Detected {resolved_type} graphical session (currently locked)"),
        )
    } else if active_graphical {
        (
            SupportStatus::Confirmed,
            format!("Detected active {resolved_type} desktop session ({desktop_label})"),
        )
    } else if is_graphical_type {
        (
            SupportStatus::Confirmed,
            format!("Detected {resolved_type} session ({desktop_label})"),
        )
    } else if resolved_type == "tty" {
        (
            SupportStatus::Unavailable,
            "Current session is non-graphical (tty)".to_string(),
        )
    } else {
        (
            SupportStatus::Unknown,
            "Could not determine desktop environment or display server session".to_string(),
        )
    };

    let evidence = format!(
        "session_type={resolved_type}, desktop={desktop_label}, wayland_env={has_wayland_display}, x11_env={has_x11_display}, loginctl_available={}, graphical_sessions={}, user_sessions={}, locked_hint={locked_observed}",
        loginctl.available, loginctl.graphical_session_count, loginctl.user_session_count
    );

    let check = CapabilityCheck {
        id: "session.desktop_environment".to_string(),
        category: "session".to_string(),
        status,
        summary,
        evidence,
        note: "Session detection reports current host state only; unattended reconnect across lock/logout/reboot requires M1 runtime verification."
            .to_string(),
    };

    LinuxSessionInfo {
        session_type: resolved_type,
        desktop_env: desktop_label,
        active_graphical,
        locked_observed,
        no_user_session_observed,
        check,
    }
}

struct LoginctlSummary {
    available: bool,
    user_session_count: usize,
    graphical_session_count: usize,
    primary: Option<LoginctlSession>,
}

fn inspect_loginctl_sessions(inspector: &dyn SystemInspector) -> LoginctlSummary {
    let list_res = inspector.run_command("loginctl", &["list-sessions", "--no-legend"]);
    let CommandResult::Ok(output) = list_res else {
        return LoginctlSummary {
            available: false,
            user_session_count: 0,
            graphical_session_count: 0,
            primary: None,
        };
    };
    if !output.success {
        return LoginctlSummary {
            available: false,
            user_session_count: 0,
            graphical_session_count: 0,
            primary: None,
        };
    }

    let mut session_ids = Vec::new();
    for line in output.stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(id) = trimmed.split_whitespace().next() {
            session_ids.push(id.to_string());
        }
    }

    let preferred_id = inspector
        .env_var("XDG_SESSION_ID")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut user_sessions = Vec::new();
    for id in &session_ids {
        if let Some(details) = query_loginctl_session(inspector, id) {
            let is_user_class = details
                .class
                .as_deref()
                .is_none_or(|c| c == "user" || c == "user-early");
            if is_user_class {
                user_sessions.push((id.clone(), details));
            }
        }
    }

    let is_graphical =
        |s: &LoginctlSession| matches!(s.session_type.as_deref(), Some("wayland" | "x11"));

    let user_session_count = user_sessions.len();
    let graphical_session_count = user_sessions
        .iter()
        .filter(|(_, s)| is_graphical(s))
        .count();

    // Prefer graphical sessions over SSH/TTY sessions even if `XDG_SESSION_ID` points to SSH.
    let primary_idx = preferred_id
        .as_deref()
        .and_then(|pref| {
            user_sessions
                .iter()
                .position(|(id, s)| id == pref && is_graphical(s))
        })
        .or_else(|| {
            user_sessions.iter().position(|(_, s)| {
                is_graphical(s) && (s.active == Some(true) || s.state.as_deref() == Some("active"))
            })
        })
        .or_else(|| user_sessions.iter().position(|(_, s)| is_graphical(s)))
        .or_else(|| {
            preferred_id
                .as_deref()
                .and_then(|pref| user_sessions.iter().position(|(id, _)| id == pref))
        })
        .or_else(|| (!user_sessions.is_empty()).then_some(0));

    let primary = primary_idx.map(|idx| user_sessions.swap_remove(idx).1);

    LoginctlSummary {
        available: true,
        user_session_count,
        graphical_session_count,
        primary,
    }
}

fn query_loginctl_session(inspector: &dyn SystemInspector, id: &str) -> Option<LoginctlSession> {
    let res = inspector.run_command(
        "loginctl",
        &[
            "show-session",
            id,
            "-p",
            "Type",
            "-p",
            "State",
            "-p",
            "Active",
            "-p",
            "LockedHint",
            "-p",
            "Class",
        ],
    );
    let CommandResult::Ok(output) = res else {
        return None;
    };
    if !output.success {
        return None;
    }

    let mut session = LoginctlSession::default();
    for line in output.stdout.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "Type" => session.session_type = Some(value.to_ascii_lowercase()),
            "State" => session.state = Some(value.to_ascii_lowercase()),
            "Active" => session.active = Some(value.eq_ignore_ascii_case("yes")),
            "LockedHint" => session.locked_hint = Some(value.eq_ignore_ascii_case("yes")),
            "Class" => session.class = Some(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    Some(session)
}

#[derive(Debug, Clone)]
struct DisplayInfo {
    connected_count: Option<usize>,
    check: CapabilityCheck,
}

fn inspect_displays(inspector: &dyn SystemInspector) -> DisplayInfo {
    let Some(entries) = inspector.list_dir("/sys/class/drm") else {
        return DisplayInfo {
            connected_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "Could not inspect /sys/class/drm display connectors".to_string(),
                evidence: "drm_dir=unavailable".to_string(),
                note:
                    "Display connector inspection requires readable /sys/class/drm sysfs entries."
                        .to_string(),
            },
        };
    };

    let mut connected = Vec::new();
    let mut disconnected = 0usize;
    let mut inspected = 0usize;

    for entry in entries {
        if !entry.starts_with("card") || !entry.contains('-') {
            continue;
        }
        if entry.to_ascii_lowercase().contains("writeback") {
            continue;
        }
        let status_path = format!("/sys/class/drm/{entry}/status");
        if let Some(status_raw) = inspector.read_to_string(&status_path) {
            inspected += 1;
            let state = status_raw.trim().to_ascii_lowercase();
            if state == "connected" {
                connected.push(entry);
            } else if state == "disconnected" {
                disconnected += 1;
            }
        }
    }

    if inspected == 0 {
        return DisplayInfo {
            connected_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "No readable DRM connector status files were found".to_string(),
                evidence: "drm_connectors_inspected=0".to_string(),
                note: "Could not establish physical display attachment from /sys/class/drm."
                    .to_string(),
            },
        };
    }

    if connected.is_empty() && disconnected > 0 {
        return DisplayInfo {
            connected_count: Some(0),
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unavailable,
                summary: "No connected physical display outputs detected (headless)".to_string(),
                evidence: format!(
                    "connected=0, disconnected={disconnected}, inspected={inspected}"
                ),
                note: "Host appears headless; virtual display or dummy-plug capture behavior requires M1 verification."
                    .to_string(),
            },
        };
    }

    if connected.is_empty() {
        return DisplayInfo {
            connected_count: None,
            check: CapabilityCheck {
                id: "display.outputs".to_string(),
                category: "display".to_string(),
                status: SupportStatus::Unknown,
                summary: "DRM connectors reported neither connected nor disconnected state"
                    .to_string(),
                evidence: format!(
                    "connected=0, disconnected=0, inspected={inspected}"
                ),
                note: "Could not establish physical display attachment from /sys/class/drm connector statuses."
                    .to_string(),
            },
        };
    }

    DisplayInfo {
        connected_count: Some(connected.len()),
        check: CapabilityCheck {
            id: "display.outputs".to_string(),
            category: "display".to_string(),
            status: SupportStatus::Confirmed,
            summary: format!(
                "Detected {} connected display output(s)",
                connected.len()
            ),
            evidence: format!(
                "connected={} ({}), disconnected={disconnected}",
                connected.len(),
                connected.join(", ")
            ),
            note: "A connected monitor does not guarantee unattended capture when locked or headless; verify both states in M1."
                .to_string(),
        },
    }
}

fn inspect_gpu_and_render_nodes(inspector: &dyn SystemInspector) -> CapabilityCheck {
    let render_nodes: Vec<String> = inspector
        .list_dir("/dev/dri")
        .unwrap_or_default()
        .into_iter()
        .filter(|name| name.starts_with("renderD"))
        .collect();

    let lspci_gpus = detect_lspci_gpus(inspector);

    if !render_nodes.is_empty() {
        let gpu_detail = if lspci_gpus.is_empty() {
            "lspci=unavailable".to_string()
        } else {
            format!("gpus={}", lspci_gpus.join("; "))
        };
        return CapabilityCheck {
            id: "graphics.gpu_render_node".to_string(),
            category: "graphics".to_string(),
            status: SupportStatus::Confirmed,
            summary: format!("Detected {} DRM render node(s)", render_nodes.len()),
            evidence: format!("render_nodes={}, {gpu_detail}", render_nodes.join(", ")),
            note: "Render node presence indicates GPU access is exposed; hardware H.264 encode throughput requires M1 runtime verification."
                .to_string(),
        };
    }

    if !lspci_gpus.is_empty() {
        return CapabilityCheck {
            id: "graphics.gpu_render_node".to_string(),
            category: "graphics".to_string(),
            status: SupportStatus::Unknown,
            summary: "GPU detected via lspci, but no /dev/dri/renderD* node was found".to_string(),
            evidence: format!("render_nodes=none, gpus={}", lspci_gpus.join("; ")),
            note: "Verify GPU kernel driver and /dev/dri permissions before relying on hardware encoding in M1."
                .to_string(),
        };
    }

    if inspector.path_exists("/dev/dri") {
        CapabilityCheck {
            id: "graphics.gpu_render_node".to_string(),
            category: "graphics".to_string(),
            status: SupportStatus::Unavailable,
            summary: "No DRM render nodes or PCI display controllers detected".to_string(),
            evidence: "dri_dir=present, render_nodes=none, lspci=none".to_string(),
            note: "Host may lack hardware GPU acceleration; software fallback or driver setup would be needed."
                .to_string(),
        }
    } else {
        CapabilityCheck {
            id: "graphics.gpu_render_node".to_string(),
            category: "graphics".to_string(),
            status: SupportStatus::Unknown,
            summary: "Could not inspect /dev/dri or PCI display controllers".to_string(),
            evidence: "dri_dir=absent, lspci=unavailable".to_string(),
            note: "Install pciutils (`lspci`) or verify DRM device visibility on the target host."
                .to_string(),
        }
    }
}

fn detect_lspci_gpus(inspector: &dyn SystemInspector) -> Vec<String> {
    let CommandResult::Ok(output) = inspector.run_command("lspci", &[]) else {
        return Vec::new();
    };
    if !output.success {
        return Vec::new();
    }
    output
        .stdout
        .lines()
        .filter(|line| {
            line.contains("VGA compatible controller")
                || line.contains("3D controller")
                || line.contains("Display controller")
        })
        .map(|line| {
            // Strip PCI bus slot prefix (e.g. "00:02.0 ") for compact evidence.
            let compact = line
                .split_once(' ')
                .map_or(line.trim(), |(_, rest)| rest.trim());
            sanitize_text(compact)
        })
        .collect()
}

fn inspect_h264_encoders(inspector: &dyn SystemInspector) -> CapabilityCheck {
    let mut vaapi_inspected = false;
    let mut vaapi_h264_encode = false;
    let mut vaapi_profiles = Vec::new();
    let mut evidence_parts = Vec::new();

    match inspector.run_command("vainfo", &[]) {
        CommandResult::Ok(output) => {
            let combined = format!("{}\n{}", output.stdout, output.stderr);
            if output.success {
                vaapi_inspected = true;
                for line in combined.lines() {
                    let has_h264 = line.contains("VAProfileH264");
                    let has_enc = line.contains("VAEntrypointEncSlice")
                        || line.contains("VAEntrypointEncSliceLP");
                    if has_h264 && has_enc {
                        vaapi_h264_encode = true;
                        let profile = line
                            .split_whitespace()
                            .find(|tok| tok.starts_with("VAProfileH264"))
                            .unwrap_or("VAProfileH264")
                            .trim_end_matches(':');
                        if !vaapi_profiles.iter().any(|p| p == profile) {
                            vaapi_profiles.push(profile.to_string());
                        }
                    }
                }
                evidence_parts.push(format!(
                    "vainfo=ok(h264_encode={vaapi_h264_encode}, profiles={})",
                    if vaapi_profiles.is_empty() {
                        "none".to_string()
                    } else {
                        vaapi_profiles.join(",")
                    }
                ));
            } else {
                evidence_parts.push("vainfo=failed".to_string());
            }
        }
        CommandResult::NotFound => evidence_parts.push("vainfo=not_found".to_string()),
        CommandResult::Failed(_) => evidence_parts.push("vainfo=spawn_error".to_string()),
    }

    let mut nvenc_gpu_detected = false;
    match inspector.run_command("nvidia-smi", &["--query-gpu=name", "--format=csv,noheader"]) {
        CommandResult::Ok(output) if output.success => {
            let gpus: Vec<String> = output
                .stdout
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(sanitize_text)
                .collect();
            if !gpus.is_empty() {
                nvenc_gpu_detected = true;
                evidence_parts.push(format!("nvidia_smi=ok({})", gpus.join("; ")));
            } else {
                evidence_parts.push("nvidia_smi=empty".to_string());
            }
        }
        CommandResult::Ok(_) => evidence_parts.push("nvidia_smi=failed".to_string()),
        CommandResult::NotFound => evidence_parts.push("nvidia_smi=not_found".to_string()),
        CommandResult::Failed(_) => evidence_parts.push("nvidia_smi=spawn_error".to_string()),
    }

    let evidence = evidence_parts.join(", ");
    let caveat = "Detected encoder interface or GPU tool does not confirm live capture or H.264 encode latency; requires M1 runtime verification.";

    if vaapi_h264_encode {
        CapabilityCheck {
            id: "encoder.h264_hardware".to_string(),
            category: "encoder".to_string(),
            status: SupportStatus::Confirmed,
            summary: "VA-API H.264 hardware encode entrypoint advertised".to_string(),
            evidence,
            note: caveat.to_string(),
        }
    } else if nvenc_gpu_detected {
        CapabilityCheck {
            id: "encoder.h264_hardware".to_string(),
            category: "encoder".to_string(),
            status: SupportStatus::Unknown,
            summary: "NVIDIA GPU detected; NVENC H.264 support not directly verified in M0"
                .to_string(),
            evidence,
            note: caveat.to_string(),
        }
    } else if vaapi_inspected {
        CapabilityCheck {
            id: "encoder.h264_hardware".to_string(),
            category: "encoder".to_string(),
            status: SupportStatus::Unavailable,
            summary: "VA-API reported no H.264 encode entrypoints and no NVIDIA GPU was detected"
                .to_string(),
            evidence,
            note: "Hardware H.264 encode appears unavailable through checked interfaces; verify VA-API drivers or software H.264 fallback in M1."
                .to_string(),
        }
    } else {
        CapabilityCheck {
            id: "encoder.h264_hardware".to_string(),
            category: "encoder".to_string(),
            status: SupportStatus::Unknown,
            summary:
                "Could not verify hardware H.264 encoder interfaces (vainfo/nvidia-smi unavailable)"
                    .to_string(),
            evidence,
            note:
                "Install `vainfo` (libva-utils) or verify GPU drivers on the Ubuntu host before M1."
                    .to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct CapturePrereqInfo {
    pipewire_present: bool,
    portal_present: bool,
    grd_present: bool,
    check: CapabilityCheck,
}

fn inspect_capture_prerequisites(
    inspector: &dyn SystemInspector,
    session: &LinuxSessionInfo,
) -> CapturePrereqInfo {
    let pipewire_present = binary_available(inspector, "pipewire", &["/usr/bin/pipewire"]);
    let portal_present = binary_available(
        inspector,
        "xdg-desktop-portal",
        &[
            "/usr/libexec/xdg-desktop-portal",
            "/usr/lib/xdg-desktop-portal/xdg-desktop-portal",
        ],
    );
    let grd_present = binary_available(
        inspector,
        "grdctl",
        &[
            "/usr/bin/grdctl",
            "/usr/libexec/gnome-remote-desktop-daemon",
        ],
    );

    let (status, summary) = if session.session_type == "wayland" {
        if pipewire_present && portal_present {
            (
                SupportStatus::Unknown,
                "Wayland capture binaries (PipeWire and xdg-desktop-portal) are present on disk (runtime support unverified)"
                    .to_string(),
            )
        } else {
            (
                SupportStatus::Unavailable,
                "Wayland session detected, but PipeWire or xdg-desktop-portal is missing"
                    .to_string(),
            )
        }
    } else if session.session_type == "x11" {
        (
            SupportStatus::Unknown,
            "X11 session detected; X11 capture path and portal prerequisites require M1 evaluation"
                .to_string(),
        )
    } else if pipewire_present || portal_present || grd_present {
        (
            SupportStatus::Unknown,
            "Capture prerequisites are present on disk, but no active graphical session was confirmed"
                .to_string(),
        )
    } else {
        (
            SupportStatus::Unknown,
            "Could not confirm Linux capture prerequisites".to_string(),
        )
    };

    let check = CapabilityCheck {
        id: "capture.portal_prerequisites".to_string(),
        category: "capture".to_string(),
        status,
        summary,
        evidence: format!(
            "session_type={}, pipewire={pipewire_present}, xdg_desktop_portal={portal_present}, gnome_remote_desktop={grd_present}",
            session.session_type
        ),
        note: "Installed portal/PipeWire binaries do not confirm live capture, unattended consent persistence, or locked-screen capture; requires M1 runtime verification."
            .to_string(),
    };

    CapturePrereqInfo {
        pipewire_present,
        portal_present,
        grd_present,
        check,
    }
}

fn inspect_input_prerequisites(
    inspector: &dyn SystemInspector,
    session: &LinuxSessionInfo,
) -> CapabilityCheck {
    let portal_present = binary_available(
        inspector,
        "xdg-desktop-portal",
        &[
            "/usr/libexec/xdg-desktop-portal",
            "/usr/lib/xdg-desktop-portal/xdg-desktop-portal",
        ],
    );
    let grd_present = binary_available(
        inspector,
        "grdctl",
        &[
            "/usr/bin/grdctl",
            "/usr/libexec/gnome-remote-desktop-daemon",
        ],
    );
    let uinput_exists = inspector.path_exists("/dev/uinput");

    let (status, summary) = if portal_present || grd_present {
        (
            SupportStatus::Unknown,
            "Remote desktop/portal components exist; live input injection permissions require M1 verification"
                .to_string(),
        )
    } else if uinput_exists {
        (
            SupportStatus::Unknown,
            "/dev/uinput exists, but Wayland RemoteDesktop portal components were not detected"
                .to_string(),
        )
    } else {
        (
            SupportStatus::Unavailable,
            "No RemoteDesktop portal, gnome-remote-desktop, or /dev/uinput device was detected"
                .to_string(),
        )
    };

    CapabilityCheck {
        id: "input.remote_control_prerequisites".to_string(),
        category: "input".to_string(),
        status,
        summary,
        evidence: format!(
            "session_type={}, xdg_desktop_portal={portal_present}, gnome_remote_desktop={grd_present}, dev_uinput={uinput_exists}",
            session.session_type
        ),
        note: "On Wayland, synthetic mouse/keyboard injection generally requires RemoteDesktop portal approval or compositor-supported daemon permissions; test in M1."
            .to_string(),
    }
}

fn binary_available(inspector: &dyn SystemInspector, name: &str, known_paths: &[&str]) -> bool {
    if known_paths.iter().any(|path| inspector.path_exists(path)) {
        return true;
    }
    matches!(
        inspector.run_command("which", &[name]),
        CommandResult::Ok(ref output) if output.success && !output.stdout.trim().is_empty()
    )
}

fn build_linux_session_matrix(
    session: &LinuxSessionInfo,
    displays: &DisplayInfo,
    capture_prereq: &CapturePrereqInfo,
    input_prereq_status: SupportStatus,
) -> Vec<SessionStateAssessment> {
    let wayland_capture_missing = session.session_type == "wayland"
        && !(capture_prereq.pipewire_present && capture_prereq.portal_present);

    let active_capture = if wayland_capture_missing {
        SupportStatus::Unavailable
    } else {
        SupportStatus::Unknown
    };
    let active_input = if input_prereq_status == SupportStatus::Unavailable {
        SupportStatus::Unavailable
    } else {
        SupportStatus::Unknown
    };

    let active_basis = if session.active_graphical {
        AssessmentBasis::Observed
    } else {
        AssessmentBasis::Hypothesis
    };

    let active_notes = if session.active_graphical {
        format!(
            "Observed active {} session ({}); PipeWire={} portal={} grd={}. Live ScreenCast/RemoteDesktop capture, input, and restore-token persistence remain untested until M1.",
            session.session_type,
            session.desktop_env,
            capture_prereq.pipewire_present,
            capture_prereq.portal_present,
            capture_prereq.grd_present
        )
    } else {
        "Active graphical desktop was not observed during this probe run; capture, input, and portal confirmation persistence require M1 testing on the Ubuntu host."
            .to_string()
    };

    let locked_basis = if session.locked_observed {
        AssessmentBasis::Observed
    } else {
        AssessmentBasis::Hypothesis
    };
    let locked_notes = if session.locked_observed {
        "Observed locked session (`LockedHint=yes`); Wayland/portal capture and unlock input while locked require M1 runtime verification."
            .to_string()
    } else {
        "Wayland compositors and xdg-desktop-portal typically restrict or pause capture and input on a locked screen; test unattended unlock behavior in M1."
            .to_string()
    };

    let no_user_notes = if session.no_user_session_observed {
        "Observed 0 signed-in graphical user sessions via loginctl; user-level desktop portals are unavailable until login, while system-level GDM remote login requires M1 testing."
            .to_string()
    } else {
        "User-level PipeWire/portal sessions are unavailable when no user is signed in, while system-level greeter or GDM remote login requires M1 testing."
            .to_string()
    };

    let headless_observed = displays.connected_count == Some(0);
    let headless_basis = if headless_observed {
        AssessmentBasis::Observed
    } else {
        AssessmentBasis::Hypothesis
    };
    let headless_capture = if wayland_capture_missing {
        SupportStatus::Unavailable
    } else {
        SupportStatus::Unknown
    };
    let headless_notes = if headless_observed {
        "Observed 0 connected DRM displays; virtual output or dummy-plug capture and input behavior require M1 runtime verification."
            .to_string()
    } else {
        "Operation without an attached physical monitor has not been exercised; verify virtual display / headless compositor capture in M1."
            .to_string()
    };

    vec![
        SessionStateAssessment {
            state: HostSessionState::ActiveDesktop,
            capture: active_capture,
            input: active_input,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: active_basis,
            pending_milestone: "M1".to_string(),
            notes: active_notes,
        },
        SessionStateAssessment {
            state: HostSessionState::LockedScreen,
            capture: SupportStatus::Unknown,
            input: SupportStatus::Unknown,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: locked_basis,
            pending_milestone: "M1".to_string(),
            notes: locked_notes,
        },
        SessionStateAssessment {
            state: HostSessionState::NoSignedInUser,
            capture: SupportStatus::Unknown,
            input: SupportStatus::Unknown,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "M1".to_string(),
            notes: no_user_notes,
        },
        SessionStateAssessment {
            state: HostSessionState::PostRebootPreLogin,
            capture: SupportStatus::Unknown,
            input: SupportStatus::Unknown,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: AssessmentBasis::Hypothesis,
            pending_milestone: "M1".to_string(),
            notes: "After reboot before interactive desktop login, user-session portals are unavailable while system-level GDM remote login, autologin, and disk-encryption barriers require M1 testing."
                .to_string(),
        },
        SessionStateAssessment {
            state: HostSessionState::HeadlessNoMonitor,
            capture: headless_capture,
            input: SupportStatus::Unknown,
            local_confirmation_required: ConfirmationStatus::Unknown,
            basis: headless_basis,
            pending_milestone: "M1".to_string(),
            notes: headless_notes,
        },
    ]
}
