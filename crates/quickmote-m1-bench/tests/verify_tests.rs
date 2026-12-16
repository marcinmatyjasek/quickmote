use quickmote_capture::{ExperimentStatus, LinuxSessionContext, M1ScenarioId};
use quickmote_m1_bench::cli::build_linux_session_context;
use quickmote_m1_bench::pipeline::PipelineRunReport;
use quickmote_m1_bench::verify::{
    evaluate_ubuntu_verification, evaluate_ubuntu_verification_with_result,
    UbuntuVerificationReport, UbuntuVerifyStatus,
};
use quickmote_m1_bench::BenchError;
use quickmote_media::{MediaError, PercentileSummary, PipelineMetricsSummary};
use quickmote_probe::inspector::{CommandOutput, CommandResult, MockSystemInspector};
use quickmote_probe::linux::probe_linux;
use quickmote_probe::model::{Platform, ProbeReport, TailscalePathStatus, SCHEMA_VERSION};

fn sample_probe(platform: Platform, os_summary: &str, arch: &str) -> ProbeReport {
    ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform,
        os_summary: os_summary.to_string(),
        arch: arch.to_string(),
        capabilities: Vec::new(),
        session_matrix: Vec::new(),
        tailscale_path: TailscalePathStatus::Unavailable,
        warnings: Vec::new(),
    }
}

#[test]
fn non_linux_hosts_always_report_unverified_with_all_five_scenarios_unverified() {
    for (platform, os_summary, arch) in [
        (Platform::MacOs, "macOS 15.0", "aarch64"),
        (Platform::Other, "freebsd", "x86_64"),
    ] {
        let probe = sample_probe(platform, os_summary, arch);
        let report: UbuntuVerificationReport =
            evaluate_ubuntu_verification(platform, &probe, None, None);

        assert_eq!(report.schema_version, 1);
        assert_eq!(report.status, UbuntuVerifyStatus::Unverified);
        assert_eq!(report.status.as_str(), "UNVERIFIED");
        assert!(
            report.reason.contains("<ubuntu-host>"),
            "reason should reference <ubuntu-host>: {}",
            report.reason
        );
        assert!(report.probe_summary.is_some());
        assert!(report.capture_strategy.is_none());
        assert!(report.benchmark.is_none());
        assert!(report.matrix.all_scenarios_present());
        assert_eq!(report.matrix.scenarios.len(), M1ScenarioId::all().len());
        assert!(report
            .matrix
            .scenarios
            .iter()
            .all(|s| s.status == ExperimentStatus::Unverified));
        assert!(report
            .reproducible_command
            .contains("quickmote-m1-bench -- verify-ubuntu --json"));
    }
}

fn sample_linux_ctx() -> LinuxSessionContext {
    LinuxSessionContext {
        session_type: "wayland".to_string(),
        is_locked: false,
        has_active_user_session: true,
        connected_displays: 1,
        portal_available: true,
        pipewire_available: true,
        virtual_monitor_supported: false,
        x11_display: None,
    }
}

fn sample_bench_report(
    valid_annex_b: bool,
    used_restore_token: bool,
    display_picker_shown: bool,
) -> PipelineRunReport {
    let pct = PercentileSummary::from_micros(&[1_000, 2_000, 3_000]);
    PipelineRunReport {
        schema_version: 1,
        platform: "linux-x86_64".to_string(),
        source_kind: "wayland-portal-pipewire".to_string(),
        codec: "h264".to_string(),
        encoder_backend: "vaapi".to_string(),
        hardware_accelerated: true,
        fallback_used: false,
        width: 1280,
        height: 720,
        target_fps: 60,
        bitrate_kbps: 6000,
        used_restore_token,
        display_picker_shown,
        valid_annex_b_stream: valid_annex_b,
        metrics: PipelineMetricsSummary {
            frames_submitted: 30,
            frames_encoded: if valid_annex_b { 30 } else { 0 },
            frames_dropped: if valid_annex_b { 0 } else { 30 },
            drop_rate_percent: if valid_annex_b { 0.0 } else { 100.0 },
            keyframes: if valid_annex_b { 1 } else { 0 },
            total_bytes: if valid_annex_b { 120_000 } else { 0 },
            elapsed_ms: 500.0,
            achieved_fps: if valid_annex_b { 60.0 } else { 0.0 },
            avg_bitrate_kbps: if valid_annex_b { 1920.0 } else { 0.0 },
            capture_ms: pct.clone(),
            encode_ms: pct.clone(),
            total_ms: pct,
        },
        warnings: Vec::new(),
    }
}

