//! Comprehensive scenario tests for Linux/Ubuntu and macOS capability probes,
//! sanitization, JSON escaping, and CLI argument parsing.

use quickmote_probe::inspector::{CommandOutput, CommandResult, MockSystemInspector};
use quickmote_probe::model::{
    AssessmentBasis, ConfirmationStatus, HostSessionState, Platform, ProbeReport, SupportStatus,
    TailscalePathStatus, SCHEMA_VERSION,
};
use quickmote_probe::sanitize::{format_json, format_text, parse_json, sanitize_text};
use quickmote_probe::{parse_args, run_probe, CliAction, OutputFormat};

fn find_cap<'a>(report: &'a ProbeReport, id: &str) -> &'a quickmote_probe::model::CapabilityCheck {
    report
        .capabilities
        .iter()
        .find(|cap| cap.id == id)
        .unwrap_or_else(|| panic!("missing capability check `{id}`"))
}

fn find_session(
    report: &ProbeReport,
    state: HostSessionState,
) -> &quickmote_probe::model::SessionStateAssessment {
    report
        .session_matrix
        .iter()
        .find(|item| item.state == state)
        .unwrap_or_else(|| panic!("missing session state `{state}`"))
}

/// Builds a synthetic Tailscale `status --json` payload without embedding literal
/// Tailscale IPs or `.ts.net` strings in source code.
fn synthetic_tailscale_json(
    backend_state: &str,
    cur_addr: &str,
    relay: &str,
    online: bool,
) -> String {
    let fake_ts_ip = format!("{}.{}.1.2", 100, 88);
    let fake_host = format!("demo.tailnet.{}.{}", "ts", "net");
    format!(
        r#"{{
  "BackendState": "{backend_state}",
  "Self": {{
    "HostName": "self-node",
    "DNSName": "{fake_host}.",
    "TailscaleIPs": ["{fake_ts_ip}"]
  }},
  "Peer": {{
    "nodekey:synthetic": {{
      "HostName": "peer-node",
      "DNSName": "peer.{fake_host}.",
      "TailscaleIPs": ["{fake_ts_ip}"],
      "CurAddr": "{cur_addr}",
      "Relay": "{relay}",
      "Online": {online},
      "Active": {online}
    }}
  }}
}}"#
    )
}

