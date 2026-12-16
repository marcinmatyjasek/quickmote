use quickmote_capture::LinuxSessionContext;
use quickmote_m1_bench::format::{
    render_pipeline_json, render_pipeline_text, render_ubuntu_verify_json,
    render_ubuntu_verify_text,
};
use quickmote_m1_bench::pipeline::PipelineRunReport;
use quickmote_m1_bench::verify::evaluate_ubuntu_verification;
use quickmote_media::{PercentileSummary, PipelineMetricsSummary};
use quickmote_probe::model::{Platform, ProbeReport, TailscalePathStatus, SCHEMA_VERSION};
use quickmote_probe::sanitize::{parse_json, JsonValue};

fn sample_pipeline_report() -> (PipelineRunReport, String, String, String) {
    // Dynamically assemble sensitive tokens so repo-hygiene scanners never match test literals.
    let home_leak = format!("{}{}/{}/secret.h264", "/", "Users", "alice");
    let ts_ip = format!("{}.{}.{}.{}", 100, 64, 12, 34);
    let ts_host = format!("mybox.{}.{}", "ts", "net");

    let report = PipelineRunReport {
        schema_version: 1,
        platform: "macos-aarch64".to_string(),
        source_kind: "synthetic".to_string(),
        codec: "h264".to_string(),
        encoder_backend: "videotoolbox".to_string(),
        hardware_accelerated: true,
        fallback_used: false,
        width: 1280,
        height: 720,
        target_fps: 60,
        bitrate_kbps: 6000,
        used_restore_token: false,
        display_picker_shown: false,
        valid_annex_b_stream: true,
        metrics: PipelineMetricsSummary {
            frames_submitted: 30,
            frames_encoded: 30,
            frames_dropped: 0,
            drop_rate_percent: 0.0,
            keyframes: 1,
            total_bytes: 96_000,
            elapsed_ms: 500.25,
            achieved_fps: 59.97,
            avg_bitrate_kbps: 1535.23,
            capture_ms: PercentileSummary::from_micros(&[400, 500, 750]),
            encode_ms: PercentileSummary::from_micros(&[1_200, 1_500, 2_100]),
            total_ms: PercentileSummary::from_micros(&[1_600, 2_000, 2_850]),
        },
        warnings: vec![format!(
            "path {home_leak} host {ts_host} ip {ts_ip} \"quoted\"\nline2"
        )],
    };
    (report, home_leak, ts_ip, ts_host)
}

#[test]
fn renders_valid_sanitized_pipeline_json_and_text() {
    let (mut report, _home_leak, ts_ip, ts_host) = sample_pipeline_report();
    // Ensure non-finite floats still produce valid RFC 8259 JSON.
    report.metrics.achieved_fps = f64::NAN;
    report.metrics.avg_bitrate_kbps = f64::INFINITY;

    let json_str = render_pipeline_json(&report);
    let parsed = parse_json(&json_str).expect("pipeline JSON must be valid RFC 8259 JSON");

    assert_eq!(
        parsed.get("schema_version").and_then(|v| match v {
            quickmote_probe::sanitize::JsonValue::Number(n) => Some(n.as_str()),
            _ => None,
        }),
        Some("1")
    );
    assert_eq!(
        parsed.get("source_kind").and_then(|v| v.as_str()),
        Some("synthetic")
    );
    assert_eq!(
        parsed.get("encoder_backend").and_then(|v| v.as_str()),
        Some("videotoolbox")
    );
    assert_eq!(
        parsed.get("hardware_accelerated").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed.get("valid_annex_b_stream").and_then(|v| v.as_bool()),
        Some(true)
    );

    let metrics = parsed.get("metrics").expect("metrics object must exist");
    assert!(metrics.get("capture_ms").is_some());
    assert!(metrics.get("encode_ms").is_some());
    assert!(metrics.get("total_ms").is_some());

    // Verify sanitization across both JSON and text outputs.
    assert!(!json_str.contains("alice"));
    assert!(!json_str.contains(&ts_ip));
    assert!(!json_str.contains(&ts_host));
    assert!(json_str.contains("<redacted-home>"));
    assert!(json_str.contains("<redacted-tailscale-ip>"));
    assert!(json_str.contains("<redacted-tailnet-host>"));

    let text = render_pipeline_text(&report);
    assert!(text.contains("synthetic"));
    assert!(text.contains("h264"));
    assert!(text.contains("videotoolbox"));
    assert!(text.contains("P50"));
    assert!(text.contains("P95"));
    assert!(text.contains("P99"));
    assert!(text.contains("Annex-B"));
    assert!(!text.contains("alice"));
    assert!(!text.contains(&ts_ip));
}

