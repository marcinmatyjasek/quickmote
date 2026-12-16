use quickmote_media::{ClientVideoMetricsSummary, PercentileSummary};
use quickmote_probe::sanitize::parse_json;

use quickmote_m2::format::{
    render_host_report_json, render_host_report_text, render_m2_report_json, render_m2_report_text,
};
use quickmote_m2::runner::{HostRunReport, M2SessionReport, SCHEMA_VERSION};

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
    assert!(!json.contains("alice"), "home path leaked in host JSON");

    let text = render_host_report_text(&report);
    for token in [
        "Quickmote M2 Host Summary",
        "vaapi",
        "1280x720",
        "120",
        "240",
    ] {
        assert!(text.contains(token), "host text missing `{token}`:\n{text}");
    }
    assert!(!text.contains("alice"), "home path leaked in host text");
}
