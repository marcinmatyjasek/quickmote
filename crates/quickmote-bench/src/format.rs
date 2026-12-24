//! Sanitized RFC 8259 JSON and human-readable text formatters for M1 reports.

use std::fmt::Write as _;

use quickmote_capture::M1ScenarioResult;
use quickmote_media::{PercentileSummary, PipelineMetricsSummary};
use quickmote_probe::sanitize::{json_quote, sanitize_text};

use crate::pipeline::PipelineRunReport;
use crate::verify::UbuntuVerificationReport;

/// Formats a finite floating-point number to 3 decimal places, replacing non-finite values
/// (`NaN`, `±Inf`) with `"0.000"` so emitted JSON always complies with RFC 8259.
fn format_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

/// Renders a [`PipelineRunReport`] as pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_pipeline_json(report: &PipelineRunReport) -> String {
    let mut out = String::new();
    write_pipeline_json_object(&mut out, report, 0);
    out.push('\n');
    out
}

pub(crate) fn write_pipeline_json_object(
    out: &mut String,
    report: &PipelineRunReport,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(out, "{inner}\"schema_version\": {},", report.schema_version);
    let _ = writeln!(
        out,
        "{inner}\"platform\": {},",
        json_quote(&report.platform)
    );
    let _ = writeln!(
        out,
        "{inner}\"source_kind\": {},",
        json_quote(&report.source_kind)
    );
    let _ = writeln!(out, "{inner}\"codec\": {},", json_quote(&report.codec));
    let _ = writeln!(
        out,
        "{inner}\"encoder_backend\": {},",
        json_quote(&report.encoder_backend)
    );
    let _ = writeln!(
        out,
        "{inner}\"hardware_accelerated\": {},",
        report.hardware_accelerated
    );
    let _ = writeln!(out, "{inner}\"fallback_used\": {},", report.fallback_used);
    let _ = writeln!(out, "{inner}\"width\": {},", report.width);
    let _ = writeln!(out, "{inner}\"height\": {},", report.height);
    let _ = writeln!(out, "{inner}\"target_fps\": {},", report.target_fps);
    let _ = writeln!(out, "{inner}\"bitrate_kbps\": {},", report.bitrate_kbps);
    let _ = writeln!(
        out,
        "{inner}\"used_restore_token\": {},",
        report.used_restore_token
    );
    let _ = writeln!(
        out,
        "{inner}\"display_picker_shown\": {},",
        report.display_picker_shown
    );
    let _ = writeln!(
        out,
        "{inner}\"valid_annex_b_stream\": {},",
        report.valid_annex_b_stream
    );

    let _ = write!(out, "{inner}\"metrics\": ");
    write_metrics_json(out, &report.metrics, indent + 2);
    out.push_str(",\n");

    let _ = write!(out, "{inner}\"warnings\": [");
    if report.warnings.is_empty() {
        out.push_str("]\n");
    } else {
        out.push('\n');
        let item_pad = " ".repeat(indent + 4);
        for (idx, warning) in report.warnings.iter().enumerate() {
            let _ = write!(out, "{item_pad}{}", json_quote(warning));
            if idx + 1 < report.warnings.len() {
                out.push(',');
            }
            out.push('\n');
        }
        let _ = writeln!(out, "{inner}]");
    }

    let _ = write!(out, "{pad}}}");
}

fn write_metrics_json(out: &mut String, metrics: &PipelineMetricsSummary, indent: usize) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(
        out,
        "{inner}\"frames_submitted\": {},",
        metrics.frames_submitted
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_encoded\": {},",
        metrics.frames_encoded
    );
    let _ = writeln!(
        out,
        "{inner}\"frames_dropped\": {},",
        metrics.frames_dropped
    );
    let _ = writeln!(
        out,
        "{inner}\"drop_rate_percent\": {},",
        format_f64(metrics.drop_rate_percent)
    );
    let _ = writeln!(out, "{inner}\"keyframes\": {},", metrics.keyframes);
    let _ = writeln!(out, "{inner}\"total_bytes\": {},", metrics.total_bytes);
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

    let _ = write!(out, "{inner}\"total_ms\": ");
    write_percentile_json(out, &metrics.total_ms, indent + 2);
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