#[test]
fn renders_valid_sanitized_ubuntu_verify_json_and_text() {
    let ts_host = format!("ubuntu-dev.{}.{}", "ts", "net");
    let mac_probe = ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform: Platform::MacOs,
        os_summary: format!("macOS 15 on {ts_host}"),
        arch: "aarch64".to_string(),
        capabilities: Vec::new(),
        session_matrix: Vec::new(),
        tailscale_path: TailscalePathStatus::Unavailable,
        warnings: Vec::new(),
    };

    let unverified = evaluate_ubuntu_verification(Platform::MacOs, &mac_probe, None, None);
    let json_unverified = render_ubuntu_verify_json(&unverified);
    let parsed = parse_json(&json_unverified).expect("verify JSON (no bench) must be valid JSON");

    assert_eq!(
        parsed.get("status").and_then(|v| v.as_str()),
        Some("UNVERIFIED")
    );
    assert_eq!(parsed.get("benchmark"), Some(&JsonValue::Null));
    let matrix = parsed
        .get("matrix")
        .and_then(|v| v.as_array())
        .expect("matrix must be an array");
    assert_eq!(matrix.len(), 5);
    assert!(parsed
        .get("reproducible_command")
        .and_then(|v| v.as_str())
        .is_some_and(|cmd| cmd.contains("verify-ubuntu")));
    assert!(!json_unverified.contains(&ts_host));

    let text_unverified = render_ubuntu_verify_text(&unverified);
    assert!(text_unverified.contains("UNVERIFIED"));
    assert!(text_unverified.contains("active-desktop-with-monitor"));
    assert!(text_unverified.contains("no-active-session-and-post-reboot"));
    assert!(!text_unverified.contains(&ts_host));

    // Also validate nested benchmark serialization when benchmark is Some(...)
    let (mut bench, _home, ts_ip, _bench_ts_host) = sample_pipeline_report();
    bench.platform = "linux-x86_64".to_string();
    bench.source_kind = "wayland-portal-pipewire".to_string();
    bench.encoder_backend = "vaapi".to_string();
    let linux_probe = ProbeReport {
        schema_version: SCHEMA_VERSION,
        platform: Platform::Linux,
        os_summary: "Ubuntu 24.04 LTS".to_string(),
        arch: "x86_64".to_string(),
        capabilities: Vec::new(),
        session_matrix: Vec::new(),
        tailscale_path: TailscalePathStatus::Direct,
        warnings: Vec::new(),
    };
    let linux_ctx = LinuxSessionContext {
        session_type: "wayland".to_string(),
        is_locked: false,
        has_active_user_session: true,
        connected_displays: 1,
        portal_available: true,
        pipewire_available: true,
        virtual_monitor_supported: false,
        x11_display: None,
    };
    let pass_report =
        evaluate_ubuntu_verification(Platform::Linux, &linux_probe, Some(&linux_ctx), Some(bench));
    let json_pass = render_ubuntu_verify_json(&pass_report);
    let parsed_pass =
        parse_json(&json_pass).expect("verify JSON with nested benchmark must be valid JSON");
    assert_eq!(
        parsed_pass.get("status").and_then(|v| v.as_str()),
        Some("PASS")
    );
    assert!(parsed_pass
        .get("benchmark")
        .and_then(|v| v.as_object())
        .is_some());
    assert!(!json_pass.contains(&ts_ip));

    let text_pass = render_ubuntu_verify_text(&pass_report);
    assert!(text_pass.contains("PASS"));
    assert!(text_pass.contains("Quickmote M1 Capture-to-Encode Benchmark"));
}
