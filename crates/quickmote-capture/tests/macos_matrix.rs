//! Integration tests for the five-state Milestone M5 macOS host capture audit matrix.

use quickmote_capture::{
    evaluate_macos_m5_matrix, ExperimentStatus, M5ExperimentMatrix, M5ScenarioId,
    MacOsHostAuditSnapshot,
};

fn base_active_snapshot() -> MacOsHostAuditSnapshot {
    MacOsHostAuditSnapshot {
        platform: "macos-aarch64".into(),
        screen_recording_granted: true,
        accessibility_trusted: true,
        screen_locked: Some(false),
        filevault_enabled: Some(true),
        wake_on_network: Some(true),
        display_count: 1,
        primary_width: 5120,
        primary_height: 1440,
        live_capture_ok: true,
        frames_captured: 3,
        non_zero_frames: 3,
        capture_p50_ms: Some(1.66),
        reconnect_without_picker_ok: true,
        capture_error: None,
    }
}

#[test]
fn m5_scenario_ids_have_five_canonical_entries() {
    let all = M5ScenarioId::all();
    assert_eq!(all.len(), 5);
    assert_eq!(all[0].as_str(), "active-desktop-with-monitor");
    assert_eq!(all[1].as_str(), "reconnect-without-picker");
    assert_eq!(all[2].as_str(), "headless-no-monitor");
    assert_eq!(all[3].as_str(), "locked-screen");
    assert_eq!(all[4].as_str(), "post-reboot-and-filevault");
    assert_eq!(all[4].to_string(), "post-reboot-and-filevault");
}

#[test]
fn non_macos_matrix_marks_all_five_scenarios_unverified() {
    let matrix = M5ExperimentMatrix::unverified_for_non_macos(
        "linux-x86_64",
        "macOS ScreenCaptureKit audit requires a real macOS host",
    );
    assert_eq!(matrix.host_platform, "linux-x86_64");
    assert!(matrix.all_scenarios_present());
    assert!(matrix
        .scenarios
        .iter()
        .all(|s| s.status == ExperimentStatus::Unverified && !s.confirmed_limitation));
}

#[test]
fn active_macos_snapshot_passes_desktop_and_reconnect_and_reports_honest_limitations() {
    let matrix = evaluate_macos_m5_matrix(&base_active_snapshot());
    assert!(matrix.all_scenarios_present());
    assert_eq!(matrix.host_platform, "macos-aarch64");

    let by_id = |id: M5ScenarioId| {
        matrix
            .scenarios
            .iter()
            .find(|s| s.scenario == id)
            .expect("scenario present")
    };

    let active = by_id(M5ScenarioId::ActiveDesktopWithMonitor);
    assert_eq!(active.status, ExperimentStatus::Passed);
    assert!(!active.confirmed_limitation);
    assert!(active.evidence.contains("5120x1440"));

    let reconnect = by_id(M5ScenarioId::ReconnectWithoutPicker);
    assert_eq!(reconnect.status, ExperimentStatus::Passed);
    assert!(!reconnect.confirmed_limitation);

    let headless = by_id(M5ScenarioId::HeadlessNoMonitor);
    assert_eq!(headless.status, ExperimentStatus::Unverified);
    assert!(headless
        .mitigation
        .to_lowercase()
        .contains("virtual display"));

    let locked = by_id(M5ScenarioId::LockedScreen);
    assert_eq!(locked.status, ExperimentStatus::Unverified);
    assert!(locked.reason.contains("ScreenCaptureKit"));

    let reboot = by_id(M5ScenarioId::PostRebootAndFileVault);
    assert_eq!(reboot.status, ExperimentStatus::Unverified);
    assert!(reboot.confirmed_limitation);
    assert!(reboot.evidence.contains("filevault=on"));
    assert!(reboot.evidence.contains("womp=on"));
}

#[test]
fn headless_locked_and_failed_reconnect_scenarios_classify_accurately() {
    // 1. Headless host with no monitor and failed capture -> Failed + confirmed_limitation
    let mut headless_fail = base_active_snapshot();
    headless_fail.display_count = 0;
    headless_fail.primary_width = 0;
    headless_fail.primary_height = 0;
    headless_fail.live_capture_ok = false;
    headless_fail.frames_captured = 0;
    headless_fail.non_zero_frames = 0;
    headless_fail.reconnect_without_picker_ok = false;
    headless_fail.capture_error = Some("no display".into());
    let m1 = evaluate_macos_m5_matrix(&headless_fail);
    let h = m1
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::HeadlessNoMonitor)
        .unwrap();
    assert_eq!(h.status, ExperimentStatus::Failed);
    assert!(h.confirmed_limitation);
    assert!(h.mitigation.to_lowercase().contains("hdmi"));

    // 2. Locked screen with failed capture -> Failed + confirmed_limitation
    let mut locked_fail = base_active_snapshot();
    locked_fail.screen_locked = Some(true);
    locked_fail.live_capture_ok = false;
    locked_fail.frames_captured = 0;
    locked_fail.non_zero_frames = 0;
    locked_fail.reconnect_without_picker_ok = false;
    locked_fail.capture_error = Some("screen locked".into());
    let m2 = evaluate_macos_m5_matrix(&locked_fail);
    let l = m2
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::LockedScreen)
        .unwrap();
    assert_eq!(l.status, ExperimentStatus::Failed);
    assert!(l.confirmed_limitation);

    // 3. Active capture succeeds, second reconnect fails -> ReconnectWithoutPicker Failed
    let mut reconnect_fail = base_active_snapshot();
    reconnect_fail.reconnect_without_picker_ok = false;
    reconnect_fail.filevault_enabled = Some(false);
    let m3 = evaluate_macos_m5_matrix(&reconnect_fail);
    let r = m3
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::ReconnectWithoutPicker)
        .unwrap();
    assert_eq!(r.status, ExperimentStatus::Failed);
    let p = m3
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::PostRebootAndFileVault)
        .unwrap();
    assert_eq!(p.status, ExperimentStatus::Unverified);
    assert!(p.confirmed_limitation);
    assert!(p.evidence.contains("filevault=off"));

    // 4. Permission denied -> ActiveDesktopWithMonitor Unverified, FileVault None -> Unverified
    let mut no_perm = base_active_snapshot();
    no_perm.screen_recording_granted = false;
    no_perm.live_capture_ok = false;
    no_perm.frames_captured = 0;
    no_perm.non_zero_frames = 0;
    no_perm.reconnect_without_picker_ok = false;
    no_perm.filevault_enabled = None;
    no_perm.wake_on_network = None;
    let m4 = evaluate_macos_m5_matrix(&no_perm);
    let a = m4
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::ActiveDesktopWithMonitor)
        .unwrap();
    assert_eq!(a.status, ExperimentStatus::Unverified);
    let p4 = m4
        .scenarios
        .iter()
        .find(|s| s.scenario == M5ScenarioId::PostRebootAndFileVault)
        .unwrap();
    assert_eq!(p4.status, ExperimentStatus::Unverified);
    assert!(!p4.confirmed_limitation);
}
