//! Sanitized RFC 8259 JSON and human-readable text formatters for Milestone M2 reports.

use std::fmt::Write as _;

use quickmote_media::{ClientVideoMetricsSummary, PercentileSummary};
use quickmote_probe::sanitize::{json_quote, sanitize_text};

use crate::cli::OutputFormat;
use crate::runner::{ClickLatencyBenchReport, HostRunReport, M2SessionReport};

/// Formats a finite floating-point number to 3 decimal places, replacing non-finite values
/// (`NaN`, `±Inf`) with `"0.000"` so emitted JSON always complies with RFC 8259.
fn format_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

/// Renders an [`M2SessionReport`] as pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_m2_report_json(report: &M2SessionReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(out, "  \"mode\": {},", json_quote(&report.mode));
    let _ = writeln!(out, "  \"platform\": {},", json_quote(&report.platform));
    let _ = writeln!(
        out,
        "  \"protocol_version\": {},",
        json_quote(&report.protocol_version)
    );
    let _ = writeln!(out, "  \"codec\": {},", json_quote(&report.codec));
    let _ = writeln!(
        out,
        "  \"encoder_backend\": {},",
        json_quote(&report.encoder_backend)
    );
    let _ = writeln!(
        out,
        "  \"encoder_hardware_accelerated\": {},",
        report.encoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "  \"decoder_backend\": {},",
        json_quote(&report.decoder_backend)
    );
    let _ = writeln!(
        out,
        "  \"decoder_hardware_accelerated\": {},",
        report.decoder_hardware_accelerated
    );
    let _ = writeln!(out, "  \"width\": {},", report.width);
    let _ = writeln!(out, "  \"height\": {},", report.height);
    let _ = writeln!(out, "  \"target_fps\": {},", report.target_fps);
    let _ = writeln!(
        out,
        "  \"network_path\": {},",
        json_quote(&report.network_path)
    );
    let _ = writeln!(
        out,
        "  \"render_sink\": {},",
        json_quote(&report.render_sink)
    );

    out.push_str("  \"metrics\": ");
    write_client_metrics_json(&mut out, &report.metrics, 2);
    out.push_str(",\n");

    write_warnings_json(&mut out, &report.warnings, 2);
    out.push_str("}\n");
    out
}

/// Renders an [`M2SessionReport`] as a concise, sanitized human-readable text report.
#[must_use]
pub fn render_m2_report_text(report: &M2SessionReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M2 Session Report\n");
    out.push_str("===========================\n");
    let _ = writeln!(out, "Mode           : {}", sanitize_text(&report.mode));
    let _ = writeln!(out, "Platform       : {}", sanitize_text(&report.platform));
    let _ = writeln!(
        out,
        "Protocol       : v{}",
        sanitize_text(&report.protocol_version)
    );
    let _ = writeln!(
        out,
        "Stream         : {} {}x{} @ {} fps",
        sanitize_text(&report.codec),
        report.width,
        report.height,
        report.target_fps
    );
    let _ = writeln!(
        out,
        "Encoder        : {} (hardware={})",
        sanitize_text(&report.encoder_backend),
        report.encoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "Decoder        : {} (hardware={})",
        sanitize_text(&report.decoder_backend),
        report.decoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "Transport      : path={}, sink={}",
        sanitize_text(&report.network_path),
        sanitize_text(&report.render_sink)
    );
    let _ = writeln!(
        out,
        "Frames         : received={}, decoded={}, rendered={}, dropped={} ({}%)",
        report.metrics.frames_received,
        report.metrics.frames_decoded,
        report.metrics.frames_rendered,
        report.metrics.frames_dropped_total,
        format_f64(report.metrics.drop_rate_percent)
    );
    let _ = writeln!(
        out,
        "Drops Breakdown: network={}, dependency={}, render={}, keyframes={}, pli_sent={}",
        report.metrics.frames_dropped_network,
        report.metrics.frames_dropped_dependency,
        report.metrics.frames_dropped_render,
        report.metrics.keyframes_decoded,
        report.metrics.keyframe_requests_sent
    );
    let _ = writeln!(
        out,
        "Throughput     : {} fps | avg bitrate={} kbps | datagrams={} ({} bytes) | elapsed={} ms",
        format_f64(report.metrics.achieved_fps),
        format_f64(report.metrics.avg_bitrate_kbps),
        report.metrics.datagrams_received,
        report.metrics.total_bytes_received,
        format_f64(report.metrics.elapsed_ms)
    );

    out.push_str("\nLatency Summary (ms)\n");
    out.push_str("--------------------\n");
    let _ = writeln!(
        out,
        "Stage      | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
        "Min", "Mean", "P50", "P95", "P99"
    );
    write_latency_row(&mut out, "Capture", &report.metrics.capture_ms);
    write_latency_row(&mut out, "Encode", &report.metrics.encode_ms);
    write_latency_row(&mut out, "Decode", &report.metrics.decode_ms);
    write_latency_row(&mut out, "Render", &report.metrics.render_ms);
    write_latency_row(&mut out, "RTT", &report.metrics.rtt_ms);

    if !report.warnings.is_empty() {
        out.push_str("\nWarnings\n");
        out.push_str("--------\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", sanitize_text(warning));
        }
    }

    out
}