#[test]
fn linux_active_desktop_passes_while_unexercised_states_stay_unverified() {
    let probe = sample_probe(Platform::Linux, "Ubuntu 24.04 LTS", "x86_64");
    let ctx = sample_linux_ctx();
    let bench = sample_bench_report(true, false, true);

    let report = evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), Some(bench));

    assert_eq!(report.status, UbuntuVerifyStatus::Pass);
    assert_eq!(report.status.as_str(), "PASS");
    assert_eq!(
        report.capture_strategy.as_deref(),
        Some("wayland-portal-pipewire")
    );
    assert!(report.matrix.all_scenarios_present());

    for item in &report.matrix.scenarios {
        if item.scenario == M1ScenarioId::ActiveDesktopWithMonitor {
            assert_eq!(item.status, ExperimentStatus::Passed);
            assert!(item.evidence.contains("valid_annex_b=true"));
        } else {
            assert_eq!(
                item.status,
                ExperimentStatus::Unverified,
                "unexercised scenario {} must remain UNVERIFIED",
                item.scenario
            );
        }
    }
}

#[test]
fn linux_restore_token_run_marks_reconnect_scenario_passed() {
    let probe = sample_probe(Platform::Linux, "Ubuntu 24.04 LTS", "x86_64");
    let ctx = sample_linux_ctx();
    let bench = sample_bench_report(true, true, false);

    let report = evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), Some(bench));
    assert_eq!(report.status, UbuntuVerifyStatus::Pass);

    for item in &report.matrix.scenarios {
        match item.scenario {
            M1ScenarioId::ActiveDesktopWithMonitor
            | M1ScenarioId::ReconnectWithoutDisplayPicker => {
                assert_eq!(item.status, ExperimentStatus::Passed);
            }
            _ => assert_eq!(item.status, ExperimentStatus::Unverified),
        }
    }

    // Direct zero-picker Mutter capture (no restore_token needed, no display picker shown)
    // must also mark ReconnectWithoutDisplayPicker as Passed honestly.
    let direct_bench = sample_bench_report(true, false, false);
    let direct_report =
        evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), Some(direct_bench));
    assert_eq!(direct_report.status, UbuntuVerifyStatus::Pass);
    assert_eq!(
        direct_report.matrix.scenarios[1].status,
        ExperimentStatus::Passed
    );
    assert!(direct_report.matrix.scenarios[1]
        .reason
        .contains("without showing an interactive display picker"));
}

#[test]
fn linux_invalid_bench_and_blocked_sessions_report_fail_or_unverified_honestly() {
    let probe = sample_probe(Platform::Linux, "Ubuntu 24.04 LTS", "x86_64");
    let ctx = sample_linux_ctx();

    // Invalid Annex-B bench -> FAIL
    let bad_bench = sample_bench_report(false, false, false);
    let fail_report =
        evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), Some(bad_bench));
    assert_eq!(fail_report.status, UbuntuVerifyStatus::Fail);
    assert_eq!(fail_report.status.as_str(), "FAIL");
    assert_eq!(
        fail_report.matrix.scenarios[0].status,
        ExperimentStatus::Failed
    );

    // Locked screen session -> UNVERIFIED
    let mut locked_ctx = sample_linux_ctx();
    locked_ctx.is_locked = true;
    let locked_report =
        evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&locked_ctx), None);
    assert_eq!(locked_report.status, UbuntuVerifyStatus::Unverified);
    assert!(locked_report.reason.contains("locked"));
    assert!(locked_report
        .matrix
        .scenarios
        .iter()
        .all(|s| s.status == ExperimentStatus::Unverified));

    // Missing portal backend in active session -> FAIL
    let mut no_portal_ctx = sample_linux_ctx();
    no_portal_ctx.portal_available = false;
    let no_portal_report =
        evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&no_portal_ctx), None);
    assert_eq!(no_portal_report.status, UbuntuVerifyStatus::Fail);
    assert_eq!(
        no_portal_report.matrix.scenarios[0].status,
        ExperimentStatus::Failed
    );

    // Active session with no bench run -> UNVERIFIED
    let no_bench_report = evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), None);
    assert_eq!(no_bench_report.status, UbuntuVerifyStatus::Unverified);
    assert_eq!(
        no_bench_report.capture_strategy.as_deref(),
        Some("wayland-portal-pipewire")
    );
}