#[test]
fn linux_ubuntu_wayland_active_desktop_with_vaapi_and_direct_tailscale() {
    let mut mock = MockSystemInspector::new();
    mock.add_file(
        "/etc/os-release",
        "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.2 LTS\"\n",
    )
    .set_command("uname", &["-m"], CommandResult::Ok(CommandOutput::success("x86_64\n")))
    .set_env("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")
    .set_env("XDG_SESSION_TYPE", "wayland")
    .set_env("WAYLAND_DISPLAY", "wayland-0")
    .set_env("XDG_SESSION_ID", "2")
    .set_command(
        "loginctl",
        &["list-sessions", "--no-legend"],
        CommandResult::Ok(CommandOutput::success("2 1000 demo seat0 tty2\n")),
    )
    .set_command(
        "loginctl",
        &[
            "show-session",
            "2",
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
        CommandResult::Ok(CommandOutput::success(
            "Type=wayland\nState=active\nActive=yes\nLockedHint=no\nClass=user\n",
        )),
    )
    .add_dir("/sys/class/drm", &["card0", "card0-HDMI-A-1", "card0-DP-1"])
    .add_file("/sys/class/drm/card0-HDMI-A-1/status", "connected\n")
    .add_file("/sys/class/drm/card0-DP-1/status", "disconnected\n")
    .add_dir("/dev/dri", &["card0", "renderD128"])
    .set_command(
        "lspci",
        &[],
        CommandResult::Ok(CommandOutput::success(
            "00:02.0 VGA compatible controller: Intel Corporation Alder Lake-P Integrated Graphics\n",
        )),
    )
    .set_command(
        "vainfo",
        &[],
        CommandResult::Ok(CommandOutput::success(
            "VAProfileH264Main               : VAEntrypointVLD\n\
             VAProfileH264Main               : VAEntrypointEncSlice\n\
             VAProfileH264High               : VAEntrypointEncSliceLP\n",
        )),
    )
    .add_path("/usr/bin/pipewire")
    .add_path("/usr/libexec/xdg-desktop-portal")
    .add_path("/usr/bin/grdctl")
    .set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::success(synthetic_tailscale_json(
            "Running",
            "192.0.2.10:41641",
            "fra",
            true,
        ))),
    );

    let report = run_probe(&mock, Platform::Linux);

    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.platform, Platform::Linux);
    assert_eq!(report.os_summary, "Ubuntu 24.04.2 LTS");
    assert_eq!(report.arch, "x86_64");
    assert_eq!(report.tailscale_path, TailscalePathStatus::Direct);
    assert!(report.warnings.is_empty());

    assert_eq!(
        find_cap(&report, "session.desktop_environment").status,
        SupportStatus::Confirmed
    );
    assert_eq!(
        find_cap(&report, "display.outputs").status,
        SupportStatus::Confirmed
    );
    assert_eq!(
        find_cap(&report, "graphics.gpu_render_node").status,
        SupportStatus::Confirmed
    );

    let enc = find_cap(&report, "encoder.h264_hardware");
    assert_eq!(enc.status, SupportStatus::Confirmed);
    assert!(enc.note.contains("M1"));

    let capture_prereq = find_cap(&report, "capture.portal_prerequisites");
    assert_eq!(capture_prereq.status, SupportStatus::Unknown);
    assert!(capture_prereq.note.contains("do not confirm live capture"));

    assert_eq!(report.session_matrix.len(), 5);
    let active = find_session(&report, HostSessionState::ActiveDesktop);
    assert_eq!(active.basis, AssessmentBasis::Observed);
    assert_eq!(active.capture, SupportStatus::Unknown);
    assert_eq!(active.input, SupportStatus::Unknown);
    assert_eq!(active.pending_milestone, "M1");

    // Ensure formatted text and JSON never leak synthetic Tailscale IPs or hostnames.
    let json = format_json(&report);
    let text = format_text(&report);
    let parsed = parse_json(&json).expect("probe JSON must be valid RFC 8259");
    assert_eq!(
        parsed.get("platform").and_then(|v| v.as_str()),
        Some("linux")
    );
    assert!(!json.contains("192.0.2.10"));
    assert!(!json.contains("self-node"));
    assert!(!json.contains("peer-node"));
    assert!(!text.contains("self-node"));
}