/// Renders a [`HostRunReport`] as pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_host_report_json(report: &HostRunReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(out, "  \"platform\": {},", json_quote(&report.platform));
    let _ = writeln!(
        out,
        "  \"protocol_version\": {},",
        json_quote(&report.protocol_version)
    );
    let _ = writeln!(out, "  \"codec\": {},", json_quote(&report.codec));
    let _ = writeln!(
        out,
        "  \"encoder_backend\": {},",
        json_quote(&report.encoder_backend)
    );
    let _ = writeln!(
        out,
        "  \"hardware_accelerated\": {},",
        report.hardware_accelerated
    );
    let _ = writeln!(out, "  \"width\": {},", report.width);
    let _ = writeln!(out, "  \"height\": {},", report.height);
    let _ = writeln!(out, "  \"target_fps\": {},", report.target_fps);
    let _ = writeln!(out, "  \"frames_sent\": {},", report.frames_sent);
    let _ = writeln!(out, "  \"datagrams_sent\": {},", report.datagrams_sent);
    let _ = writeln!(
        out,
        "  \"keyframe_requests_handled\": {},",
        report.keyframe_requests_handled
    );
    let _ = writeln!(out, "  \"rtt_ms\": {},", format_f64(report.rtt_ms));
    let _ = writeln!(
        out,
        "  \"input_control_negotiated\": {},",
        report.input_control_negotiated
    );
    let _ = writeln!(
        out,
        "  \"input_backend\": {},",
        json_quote(&report.input_backend)
    );
    let _ = writeln!(
        out,
        "  \"pointer_events_received\": {},",
        report.pointer_events_received
    );
    let _ = writeln!(
        out,
        "  \"input_events_received\": {},",
        report.input_events_received
    );
    write_warnings_json(&mut out, &report.warnings, 2);
    out.push_str("}\n");
    out
}

/// Renders a [`HostRunReport`] as a concise, sanitized human-readable text summary.
#[must_use]
pub fn render_host_report_text(report: &HostRunReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M2 Host Summary\n");
    out.push_str("=========================\n");
    let _ = writeln!(out, "Platform       : {}", sanitize_text(&report.platform));
    let _ = writeln!(
        out,
        "Protocol       : v{}",
        sanitize_text(&report.protocol_version)
    );
    let _ = writeln!(
        out,
        "Stream         : {} {}x{} @ {} fps",
        sanitize_text(&report.codec),
        report.width,
        report.height,
        report.target_fps
    );
    let _ = writeln!(
        out,
        "Encoder        : {} (hardware={})",
        sanitize_text(&report.encoder_backend),
        report.hardware_accelerated
    );
    let _ = writeln!(
        out,
        "Transmitted    : frames={}, datagrams={}, keyframe_requests_handled={}",
        report.frames_sent, report.datagrams_sent, report.keyframe_requests_handled
    );
    let _ = writeln!(out, "RTT            : {} ms", format_f64(report.rtt_ms));
    let _ = writeln!(
        out,
        "Input Control  : negotiated={}, backend={}, pointers={}, events={}",
        report.input_control_negotiated,
        sanitize_text(&report.input_backend),
        report.pointer_events_received,
        report.input_events_received
    );

    if !report.warnings.is_empty() {
        out.push_str("\nWarnings\n");
        out.push_str("--------\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", sanitize_text(warning));
        }
    }

    out
}

