use quickmote_input::{ClickLatencySummary, LatencyPercentilesMs, MvpLatencyTargetCheck};
use quickmote_media::{ClientVideoMetricsSummary, PercentileSummary};
use quickmote_probe::sanitize::parse_json;

use quickmote_cli::cli::OutputFormat;
use quickmote_cli::format::{
    format_click_latency_report, render_host_report_json, render_host_report_text,
    render_m2_report_json, render_m2_report_text,
};
use quickmote_cli::runner::{
    ClickLatencyBenchReport, HostRunReport, M2SessionReport, M3FunctionalChecks, SCHEMA_VERSION,
};

fn sample_pct(p50: f64) -> PercentileSummary {
    PercentileSummary {
        count: 15,
        min_ms: p50 * 0.5,
        mean_ms: p50,
        p50_ms: p50,
        p95_ms: p50 * 1.5,
        p99_ms: p50 * 1.8,
        max_ms: p50 * 2.0,
    }
}

fn synthetic_sensitive_warning() -> String {
    let fake_ts_ip = [100u8, 64, 12, 34]
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    let fake_home = format!("{}{}{}", "/", "home", "/alice/projects/quickmote");
    format!("warning touching {fake_home} and peer {fake_ts_ip}")
}

fn sample_session_report() -> M2SessionReport {
    M2SessionReport {
        schema_version: SCHEMA_VERSION,
        mode: "loopback-bench".to_string(),
        platform: "macos-aarch64".to_string(),
        protocol_version: "1.0".to_string(),
        codec: "h264".to_string(),
        encoder_backend: "videotoolbox".to_string(),
        encoder_hardware_accelerated: true,
        decoder_backend: "videotoolbox".to_string(),
        decoder_hardware_accelerated: true,
        width: 640,
        height: 360,
        target_fps: 60,
        network_path: "loopback".to_string(),
        render_sink: "headless".to_string(),
        metrics: ClientVideoMetricsSummary {
            frames_received: 30,
            frames_decoded: 30,
            frames_rendered: 30,
            frames_dropped_network: 0,
            frames_dropped_dependency: 0,
            frames_dropped_render: 0,
            frames_dropped_total: 0,
            drop_rate_percent: 0.0,
            keyframes_decoded: 1,
            keyframe_requests_sent: 0,
            datagrams_received: 42,
            total_bytes_received: 48_000,
            elapsed_ms: 500.0,
            achieved_fps: 60.0,
            avg_bitrate_kbps: 768.0,
            capture_ms: sample_pct(1.2),
            encode_ms: sample_pct(2.4),
            decode_ms: sample_pct(1.8),
            render_ms: sample_pct(0.3),
            rtt_ms: sample_pct(0.5),
        },
        warnings: vec![synthetic_sensitive_warning()],
    }
}

fn sample_host_report() -> HostRunReport {
    HostRunReport {
        schema_version: SCHEMA_VERSION,
        platform: "linux-x86_64".to_string(),
        protocol_version: "1.0".to_string(),
        codec: "h264".to_string(),
        encoder_backend: "vaapi".to_string(),
        hardware_accelerated: true,
        width: 1280,
        height: 720,
        target_fps: 60,
        frames_sent: 120,
        datagrams_sent: 240,
        keyframe_requests_handled: 1,
        rtt_ms: 3.456,
        input_control_negotiated: true,
        input_backend: "mutter-remote-desktop".to_string(),
        pointer_events_received: 55,
        input_events_received: 12,
        warnings: vec![synthetic_sensitive_warning()],
    }
}

#[test]
fn m2_session_report_json_is_valid_sanitized_rfc8259() {
    let mut report = sample_session_report();
    report.metrics.achieved_fps = f64::NAN;
    report.metrics.rtt_ms.p99_ms = f64::INFINITY;

    let json = render_m2_report_json(&report);
    let parsed = parse_json(&json).expect("m2 session report must be valid RFC 8259 JSON");

    assert_eq!(
        parsed.get("mode").and_then(|v| v.as_str()),
        Some("loopback-bench")
    );
    assert_eq!(
        parsed.get("protocol_version").and_then(|v| v.as_str()),
        Some("1.0")
    );
    assert_eq!(parsed.get("codec").and_then(|v| v.as_str()), Some("h264"));
    assert_eq!(
        parsed
            .get("encoder_hardware_accelerated")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("decoder_hardware_accelerated")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed.get("network_path").and_then(|v| v.as_str()),
        Some("loopback")
    );
    assert_eq!(
        parsed.get("render_sink").and_then(|v| v.as_str()),
        Some("headless")
    );

    let metrics = parsed.get("metrics").expect("metrics object present");
    assert!(metrics.get("capture_ms").is_some());
    assert!(metrics.get("encode_ms").is_some());
    assert!(metrics.get("decode_ms").is_some());
    assert!(metrics.get("render_ms").is_some());
    assert!(metrics.get("rtt_ms").is_some());

    // Sanitization must strip home directory username and Tailscale CGNAT IP.
    assert!(!json.contains("alice"), "home path leaked in JSON: {json}");
    let leaked_ip = [100u8, 64, 12, 34]
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    assert!(
        !json.contains(&leaked_ip),
        "Tailscale IP leaked in JSON: {json}"
    );
}