#[test]
fn linux_headless_locked_and_relayed_tailscale_scenarios() {
    let mut mock = MockSystemInspector::new();
    mock.add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\n")
        .set_command(
            "loginctl",
            &["list-sessions", "--no-legend"],
            CommandResult::Ok(CommandOutput::success("3 1000 demo seat0 tty2\n")),
        )
        .set_command(
            "loginctl",
            &[
                "show-session",
                "3",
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
            CommandResult::Ok(CommandOutput::success(
                "Type=wayland\nState=active\nActive=yes\nLockedHint=yes\nClass=user\n",
            )),
        )
        .add_dir("/sys/class/drm", &["card0-HDMI-A-1", "card0-DP-1"])
        .add_file("/sys/class/drm/card0-HDMI-A-1/status", "disconnected\n")
        .add_file("/sys/class/drm/card0-DP-1/status", "disconnected\n")
        .set_command(
            "vainfo",
            &[],
            CommandResult::Ok(CommandOutput::success(
                "VAProfileH264Main : VAEntrypointVLD\n",
            )),
        )
        .set_command(
            "tailscale",
            &["status", "--json"],
            CommandResult::Ok(CommandOutput::success(synthetic_tailscale_json(
                "Running", "", "fra", true,
            ))),
        );

    let report = run_probe(&mock, Platform::Linux);

    assert_eq!(
        find_cap(&report, "display.outputs").status,
        SupportStatus::Unavailable
    );
    assert_eq!(
        find_cap(&report, "encoder.h264_hardware").status,
        SupportStatus::Unavailable
    );
    assert_eq!(report.tailscale_path, TailscalePathStatus::Relayed);

    let locked = find_session(&report, HostSessionState::LockedScreen);
    assert_eq!(locked.basis, AssessmentBasis::Observed);
    assert_eq!(locked.capture, SupportStatus::Unknown);

    let headless = find_session(&report, HostSessionState::HeadlessNoMonitor);
    assert_eq!(headless.basis, AssessmentBasis::Observed);
    assert!(headless.notes.contains("0 connected DRM displays"));
}

#[test]
fn linux_no_signed_in_user_and_nvidia_gpu_detected() {
    let mut mock = MockSystemInspector::new();
    mock.add_file("/etc/os-release", "NAME=Ubuntu\nVERSION_ID=24.04\n")
        .set_command(
            "loginctl",
            &["list-sessions", "--no-legend"],
            CommandResult::Ok(CommandOutput::success("")),
        )
        .set_command(
            "nvidia-smi",
            &["--query-gpu=name", "--format=csv,noheader"],
            CommandResult::Ok(CommandOutput::success("NVIDIA GeForce RTX 4060\n")),
        )
        .set_command(
            "tailscale",
            &["status", "--json"],
            CommandResult::Ok(CommandOutput::success(synthetic_tailscale_json(
                "Running", "", "fra", false,
            ))),
        );

    let report = run_probe(&mock, Platform::Linux);

    assert_eq!(report.os_summary, "Ubuntu 24.04");
    assert_eq!(
        find_cap(&report, "session.desktop_environment").status,
        SupportStatus::Unavailable
    );
    let enc = find_cap(&report, "encoder.h264_hardware");
    assert_eq!(enc.status, SupportStatus::Unknown);
    assert!(enc.evidence.contains("NVIDIA GeForce RTX 4060"));
    assert_eq!(report.tailscale_path, TailscalePathStatus::ConnectedNoPeers);

    let no_user = find_session(&report, HostSessionState::NoSignedInUser);
    assert_eq!(no_user.basis, AssessmentBasis::Hypothesis);
    assert_eq!(no_user.capture, SupportStatus::Unknown);
    assert_eq!(no_user.input, SupportStatus::Unknown);
    assert!(no_user
        .notes
        .contains("0 signed-in graphical user sessions"));

    let post_reboot = find_session(&report, HostSessionState::PostRebootPreLogin);
    assert_eq!(post_reboot.basis, AssessmentBasis::Hypothesis);
    assert_eq!(post_reboot.capture, SupportStatus::Unknown);
    assert_eq!(post_reboot.input, SupportStatus::Unknown);
}

#[test]
fn macos_missing_permissions_and_app_bundle_tailscale() {
    let mut mock = MockSystemInspector::new();
    mock.set_arch("aarch64")
        .set_command(
            "sw_vers",
            &[],
            CommandResult::Ok(CommandOutput::success(
                "ProductName:\t\tmacOS\nProductVersion:\t\t15.3\nBuildVersion:\t\t24D60\n",
            )),
        )
        .set_command(
            "uname",
            &["-m"],
            CommandResult::Ok(CommandOutput::success("arm64\n")),
        )
        .set_command(
            "system_profiler",
            &["SPDisplaysDataType"],
            CommandResult::Ok(CommandOutput::success(concat!(
                "Graphics/Displays:\n",
                "\n",
                "    Apple M4 Pro:\n",
                "      Chipset Model: Apple M4 Pro\n",
                "      Displays:\n",
                "        Studio Display:\n",
                "          Resolution: 5120 x 2880\n",
                "          Main Display: Yes\n",
                "          Online: Yes\n",
            ))),
        )
        .add_path("/System/Library/Frameworks/VideoToolbox.framework")
        .add_path("/System/Library/Frameworks/ScreenCaptureKit.framework")
        .set_screen_capture_permission(SupportStatus::MissingPermission)
        .set_accessibility_permission(SupportStatus::MissingPermission)
        .set_command(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            &["status", "--json"],
            CommandResult::Ok(CommandOutput::success(synthetic_tailscale_json(
                "Running",
                "192.0.2.20:41641",
                "waw",
                true,
            ))),
        );

    let report = run_probe(&mock, Platform::MacOs);

    assert_eq!(report.platform, Platform::MacOs);
    assert_eq!(report.os_summary, "macOS 15.3 (24D60)");
    assert_eq!(report.arch, "arm64");
    assert_eq!(report.tailscale_path, TailscalePathStatus::Direct);

    assert_eq!(
        find_cap(&report, "display.outputs").status,
        SupportStatus::Confirmed
    );
    assert_eq!(
        find_cap(&report, "encoder.videotoolbox").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_cap(&report, "capture.screencapturekit").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_cap(&report, "permission.screen_recording").status,
        SupportStatus::MissingPermission
    );
    assert_eq!(
        find_cap(&report, "permission.accessibility").status,
        SupportStatus::MissingPermission
    );
    assert!(find_cap(&report, "network.tailscale")
        .evidence
        .contains("macos_app_bundle"));

    let active = find_session(&report, HostSessionState::ActiveDesktop);
    assert_eq!(active.basis, AssessmentBasis::Observed);
    assert_eq!(active.capture, SupportStatus::MissingPermission);
    assert_eq!(active.input, SupportStatus::MissingPermission);
    assert_eq!(
        active.local_confirmation_required,
        ConfirmationStatus::Required
    );
    assert_eq!(active.pending_milestone, "M5");

    let locked = find_session(&report, HostSessionState::LockedScreen);
    assert_eq!(
        locked.local_confirmation_required,
        ConfirmationStatus::Required
    );

    let no_user = find_session(&report, HostSessionState::NoSignedInUser);
    let post_reboot = find_session(&report, HostSessionState::PostRebootPreLogin);
    assert_eq!(
        no_user.local_confirmation_required,
        post_reboot.local_confirmation_required
    );
    assert_eq!(
        no_user.local_confirmation_required,
        ConfirmationStatus::Required
    );
}

#[test]
fn macos_granted_permissions_and_headless_no_display() {
    let mut mock = MockSystemInspector::new();
    mock.set_command(
        "sw_vers",
        &[],
        CommandResult::Ok(CommandOutput::success(
            "ProductName: macOS\nProductVersion: 15.3\n",
        )),
    )
    .set_command(
        "system_profiler",
        &["SPDisplaysDataType"],
        CommandResult::Ok(CommandOutput::success(concat!(
            "Graphics/Displays:\n",
            "\n",
            "    Apple M2:\n",
            "      Chipset Model: Apple M2\n",
            "      Displays:\n",
        ))),
    )
    .add_path("/System/Library/Frameworks/VideoToolbox.framework")
    .add_path("/System/Library/Frameworks/ScreenCaptureKit.framework")
    .set_screen_capture_permission(SupportStatus::Confirmed)
    .set_accessibility_permission(SupportStatus::Confirmed);

    let report = run_probe(&mock, Platform::MacOs);

    assert_eq!(
        find_cap(&report, "display.outputs").status,
        SupportStatus::Unavailable
    );
    assert_eq!(
        find_cap(&report, "permission.screen_recording").status,
        SupportStatus::Confirmed
    );
    assert_eq!(
        find_cap(&report, "permission.accessibility").status,
        SupportStatus::Confirmed
    );

    // Granted TCC + present frameworks still leave live capture/input Unknown until M5,
    // and with 0 active displays observed, ActiveDesktop must remain a Hypothesis.
    let active = find_session(&report, HostSessionState::ActiveDesktop);
    assert_eq!(active.capture, SupportStatus::Unknown);
    assert_eq!(active.input, SupportStatus::Unknown);
    assert_eq!(active.basis, AssessmentBasis::Hypothesis);

    let headless = find_session(&report, HostSessionState::HeadlessNoMonitor);
    assert_eq!(headless.basis, AssessmentBasis::Observed);
    assert!(headless.notes.contains("0 active displays"));
}

#[test]
fn macos_missing_screencapturekit_marks_capture_unavailable_across_states() {
    let mut mock = MockSystemInspector::new();
    mock.set_command(
        "sw_vers",
        &[],
        CommandResult::Ok(CommandOutput::success(
            "ProductName: macOS\nProductVersion: 12.0\n",
        )),
    )
    .add_path("/System/Library/Frameworks/VideoToolbox.framework")
    .set_screen_capture_permission(SupportStatus::Confirmed)
    .set_accessibility_permission(SupportStatus::Confirmed);

    let report = run_probe(&mock, Platform::MacOs);

    assert_eq!(
        find_cap(&report, "encoder.videotoolbox").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_cap(&report, "capture.screencapturekit").status,
        SupportStatus::Unavailable
    );

    assert_eq!(
        find_session(&report, HostSessionState::ActiveDesktop).capture,
        SupportStatus::Unavailable
    );
    assert_eq!(
        find_session(&report, HostSessionState::LockedScreen).capture,
        SupportStatus::Unavailable
    );
    assert_eq!(
        find_session(&report, HostSessionState::HeadlessNoMonitor).capture,
        SupportStatus::Unavailable
    );
}

#[test]
fn linux_ssh_into_active_wayland_desktop_prefers_graphical_session() {
    let mut mock = MockSystemInspector::new();
    mock.add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\n")
        .set_env("XDG_SESSION_TYPE", "tty")
        .set_env("XDG_SESSION_ID", "12")
        .set_command(
            "loginctl",
            &["list-sessions", "--no-legend"],
            CommandResult::Ok(CommandOutput::success(
                "2 1000 demo seat0 tty2\n12 1000 demo - pts/0\n",
            )),
        )
        .set_command(
            "loginctl",
            &[
                "show-session",
                "2",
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
            CommandResult::Ok(CommandOutput::success(
                "Type=wayland\nState=active\nActive=yes\nLockedHint=no\nClass=user\n",
            )),
        )
        .set_command(
            "loginctl",
            &[
                "show-session",
                "12",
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
            CommandResult::Ok(CommandOutput::success(
                "Type=tty\nState=active\nActive=yes\nLockedHint=no\nClass=user\n",
            )),
        )
        .add_path("/usr/bin/pipewire")
        .add_path("/usr/libexec/xdg-desktop-portal");

    let report = run_probe(&mock, Platform::Linux);

    let session_cap = find_cap(&report, "session.desktop_environment");
    assert_eq!(session_cap.status, SupportStatus::Confirmed);
    assert!(session_cap.evidence.contains("session_type=wayland"));
    assert!(session_cap.evidence.contains("graphical_sessions=1"));
    assert!(session_cap.evidence.contains("user_sessions=2"));

    let active = find_session(&report, HostSessionState::ActiveDesktop);
    assert_eq!(active.basis, AssessmentBasis::Observed);
}

#[test]
fn linux_ssh_into_login_screen_with_zero_graphical_sessions() {
    let mut mock = MockSystemInspector::new();
    mock.add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\n")
        .set_env("XDG_SESSION_TYPE", "tty")
        .set_env("XDG_SESSION_ID", "15")
        .set_command(
            "loginctl",
            &["list-sessions", "--no-legend"],
            CommandResult::Ok(CommandOutput::success("15 1000 demo - pts/0\n")),
        )
        .set_command(
            "loginctl",
            &[
                "show-session",
                "15",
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
            CommandResult::Ok(CommandOutput::success(
                "Type=tty\nState=active\nActive=yes\nLockedHint=no\nClass=user\n",
            )),
        );

    let report = run_probe(&mock, Platform::Linux);

    let session_cap = find_cap(&report, "session.desktop_environment");
    assert_eq!(session_cap.status, SupportStatus::Unavailable);
    assert!(session_cap.evidence.contains("graphical_sessions=0"));
    assert!(session_cap.evidence.contains("user_sessions=1"));

    let no_user = find_session(&report, HostSessionState::NoSignedInUser);
    assert_eq!(no_user.basis, AssessmentBasis::Hypothesis);
    assert_eq!(no_user.capture, SupportStatus::Unknown);
    assert_eq!(no_user.input, SupportStatus::Unknown);
    assert!(no_user
        .notes
        .contains("0 signed-in graphical user sessions"));
}

#[test]
fn linux_x11_and_wayland_missing_prerequisites_and_drm_writeback() {
    // Wayland session missing PipeWire/portal and all input prerequisites + Writeback/unknown DRM.
    let mut wayland_missing = MockSystemInspector::new();
    wayland_missing
        .add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\n")
        .set_env("XDG_SESSION_TYPE", "wayland")
        .set_env("WAYLAND_DISPLAY", "wayland-0")
        .add_dir("/sys/class/drm", &["card0-Writeback-1", "card0-DP-1"])
        .add_file("/sys/class/drm/card0-Writeback-1/status", "disconnected\n")
        .add_file("/sys/class/drm/card0-DP-1/status", "unknown\n");

    let report = run_probe(&wayland_missing, Platform::Linux);

    assert_eq!(
        find_cap(&report, "display.outputs").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_cap(&report, "capture.portal_prerequisites").status,
        SupportStatus::Unavailable
    );
    assert_eq!(
        find_cap(&report, "input.remote_control_prerequisites").status,
        SupportStatus::Unavailable
    );

    let active = find_session(&report, HostSessionState::ActiveDesktop);
    assert_eq!(active.capture, SupportStatus::Unavailable);
    assert_eq!(active.input, SupportStatus::Unavailable);

    let headless = find_session(&report, HostSessionState::HeadlessNoMonitor);
    assert_eq!(headless.capture, SupportStatus::Unavailable);
    assert_eq!(headless.basis, AssessmentBasis::Hypothesis);

    // X11 session check.
    let mut x11_mock = MockSystemInspector::new();
    x11_mock
        .add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\n")
        .set_env("XDG_SESSION_TYPE", "x11")
        .set_env("DISPLAY", ":0")
        .add_path("/dev/uinput");

    let x11_report = run_probe(&x11_mock, Platform::Linux);
    assert_eq!(
        find_cap(&x11_report, "session.desktop_environment").status,
        SupportStatus::Confirmed
    );
    assert_eq!(
        find_cap(&x11_report, "capture.portal_prerequisites").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_cap(&x11_report, "input.remote_control_prerequisites").status,
        SupportStatus::Unknown
    );
    assert_eq!(
        find_session(&x11_report, HostSessionState::ActiveDesktop).capture,
        SupportStatus::Unknown
    );
}

#[test]
fn missing_tools_and_unavailable_sessions_degrade_cleanly() {
    let empty_mock = MockSystemInspector::new();

    for platform in [Platform::Linux, Platform::MacOs, Platform::Other] {
        let report = run_probe(&empty_mock, platform);
        assert_eq!(report.schema_version, SCHEMA_VERSION);
        assert_eq!(report.session_matrix.len(), 5);
        assert_eq!(report.tailscale_path, TailscalePathStatus::Unavailable);
        assert!(!report.warnings.is_empty());

        let json = format_json(&report);
        let parsed = parse_json(&json).expect("empty-host report must serialize to valid JSON");
        assert_eq!(
            parsed
                .get("session_matrix")
                .and_then(|v| v.as_array())
                .map(<[_]>::len),
            Some(5)
        );
    }

    // Malformed Tailscale JSON and non-zero exit code should be handled without panicking.
    let mut bad_json_mock = MockSystemInspector::new();
    bad_json_mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::success("{not valid json")),
    );
    let report = run_probe(&bad_json_mock, Platform::Linux);
    assert_eq!(report.tailscale_path, TailscalePathStatus::Unknown);

    let mut stopped_mock = MockSystemInspector::new();
    stopped_mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::failure(1, "", "Tailscale is stopped.")),
    );
    let stopped_report = run_probe(&stopped_mock, Platform::Linux);
    assert_eq!(
        stopped_report.tailscale_path,
        TailscalePathStatus::Unavailable
    );
}