/// Formats a [`ClickLatencyBenchReport`] according to the requested [`OutputFormat`].
#[must_use]
pub fn format_click_latency_report(
    report: &ClickLatencyBenchReport,
    format: OutputFormat,
) -> String {
    match format {
        OutputFormat::Text => render_click_latency_report_text(report),
        OutputFormat::Json => render_click_latency_report_json(report),
    }
}

/// Renders a [`ClickLatencyBenchReport`] as pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_click_latency_report_json(report: &ClickLatencyBenchReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(out, "  \"mode\": {},", json_quote(&report.mode));
    let _ = writeln!(out, "  \"platform\": {},", json_quote(&report.platform));
    let _ = writeln!(
        out,
        "  \"protocol_version\": {},",
        json_quote(&report.protocol_version)
    );
    let _ = writeln!(out, "  \"codec\": {},", json_quote(&report.codec));
    let _ = writeln!(
        out,
        "  \"encoder_backend\": {},",
        json_quote(&report.encoder_backend)
    );
    let _ = writeln!(
        out,
        "  \"encoder_hardware_accelerated\": {},",
        report.encoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "  \"decoder_backend\": {},",
        json_quote(&report.decoder_backend)
    );
    let _ = writeln!(
        out,
        "  \"decoder_hardware_accelerated\": {},",
        report.decoder_hardware_accelerated
    );
    let _ = writeln!(out, "  \"width\": {},", report.width);
    let _ = writeln!(out, "  \"height\": {},", report.height);
    let _ = writeln!(out, "  \"target_fps\": {},", report.target_fps);
    let _ = writeln!(
        out,
        "  \"network_path\": {},",
        json_quote(&report.network_path)
    );
    let _ = writeln!(out, "  \"frames_decoded\": {},", report.frames_decoded);

    let cl = &report.click_latency;
    out.push_str("  \"click_latency\": {\n");
    let _ = writeln!(out, "    \"clicks_sent\": {},", cl.clicks_sent);
    let _ = writeln!(out, "    \"clicks_detected\": {},", cl.clicks_detected);
    let _ = writeln!(out, "    \"clicks_timed_out\": {},", cl.clicks_timed_out);
    let _ = writeln!(
        out,
        "    \"longest_freeze_ms\": {},",
        format_f64(cl.longest_freeze_ms)
    );
    out.push_str("    \"latency_ms\": {\n");
    let _ = writeln!(out, "      \"min_ms\": {},", format_f64(cl.latency_ms.min));
    let _ = writeln!(
        out,
        "      \"mean_ms\": {},",
        format_f64(cl.latency_ms.mean)
    );
    let _ = writeln!(out, "      \"p50_ms\": {},", format_f64(cl.latency_ms.p50));
    let _ = writeln!(out, "      \"p95_ms\": {},", format_f64(cl.latency_ms.p95));
    let _ = writeln!(out, "      \"p99_ms\": {},", format_f64(cl.latency_ms.p99));
    let _ = writeln!(out, "      \"max_ms\": {}", format_f64(cl.latency_ms.max));
    out.push_str("    },\n");
    out.push_str("    \"mvp_targets\": {\n");
    let _ = writeln!(
        out,
        "      \"p50_target_ms\": {},",
        format_f64(cl.mvp_targets.p50_target_ms)
    );
    let _ = writeln!(
        out,
        "      \"p95_target_ms\": {},",
        format_f64(cl.mvp_targets.p95_target_ms)
    );
    let _ = writeln!(
        out,
        "      \"p99_target_ms\": {},",
        format_f64(cl.mvp_targets.p99_target_ms)
    );
    let _ = writeln!(out, "      \"meets_p50\": {},", cl.mvp_targets.meets_p50);
    let _ = writeln!(out, "      \"meets_p95\": {},", cl.mvp_targets.meets_p95);
    let _ = writeln!(out, "      \"meets_p99\": {},", cl.mvp_targets.meets_p99);
    let _ = writeln!(out, "      \"meets_all\": {}", cl.mvp_targets.meets_all());
    out.push_str("    }\n");
    out.push_str("  },\n");

    match &report.functional_checks {
        Some(fc) => {
            out.push_str("  \"functional_checks\": {\n");
            let _ = writeln!(
                out,
                "    \"input_control_negotiated\": {},",
                fc.input_control_negotiated
            );
            let _ = writeln!(
                out,
                "    \"pointer_datagrams_received\": {},",
                fc.pointer_datagrams_received
            );
            let _ = writeln!(out, "    \"scroll_verified\": {},", fc.scroll_verified);
            let _ = writeln!(
                out,
                "    \"polish_utf8_verified\": {},",
                fc.polish_utf8_verified
            );
            let _ = writeln!(
                out,
                "    \"cmd_to_ctrl_shortcut_verified\": {},",
                fc.cmd_to_ctrl_shortcut_verified
            );
            let _ = writeln!(
                out,
                "    \"terminal_ctrl_preserved_verified\": {},",
                fc.terminal_ctrl_preserved_verified
            );
            let _ = writeln!(out, "    \"all_passed\": {}", fc.all_passed());
            out.push_str("  },\n");
        }
        None => {
            out.push_str("  \"functional_checks\": null,\n");
        }
    }

    write_warnings_json(&mut out, &report.warnings, 2);
    out.push_str("}\n");
    out
}