/// Renders a [`PipelineRunReport`] as a concise, sanitized human-readable benchmark table.
#[must_use]
pub fn render_pipeline_text(report: &PipelineRunReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M1 Capture-to-Encode Benchmark\n");
    out.push_str("========================================\n");
    let _ = writeln!(out, "Platform       : {}", sanitize_text(&report.platform));
    let _ = writeln!(
        out,
        "Source         : {} ({}x{} @ {} fps)",
        sanitize_text(&report.source_kind),
        report.width,
        report.height,
        report.target_fps
    );
    let _ = writeln!(
        out,
        "Encoder        : {} / {} (hardware={}, fallback={})",
        sanitize_text(&report.codec),
        sanitize_text(&report.encoder_backend),
        report.hardware_accelerated,
        report.fallback_used
    );
    let _ = writeln!(
        out,
        "Annex-B Stream : {} (keyframes={}, bytes={})",
        if report.valid_annex_b_stream {
            "VALID"
        } else {
            "INVALID"
        },
        report.metrics.keyframes,
        report.metrics.total_bytes
    );
    let _ = writeln!(
        out,
        "Frames         : submitted={}, encoded={}, dropped={} ({}%)",
        report.metrics.frames_submitted,
        report.metrics.frames_encoded,
        report.metrics.frames_dropped,
        format_f64(report.metrics.drop_rate_percent)
    );
    let _ = writeln!(
        out,
        "Throughput     : {} fps | avg bitrate={} kbps (target={} kbps) | elapsed={} ms",
        format_f64(report.metrics.achieved_fps),
        format_f64(report.metrics.avg_bitrate_kbps),
        report.bitrate_kbps,
        format_f64(report.metrics.elapsed_ms)
    );
    let _ = writeln!(
        out,
        "Portal Meta    : used_restore_token={}, display_picker_shown={}",
        report.used_restore_token, report.display_picker_shown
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
    write_latency_row(&mut out, "Total", &report.metrics.total_ms);

    if !report.warnings.is_empty() {
        out.push_str("\nWarnings\n");
        out.push_str("--------\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", sanitize_text(warning));
        }
    }

    out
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

/// Renders an [`UbuntuVerificationReport`] as pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_ubuntu_verify_json(report: &UbuntuVerificationReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(out, "  \"status\": {},", json_quote(report.status.as_str()));
    let _ = writeln!(out, "  \"platform\": {},", json_quote(&report.platform));
    let _ = writeln!(out, "  \"reason\": {},", json_quote(&report.reason));
    let _ = writeln!(
        out,
        "  \"probe_summary\": {},",
        json_opt_str(report.probe_summary.as_deref())
    );
    let _ = writeln!(
        out,
        "  \"capture_strategy\": {},",
        json_opt_str(report.capture_strategy.as_deref())
    );

    out.push_str("  \"benchmark\": ");
    match &report.benchmark {
        Some(bench) => write_pipeline_json_object(&mut out, bench, 2),
        None => out.push_str("null"),
    }
    out.push_str(",\n");

    out.push_str("  \"matrix\": [");
    if report.matrix.scenarios.is_empty() {
        out.push_str("],\n");
    } else {
        out.push('\n');
        for (idx, scenario) in report.matrix.scenarios.iter().enumerate() {
            write_scenario_json(&mut out, scenario);
            if idx + 1 < report.matrix.scenarios.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }

    let _ = writeln!(
        out,
        "  \"reproducible_command\": {}",
        json_quote(&report.reproducible_command)
    );
    out.push_str("}\n");
    out
}

fn json_opt_str(value: Option<&str>) -> String {
    match value {
        Some(text) => json_quote(text),
        None => "null".to_string(),
    }
}

fn write_scenario_json(out: &mut String, item: &M1ScenarioResult) {
    out.push_str("    {\n");
    let _ = writeln!(
        out,
        "      \"scenario\": {},",
        json_quote(item.scenario.as_str())
    );
    let _ = writeln!(
        out,
        "      \"status\": {},",
        json_quote(item.status.as_str())
    );
    let _ = writeln!(out, "      \"evidence\": {},", json_quote(&item.evidence));
    let _ = writeln!(out, "      \"reason\": {}", json_quote(&item.reason));
    out.push_str("    }");
}

/// Renders an [`UbuntuVerificationReport`] as a concise, sanitized human-readable text report.
#[must_use]
pub fn render_ubuntu_verify_text(report: &UbuntuVerificationReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M1 Ubuntu Verification Report\n");
    out.push_str("=======================================\n");
    let _ = writeln!(out, "Status           : {}", report.status.as_str());
    let _ = writeln!(
        out,
        "Platform         : {}",
        sanitize_text(&report.platform)
    );
    let _ = writeln!(out, "Reason           : {}", sanitize_text(&report.reason));
    if let Some(summary) = &report.probe_summary {
        let _ = writeln!(out, "Probe Summary    : {}", sanitize_text(summary));
    }
    if let Some(strategy) = &report.capture_strategy {
        let _ = writeln!(out, "Capture Strategy : {}", sanitize_text(strategy));
    }
    let _ = writeln!(
        out,
        "Repro Command    : {}",
        sanitize_text(&report.reproducible_command)
    );

    out.push_str("\nM1 Ubuntu Capture Scenario Matrix\n");
    out.push_str("---------------------------------\n");
    for item in &report.matrix.scenarios {
        let _ = writeln!(out, "[{}] {}", item.status.as_str(), item.scenario.as_str());
        if !item.evidence.is_empty() {
            let _ = writeln!(out, "  Evidence : {}", sanitize_text(&item.evidence));
        }
        let _ = writeln!(out, "  Reason   : {}", sanitize_text(&item.reason));
    }

    if let Some(bench) = &report.benchmark {
        out.push('\n');
        out.push_str(&render_pipeline_text(bench));
    }

    out
}