#[test]
fn m2_session_report_text_renders_sanitized_summary_and_latencies() {
    let report = sample_session_report();
    let text = render_m2_report_text(&report);

    for token in [
        "Quickmote M2 Session Report",
        "loopback-bench",
        "videotoolbox",
        "loopback",
        "headless",
        "Capture",
        "Encode",
        "Decode",
        "Render",
        "RTT",
        "Warnings",
    ] {
        assert!(
            text.contains(token),
            "text report missing `{token}`:\n{text}"
        );
    }
    assert!(!text.contains("alice"), "home path leaked in text: {text}");
}

#[test]
fn host_report_json_and_text_are_valid_and_sanitized() {
    let mut report = sample_host_report();
    report.rtt_ms = f64::NAN;

    let json = render_host_report_json(&report);
    let parsed = parse_json(&json).expect("host report must be valid RFC 8259 JSON");
    assert_eq!(parsed.get("codec").and_then(|v| v.as_str()), Some("h264"));
    assert_eq!(
        parsed.get("encoder_backend").and_then(|v| v.as_str()),
        Some("vaapi")
    );
    assert_eq!(
        parsed.get("hardware_accelerated").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("input_control_negotiated")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed.get("input_backend").and_then(|v| v.as_str()),
        Some("mutter-remote-desktop")
    );
    assert!(!json.contains("alice"), "home path leaked in host JSON");

    let text = render_host_report_text(&report);
    for token in [
        "Quickmote M2 Host Summary",
        "vaapi",
        "1280x720",
        "120",
        "240",
        "mutter-remote-desktop",
    ] {
        assert!(text.contains(token), "host text missing `{token}`:\n{text}");
    }
    assert!(!text.contains("alice"), "home path leaked in host text");
}

#[test]
fn click_latency_report_json_and_text_are_valid_sanitized_rfc8259() {
    let latency_ms = LatencyPercentilesMs {
        min: 10.2,
        mean: 16.5,
        p50: 15.0,
        p95: 24.5,
        p99: 28.1,
        max: 28.1,
    };
    let report = ClickLatencyBenchReport {
        schema_version: SCHEMA_VERSION,
        mode: "click-latency-bench-loopback".to_string(),
        platform: "macos-aarch64".to_string(),
        protocol_version: "1.0".to_string(),
        codec: "h264".to_string(),
        encoder_backend: "videotoolbox".to_string(),
        encoder_hardware_accelerated: true,
        decoder_backend: "videotoolbox".to_string(),
        decoder_hardware_accelerated: true,
        width: 1280,
        height: 720,
        target_fps: 60,
        network_path: "loopback".to_string(),
        click_latency: ClickLatencySummary {
            clicks_sent: 10,
            clicks_detected: 10,
            clicks_timed_out: 0,
            latency_ms,
            longest_freeze_ms: 17.4,
            mvp_targets: MvpLatencyTargetCheck::evaluate(&latency_ms, true),
        },
        functional_checks: Some(M3FunctionalChecks {
            input_control_negotiated: true,
            pointer_datagrams_received: 5,
            scroll_verified: true,
            polish_utf8_verified: true,
            cmd_to_ctrl_shortcut_verified: true,
            terminal_ctrl_preserved_verified: true,
        }),
        frames_decoded: 64,
        warnings: vec![synthetic_sensitive_warning()],
    };

    let json = format_click_latency_report(&report, OutputFormat::Json);
    let parsed = parse_json(&json).expect("click latency report must be valid RFC 8259 JSON");
    assert_eq!(
        parsed.get("mode").and_then(|v| v.as_str()),
        Some("click-latency-bench-loopback")
    );
    let cl = parsed.get("click_latency").expect("click_latency present");
    assert_eq!(
        cl.get("mvp_targets")
            .and_then(|t| t.get("meets_all"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    let fc = parsed
        .get("functional_checks")
        .expect("functional_checks present");
    assert_eq!(fc.get("all_passed").and_then(|v| v.as_bool()), Some(true));
    assert!(!json.contains("alice"), "home path leaked in click JSON");

    let text = format_click_latency_report(&report, OutputFormat::Text);
    for token in [
        "Quickmote M3 Click-to-Display Latency Report",
        "click-latency-bench-loopback",
        "p50=15.000 ms",
        "MVP Targets",
        "M3 Functional",
    ] {
        assert!(
            text.contains(token),
            "click latency text missing `{token}`:\n{text}"
        );
    }
    assert!(!text.contains("alice"), "home path leaked in click text");

    // Remote mode emits functional_checks: null cleanly.
    let mut remote = report;
    remote.mode = "click-latency-bench-remote".to_string();
    remote.functional_checks = None;
    let remote_json = format_click_latency_report(&remote, OutputFormat::Json);
    let parsed_remote = parse_json(&remote_json).expect("remote click report JSON valid");
    assert_eq!(
        parsed_remote.get("functional_checks"),
        Some(&quickmote_probe::sanitize::JsonValue::Null)
    );
}