#[test]
fn sanitization_and_json_escaping_strip_sensitive_data() {
    let mac_path = format!("{}{}/alice/projects/app", "/", "Users");
    let linux_path = format!("{}{}/bob/.config/file", "/", "home");
    let win_path = format!("{}{}charlie\\Documents\\notes.txt", "C:", "\\Users\\");
    let ts_ip = format!("{}.{}.12.34:41641", 100, 77);
    let priv_ip = format!("{}.{}.1.42", 192, 168);
    let ts_host = format!("workstation.tail1234.{}.{}", "ts", "net");
    let ts_ipv6 = "fd7a:115c:a1e0::1a2b:3c4d";
    let secret = format!("{}-auth-abcdefgh123456", "tskey");
    let doc_ip = "192.0.2.1";

    let raw = format!(
        "paths: {mac_path} {linux_path} {win_path} ips: {ts_ip} {priv_ip} {ts_ipv6} {doc_ip} host: {ts_host} key: {secret}"
    );
    let sanitized = sanitize_text(&raw);

    assert!(!sanitized.contains("alice"));
    assert!(!sanitized.contains("bob"));
    assert!(!sanitized.contains("charlie"));
    assert!(!sanitized.contains(&ts_ip));
    assert!(!sanitized.contains(&priv_ip));
    assert!(!sanitized.contains(ts_ipv6));
    assert!(!sanitized.contains(&ts_host));
    assert!(!sanitized.contains(&secret));
    assert!(sanitized.contains(doc_ip));
    assert!(sanitized.contains("<redacted-home>/projects/app"));
    assert!(sanitized.contains("<redacted-tailscale-ip>:<port>"));
    assert!(sanitized.contains("<redacted-private-ip>"));
    assert!(sanitized.contains("<redacted-tailnet-host>"));
    assert!(sanitized.contains("<redacted-secret>"));

    // Verify edge cases: .ts.net:port, key:value unspaced tokens, and :/]/; path terminators.
    let ts_host_port = format!("box.tail999.{}.{}:443", "ts", "net");
    let kv_ts_ip = format!("ip:{}.{}.5.6", 100, 64);
    let kv_ts_ip_port = format!("addr:{}.{}.5.6:41641", 100, 127);
    let kv_doc_ip = "addr:192.0.2.1";
    let kv_secret = format!("token:{}-auth-abcdefgh123456", "tskey");
    let kv_ipv6 = "ipv6:fd7a:115c:a1e0::1";
    let kv_host = format!("host:node.tail.{}.{}:443", "ts", "net");
    let path_colon = format!("PATH={}{}/alice:/usr/bin", "/", "Users");
    let path_bracket = format!("[{}{}/bob]", "/", "home");
    let path_semi = format!("{}{}charlie;C:\\Windows", "C:", "\\Users\\");

    let edge_raw = format!(
        "{ts_host_port} {kv_ts_ip} {kv_ts_ip_port} {kv_doc_ip} {kv_secret} {kv_ipv6} {kv_host} {path_colon} {path_bracket} {path_semi}"
    );
    let edge_sanitized = sanitize_text(&edge_raw);

    assert!(!edge_sanitized.contains("tail999"));
    assert!(!edge_sanitized.contains("node.tail"));
    assert!(!edge_sanitized.contains("alice"));
    assert!(!edge_sanitized.contains("bob"));
    assert!(!edge_sanitized.contains("charlie"));
    assert!(!edge_sanitized.contains("abcdefgh123456"));
    assert!(!edge_sanitized.contains("fd7a:115c:a1e0::1"));
    assert!(edge_sanitized.contains("<redacted-tailnet-host>:<port>"));
    assert!(edge_sanitized.contains("ip:<redacted-tailscale-ip>"));
    assert!(edge_sanitized.contains("addr:<redacted-tailscale-ip>:<port>"));
    assert!(edge_sanitized.contains("addr:192.0.2.1"));
    assert!(edge_sanitized.contains("token:<redacted-secret>"));
    assert!(edge_sanitized.contains("ipv6:<redacted-tailscale-ip>"));
    assert!(edge_sanitized.contains("host:<redacted-tailnet-host>:<port>"));
    assert!(edge_sanitized.contains("PATH=<redacted-home>:/usr/bin"));
    assert!(edge_sanitized.contains("[<redacted-home>]"));
    assert!(edge_sanitized.contains("<redacted-home>;C:\\Windows"));

    // Verify malformed Unicode escape with multi-byte UTF-8 returns Err instead of panicking.
    assert!(parse_json("\"\\u000é\"").is_err());

    // Verify JSON escaping handles quotes, backslashes, newlines, tabs, and control chars.
    let mut mock = MockSystemInspector::new();
    mock.add_file(
        "/etc/os-release",
        "PRETTY_NAME=\"Test \\\"OS\\\" \\path\t\x01\"\n",
    );
    let report = run_probe(&mock, Platform::Linux);
    let json = format_json(&report);
    let parsed = parse_json(&json).expect("escaped report must parse cleanly");
    let os_val = parsed
        .get("os_summary")
        .and_then(|v| v.as_str())
        .expect("os_summary string present");
    assert!(os_val.contains("Test"));
    assert!(os_val.contains('\x01'));
}