/// Renders a [`ClickLatencyBenchReport`] as a concise, sanitized human-readable text report.
#[must_use]
pub fn render_click_latency_report_text(report: &ClickLatencyBenchReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M3 Click-to-Display Latency Report\n");
    out.push_str("============================================\n");
    let _ = writeln!(out, "Mode           : {}", sanitize_text(&report.mode));
    let _ = writeln!(out, "Platform       : {}", sanitize_text(&report.platform));
    let _ = writeln!(
        out,
        "Protocol       : v{}",
        sanitize_text(&report.protocol_version)
    );
    let _ = writeln!(
        out,
        "Stream         : {} {}x{} @ {} fps ({} decoded)",
        sanitize_text(&report.codec),
        report.width,
        report.height,
        report.target_fps,
        report.frames_decoded
    );
    let _ = writeln!(
        out,
        "Encoder        : {} (hardware={})",
        sanitize_text(&report.encoder_backend),
        report.encoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "Decoder        : {} (hardware={})",
        sanitize_text(&report.decoder_backend),
        report.decoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "Transport      : path={}",
        sanitize_text(&report.network_path)
    );

    let cl = &report.click_latency;
    let _ = writeln!(
        out,
        "Clicks         : sent={}, detected={}, timed_out={}",
        cl.clicks_sent, cl.clicks_detected, cl.clicks_timed_out
    );
    let _ = writeln!(
        out,
        "Click Latency  : min={} ms | mean={} ms | p50={} ms | p95={} ms | p99={} ms | max={} ms",
        format_f64(cl.latency_ms.min),
        format_f64(cl.latency_ms.mean),
        format_f64(cl.latency_ms.p50),
        format_f64(cl.latency_ms.p95),
        format_f64(cl.latency_ms.p99),
        format_f64(cl.latency_ms.max)
    );
    let _ = writeln!(
        out,
        "Longest Freeze : {} ms",
        format_f64(cl.longest_freeze_ms)
    );
    let _ = writeln!(
        out,
        "MVP Targets    : p50<={}ms({}) p95<={}ms({}) p99<={}ms({}) all={}",
        format_f64(cl.mvp_targets.p50_target_ms),
        cl.mvp_targets.meets_p50,
        format_f64(cl.mvp_targets.p95_target_ms),
        cl.mvp_targets.meets_p95,
        format_f64(cl.mvp_targets.p99_target_ms),
        cl.mvp_targets.meets_p99,
        cl.mvp_targets.meets_all()
    );

    if let Some(fc) = &report.functional_checks {
        let _ = writeln!(
            out,
            "M3 Functional  : negotiated={}, pointers={}, scroll={}, polish_utf8={}, cmd_to_ctrl={}, terminal_ctrl={}, all={}",
            fc.input_control_negotiated,
            fc.pointer_datagrams_received,
            fc.scroll_verified,
            fc.polish_utf8_verified,
            fc.cmd_to_ctrl_shortcut_verified,
            fc.terminal_ctrl_preserved_verified,
            fc.all_passed()
        );
    }

    if !report.warnings.is_empty() {
        out.push_str("\nWarnings\n");
        out.push_str("--------\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", sanitize_text(warning));
        }
    }

    out
}

