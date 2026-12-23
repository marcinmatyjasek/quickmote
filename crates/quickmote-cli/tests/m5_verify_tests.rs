use quickmote_capture::{ExperimentStatus, M5ScenarioId};
use quickmote_cli::{
    format_m5_verify_report, parse_mac_capture_probe_json, render_m5_verify_json,
    render_m5_verify_text, run_m5_input_translation_checks, run_verify_macos, OutputFormat,
    VerifyMacOsConfig,
};
use quickmote_probe::sanitize::parse_json;

#[test]
fn parse_mac_capture_probe_json_extracts_active_host_and_rejects_malformed() {
    let raw = r#"{
        "screen_recording_granted": true,
        "accessibility_trusted": true,
        "screen_locked": false,
        "filevault_enabled": true,
        "wake_on_network": true,
        "displays": [
            {"display_id": 3, "width": 5120, "height": 1440, "scale_factor": 1.0}
        ],
        "live_capture_ok": true,
        "frames_captured": 3,
        "non_zero_frames": 3,
        "capture_p50_ms": 1.74,
        "first_frame_ms": 125.03,
        "reconnect_without_picker_ok": true,
        "error": null
    }"#;

    let snap = parse_mac_capture_probe_json(raw, "macos-aarch64").expect("valid probe JSON");
    assert_eq!(snap.platform, "macos-aarch64");
    assert!(snap.screen_recording_granted);
    assert!(snap.accessibility_trusted);
    assert_eq!(snap.screen_locked, Some(false));
    assert_eq!(snap.filevault_enabled, Some(true));
    assert_eq!(snap.wake_on_network, Some(true));
    assert_eq!(snap.display_count, 1);
    assert_eq!(snap.primary_width, 5120);
    assert_eq!(snap.primary_height, 1440);
    assert!(snap.live_capture_ok);
    assert_eq!(snap.frames_captured, 3);
    assert_eq!(snap.non_zero_frames, 3);
    assert!(snap.reconnect_without_picker_ok);
    assert!(snap.capture_error.is_none());

    assert!(parse_mac_capture_probe_json("not json", "macos-aarch64").is_err());
    assert!(parse_mac_capture_probe_json("{}", "macos-aarch64").is_err());
}

#[test]
fn m5_input_translation_checks_pass_linux_to_mac_shortcuts_polish_and_drag_planning() {
    let checks = run_m5_input_translation_checks();
    assert!(checks.evdev_mac_roundtrip_verified);
    assert!(checks.linux_ctrl_to_mac_cmd_verified);
    assert!(checks.terminal_ctrl_preserved_verified);
    assert!(checks.polish_diacritics_utf16_verified);
    assert!(checks.drag_and_release_all_verified);
    assert!(checks.all_passed());
}

#[tokio::test]
async fn run_verify_macos_produces_sanitized_json_and_five_state_matrix() {
    let cfg = VerifyMacOsConfig {
        width: 640,
        height: 360,
        fps: 60,
        frames: 5,
        clicks: 3,
        bitrate_kbps: 4000,
        pace_realtime: false,
        capture_bin: None,
        output_format: OutputFormat::Json,
    };

    let report = run_verify_macos(&cfg)
        .await
        .expect("verify-macos should complete without fatal error");

    assert_eq!(report.mode, "verify-macos");
    assert!(report.linux_to_mac_input_checks.all_passed());
    assert!(report.matrix.all_scenarios_present());
    assert_eq!(report.matrix.scenarios.len(), M5ScenarioId::all().len());

    if cfg!(target_os = "macos") && report.screen_recording_granted {
        let active = report
            .matrix
            .scenarios
            .iter()
            .find(|s| s.scenario == M5ScenarioId::ActiveDesktopWithMonitor)
            .expect("active scenario");
        assert_eq!(active.status, ExperimentStatus::Passed);
        let live = report
            .live_capture_encode
            .as_ref()
            .expect("live capture+encode metrics on macOS");
        assert!(live.frames_captured >= 1);
        assert!(live.frames_encoded >= 1);
        assert!(live.hardware_accelerated);
        let loopback = report
            .quic_loopback
            .as_ref()
            .expect("QUIC loopback metrics on macOS");
        assert_eq!(loopback.timeouts, 0);
        assert!(loopback.all_functional_checks_passed);
    }

    let json = render_m5_verify_json(&report);
    let parsed = parse_json(&json).expect("verify-macos JSON must be valid RFC 8259");
    assert_eq!(
        parsed.get("mode").and_then(|v| v.as_str()),
        Some("verify-macos")
    );
    assert!(parsed.get("matrix").is_some());
    assert!(parsed.get("confirmed_limitations").is_some());
    assert!(parsed.get("unverified_items").is_some());

    let text = render_m5_verify_text(&report);
    assert!(text.contains("Quickmote M5 macOS Host Verification Report"));
    assert!(text.contains("active-desktop-with-monitor"));
    assert!(text.contains("post-reboot-and-filevault"));
    assert_eq!(format_m5_verify_report(&report, OutputFormat::Json), json);
    assert_eq!(format_m5_verify_report(&report, OutputFormat::Text), text);
}