#[test]
fn linux_synthetic_benchmark_never_claims_live_desktop_capture_pass() {
    let probe = sample_probe(Platform::Linux, "Ubuntu 24.04 LTS", "x86_64");
    let ctx = sample_linux_ctx();
    let mut synthetic_bench = sample_bench_report(true, false, false);
    synthetic_bench.source_kind = "synthetic".to_string();

    let report =
        evaluate_ubuntu_verification(Platform::Linux, &probe, Some(&ctx), Some(synthetic_bench));

    assert_eq!(report.status, UbuntuVerifyStatus::Unverified);
    assert!(
        report.reason.contains("synthetic"),
        "reason must explain synthetic-only benchmark: {}",
        report.reason
    );
    assert!(
        report.benchmark.is_some(),
        "synthetic encoder telemetry should still be attached"
    );
    assert!(
        report
            .matrix
            .scenarios
            .iter()
            .all(|s| s.status == ExperimentStatus::Unverified),
        "synthetic source must never mark live desktop scenarios as Passed"
    );
}

#[test]
fn linux_benchmark_runtime_error_reports_fail_instead_of_swallowing() {
    let probe = sample_probe(Platform::Linux, "Ubuntu 24.04 LTS", "x86_64");
    let ctx = sample_linux_ctx();

    let report = evaluate_ubuntu_verification_with_result(
        Platform::Linux,
        &probe,
        Some(&ctx),
        Some(Err(BenchError::Media(MediaError::EncoderProcess {
            message: "vaapi encoder failed to open render node".to_string(),
        }))),
    );

    assert_eq!(report.status, UbuntuVerifyStatus::Fail);
    assert_eq!(report.matrix.scenarios[0].status, ExperimentStatus::Failed);
    assert!(report.reason.contains("vaapi encoder failed"));
}

#[test]
fn build_linux_session_context_reads_real_quickmote_probe_capabilities() {
    let mut mock = MockSystemInspector::new();
    mock.add_file("/etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n")
        .set_env("XDG_SESSION_TYPE", "wayland")
        .set_env("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")
        .set_env("WAYLAND_DISPLAY", "wayland-0")
        .add_path("/usr/bin/pipewire")
        .add_path("/usr/libexec/xdg-desktop-portal")
        .add_dir("/sys/class/drm", &["card0-DP-1", "card0-HDMI-A-1"])
        .add_file("/sys/class/drm/card0-DP-1/status", "connected\n")
        .add_file("/sys/class/drm/card0-HDMI-A-1/status", "disconnected\n")
        .set_command(
            "loginctl",
            &["list-sessions", "--no-legend"],
            CommandResult::Ok(CommandOutput::success("2 1000 user seat0\n")),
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
        );

    let probe = probe_linux(&mock);
    let ctx = build_linux_session_context(&probe, Some("wayland"), true, None);
    assert_eq!(ctx.session_type, "wayland");
    assert!(!ctx.is_locked);
    assert!(ctx.has_active_user_session);
    assert_eq!(ctx.connected_displays, 1);
    assert!(
        ctx.portal_available,
        "must parse xdg_desktop_portal=true from capture.portal_prerequisites"
    );
    assert!(
        ctx.pipewire_available,
        "must parse pipewire=true from capture.portal_prerequisites"
    );

    // Locked screen session from loginctl must set is_locked = true
    let mut locked_mock = mock.clone();
    locked_mock.set_command(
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
            "Type=wayland\nState=active\nActive=yes\nLockedHint=yes\nClass=user\n",
        )),
    );
    let locked_probe = probe_linux(&locked_mock);
    let locked_ctx = build_linux_session_context(&locked_probe, Some("wayland"), true, None);
    assert!(
        locked_ctx.is_locked,
        "must parse locked_hint=true from session.desktop_environment"
    );
}