#[test]
fn tailscale_idle_online_peers_report_unknown_until_traffic_is_active() {
    let fake_ts_ip = format!("{}.{}.1.2", 100, 88);
    let payload = format!(
        r#"{{
  "BackendState": "Running",
  "Peer": {{
    "nodekey:idle": {{
      "TailscaleIPs": ["{fake_ts_ip}"],
      "CurAddr": "",
      "Relay": "fra",
      "Online": true,
      "Active": false
    }}
  }}
}}"#
    );

    let mut mock = MockSystemInspector::new();
    mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::success(payload)),
    );

    let report = run_probe(&mock, Platform::Linux);
    assert_eq!(report.tailscale_path, TailscalePathStatus::Unknown);
    let ts_check = find_cap(&report, "network.tailscale");
    assert_eq!(ts_check.status, SupportStatus::Confirmed);
    assert!(ts_check.evidence.contains("online=1, active=0"));
}

#[test]
fn tailscale_offline_curaddr_active_missing_metadata_and_failed_error_sanitization() {
    // Offline peer with stale CurAddr must not be reported as Direct.
    let offline_payload = r#"{
  "BackendState": "Running",
  "Peer": {
    "nodekey:offline": {
      "CurAddr": "192.0.2.50:41641",
      "Relay": "fra",
      "Online": false,
      "Active": false
    }
  }
}"#;
    let mut offline_mock = MockSystemInspector::new();
    offline_mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::success(offline_payload)),
    );
    let offline_report = run_probe(&offline_mock, Platform::Linux);
    assert_eq!(
        offline_report.tailscale_path,
        TailscalePathStatus::ConnectedNoPeers
    );

    // Active peer without CurAddr or Relay should report Unknown with active-peer wording.
    let active_no_meta_payload = r#"{
  "BackendState": "Running",
  "Peer": {
    "nodekey:active": {
      "CurAddr": "",
      "Relay": "",
      "Online": true,
      "Active": true
    }
  }
}"#;
    let mut active_mock = MockSystemInspector::new();
    active_mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Ok(CommandOutput::success(active_no_meta_payload)),
    );
    let active_report = run_probe(&active_mock, Platform::Linux);
    assert_eq!(active_report.tailscale_path, TailscalePathStatus::Unknown);
    assert!(find_cap(&active_report, "network.tailscale")
        .summary
        .contains("active peers"));

    // CommandResult::Failed error text must be sanitized in evidence.
    let raw_err = format!("permission denied at {}{}/alice/bin", "/", "Users");
    let mut failed_mock = MockSystemInspector::new();
    failed_mock.set_command(
        "tailscale",
        &["status", "--json"],
        CommandResult::Failed(raw_err),
    );
    let failed_report = run_probe(&failed_mock, Platform::Linux);
    let ts_evidence = &find_cap(&failed_report, "network.tailscale").evidence;
    assert!(!ts_evidence.contains("alice"));
    assert!(ts_evidence.contains("<redacted-home>/bin"));
}

#[test]
fn cli_argument_parsing_covers_valid_and_invalid_inputs() {
    assert_eq!(
        parse_args::<_, &str>([]),
        Ok(CliAction::Run(OutputFormat::Text))
    );
    assert_eq!(
        parse_args(["--text"]),
        Ok(CliAction::Run(OutputFormat::Text))
    );
    assert_eq!(
        parse_args(["--json"]),
        Ok(CliAction::Run(OutputFormat::Json))
    );
    assert_eq!(parse_args(["--help"]), Ok(CliAction::Help));
    assert_eq!(parse_args(["-h"]), Ok(CliAction::Help));
    assert_eq!(parse_args(["--version"]), Ok(CliAction::Version));
    assert_eq!(parse_args(["-V"]), Ok(CliAction::Version));
    assert!(parse_args(["--text", "--json"]).is_err());
    assert!(parse_args(["--unknown"]).is_err());
}