fn write_client_metrics_json(out: &mut String, metrics: &ClientVideoMetricsSummary, indent: usize) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(
        out,
        "{inner}\"frames_received\": {},",
        metrics.frames_received
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_decoded\": {},",
        metrics.frames_decoded
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_rendered\": {},",
        metrics.frames_rendered
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_dropped_network\": {},",
        metrics.frames_dropped_network
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_dropped_dependency\": {},",
        metrics.frames_dropped_dependency
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_dropped_render\": {},",
        metrics.frames_dropped_render
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_dropped_total\": {},",
        metrics.frames_dropped_total
    );
    let _ = writeln!(
        out,
        "{inner}\"drop_rate_percent\": {},",
        format_f64(metrics.drop_rate_percent)
    );
    let _ = writeln!(
        out,
        "{inner}\"keyframes_decoded\": {},",
        metrics.keyframes_decoded
    );
    let _ = writeln!(
        out,
        "{inner}\"keyframe_requests_sent\": {},",
        metrics.keyframe_requests_sent
    );
    let _ = writeln!(
        out,
        "{inner}\"datagrams_received\": {},",
        metrics.datagrams_received
    );
    let _ = writeln!(
        out,
        "{inner}\"total_bytes_received\": {},",
        metrics.total_bytes_received
    );
    let _ = writeln!(
        out,
        "{inner}\"elapsed_ms\": {},",
        format_f64(metrics.elapsed_ms)
    );
    let _ = writeln!(
        out,
        "{inner}\"achieved_fps\": {},",
        format_f64(metrics.achieved_fps)
    );
    let _ = writeln!(
        out,
        "{inner}\"avg_bitrate_kbps\": {},",
        format_f64(metrics.avg_bitrate_kbps)
    );

    let _ = write!(out, "{inner}\"capture_ms\": ");
    write_percentile_json(out, &metrics.capture_ms, indent + 2);
    out.push_str(",\n");

    let _ = write!(out, "{inner}\"encode_ms\": ");
    write_percentile_json(out, &metrics.encode_ms, indent + 2);
    out.push_str(",\n");

    let _ = write!(out, "{inner}\"decode_ms\": ");
    write_percentile_json(out, &metrics.decode_ms, indent + 2);
    out.push_str(",\n");

    let _ = write!(out, "{inner}\"render_ms\": ");
    write_percentile_json(out, &metrics.render_ms, indent + 2);
    out.push_str(",\n");

    let _ = write!(out, "{inner}\"rtt_ms\": ");
    write_percentile_json(out, &metrics.rtt_ms, indent + 2);
    out.push('\n');

    let _ = write!(out, "{pad}}}");
}

fn write_percentile_json(out: &mut String, pct: &PercentileSummary, indent: usize) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(out, "{inner}\"count\": {},", pct.count);
    let _ = writeln!(out, "{inner}\"min_ms\": {},", format_f64(pct.min_ms));
    let _ = writeln!(out, "{inner}\"mean_ms\": {},", format_f64(pct.mean_ms));
    let _ = writeln!(out, "{inner}\"p50_ms\": {},", format_f64(pct.p50_ms));
    let _ = writeln!(out, "{inner}\"p95_ms\": {},", format_f64(pct.p95_ms));
    let _ = writeln!(out, "{inner}\"p99_ms\": {},", format_f64(pct.p99_ms));
    let _ = writeln!(out, "{inner}\"max_ms\": {}", format_f64(pct.max_ms));
    let _ = write!(out, "{pad}}}");
}

fn write_warnings_json(out: &mut String, warnings: &[String], indent: usize) {
    let pad = " ".repeat(indent);
    let item_pad = " ".repeat(indent + 2);
    let _ = write!(out, "{pad}\"warnings\": [");
    if warnings.is_empty() {
        out.push_str("]\n");
    } else {
        out.push('\n');
        for (idx, warning) in warnings.iter().enumerate() {
            let _ = write!(out, "{item_pad}{}", json_quote(warning));
            if idx + 1 < warnings.len() {
                out.push(',');
            }
            out.push('\n');
        }
        let _ = writeln!(out, "{pad}]");
    }
}

fn write_latency_row(out: &mut String, label: &str, pct: &PercentileSummary) {
    let _ = writeln!(
        out,
        "{label:<10} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
        format_f64(pct.min_ms),
        format_f64(pct.mean_ms),
        format_f64(pct.p50_ms),
        format_f64(pct.p95_ms),
        format_f64(pct.p99_ms)
    );
}
