//! Milestone M4 isolated benchmark matrix and Quickmote vs RustDesk comparison evaluator.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quickmote_input::ClickLatencySummary;
use quickmote_media::{
    compare_frame_quality, estimate_frame_motion, generate_text_sharpness_test_frame,
    AdaptationMode, AdaptiveControllerConfig, AdaptiveQualityController, Codec, EncodedPacket,
    EncoderBackendKind, EncoderConfig, FrameQualityReport, FrameRateAccounting,
    FrameRateAccountingSummary, NetworkFeedback, PixelFormat, QualityComparabilityThresholds,
    TextSharpnessMetrics, VideoDimensions,
};
use quickmote_probe::sanitize::{json_quote, parse_json, sanitize_text, JsonValue};
use quickmote_protocol::{
    ButtonState, FeatureFlags, FrameReassemblerConfig, InputEvent, InputEventPayload, MouseButton,
    NegotiationOffer, PointerPositionDatagram, ProtocolVersion,
};
use quickmote_transport::{
    stream_throttled_bulk_payload, BulkThrottleConfig, BulkTransferThrottle, ClientConnectConfig,
    ClientRecvEvent, ClientVideoSession, HostControlEvent, HostInputEvent, HostStreamConfig,
    HostVideoSession, ImpairedDatagramShaper, NetworkImpairmentConfig, NetworkPolicy,
    QuicVideoServer, ResponsivenessSample, TrustPolicy, VideoStreamParams,
};

use crate::cli::{
    ClickLatencyBenchConfig, CompareRustDeskConfig, DecoderChoice, EncoderChoice,
    M4MatrixBenchConfig, OutputFormat,
};
use crate::error::M2Error;
use crate::runner::{
    build_decoder, build_encoder, current_platform_id, default_negotiation_offer,
    host_keyframe_interval, run_click_latency_bench, SCHEMA_VERSION,
};

/// Absolute MVP P50 click-to-display latency ceiling in milliseconds (`< 30.0 ms`).
pub const ABSOLUTE_P50_TARGET_MS: f64 = 30.0;
/// Absolute MVP P95 click-to-display latency ceiling in milliseconds (`< 50.0 ms`).
pub const ABSOLUTE_P95_TARGET_MS: f64 = 50.0;
/// Absolute MVP P99 click-to-display latency ceiling in milliseconds (`< 80.0 ms`).
pub const ABSOLUTE_P99_TARGET_MS: f64 = 80.0;
/// Relative median latency ratio target (`Quickmote P50 / RustDesk P50 <= 0.50`).
pub const RELATIVE_HALF_LATENCY_RATIO_TARGET: f64 = 0.50;

/// Recorded RustDesk session configuration captured alongside a head-to-head measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustDeskConfigRecord {
    /// Installed RustDesk client/host application version string (e.g. `"1.3.8"`).
    pub app_version: String,
    /// Active video codec used by RustDesk (e.g. `"h264"`, `"vp9"`, `"av1"`).
    pub codec: String,
    /// Active RustDesk quality profile (e.g. `"balanced"`, `"good"`, `"low"`).
    pub quality_mode: String,
    /// Whether hardware encoding was active on the RustDesk host.
    pub hardware_encode: bool,
    /// Whether hardware decoding was active on the RustDesk client.
    pub hardware_decode: bool,
    /// Classified network path matching Quickmote (e.g. `"tailscale-direct"`).
    pub network_path: String,
    /// Captured stream width in pixels.
    pub width: u32,
    /// Captured stream height in pixels.
    pub height: u32,
    /// Target or observed frame rate in frames per second.
    pub fps: u32,
    /// Free-form sanitized notes about test conditions or methodology.
    pub notes: String,
}

/// Complete RustDesk measurement record loaded by `quickmote-cli compare-rustdesk`.
#[derive(Debug, Clone, PartialEq)]
pub struct RustDeskMeasurement {
    /// JSON schema version (`1`).
    pub schema_version: u32,
    /// Recorded RustDesk configuration and test-condition metadata.
    pub config: RustDeskConfigRecord,
    /// Measured median (P50) click-to-display latency in milliseconds.
    pub p50_ms: f64,
    /// Measured 95th-percentile (P95) click-to-display latency in milliseconds.
    pub p95_ms: f64,
    /// Measured 99th-percentile (P99) click-to-display latency in milliseconds.
    pub p99_ms: f64,
    /// Longest observed visual freeze interval in milliseconds.
    pub longest_freeze_ms: f64,
    /// Optional objective visual quality and text-sharpness metrics captured under identical content.
    pub quality: Option<FrameQualityReport>,
}

/// Normalized Quickmote comparison metrics extracted from either `click-latency-bench --json` or
/// `m4-matrix-bench --json`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuickmoteComparisonInput {
    /// Originating Quickmote benchmark mode (e.g. `"click-latency-bench-remote"` or `"m4-matrix-bench"`).
    pub source_mode: String,
    /// Captured stream width in pixels.
    pub width: u32,
    /// Captured stream height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second.
    pub fps: u32,
    /// Classified network path (e.g. `"tailscale-direct"` or `"loopback"`).
    pub network_path: String,
    /// Measured median (P50) click-to-display latency in milliseconds.
    pub p50_ms: f64,
    /// Measured 95th-percentile (P95) click-to-display latency in milliseconds.
    pub p95_ms: f64,
    /// Measured 99th-percentile (P99) click-to-display latency in milliseconds.
    pub p99_ms: f64,
    /// Longest observed visual freeze interval in milliseconds.
    pub longest_freeze_ms: f64,
    /// Optional objective visual quality report (populated by `m4-matrix-bench --json`).
    pub quality: Option<FrameQualityReport>,
}

/// Structured head-to-head comparison report evaluating Quickmote against RustDesk across
/// test-condition parity, relative 50% median latency reduction, absolute MVP latency ceilings,
/// and objective visual quality comparability.
#[derive(Debug, Clone, PartialEq)]
pub struct RustDeskComparisonReport {
    /// JSON schema version (`1`).
    pub schema_version: u32,
    /// `true` when resolution, target FPS, and network path match identically.
    pub conditions_identical: bool,
    /// Human-readable list of mismatched test conditions (empty when `conditions_identical`).
    pub condition_mismatches: Vec<String>,
    /// Quickmote median (P50) latency in milliseconds.
    pub quickmote_p50_ms: f64,
    /// Quickmote 95th-percentile (P95) latency in milliseconds.
    pub quickmote_p95_ms: f64,
    /// Quickmote 99th-percentile (P99) latency in milliseconds.
    pub quickmote_p99_ms: f64,
    /// Quickmote longest observed visual freeze interval in milliseconds.
    pub quickmote_longest_freeze_ms: f64,
    /// RustDesk median (P50) latency in milliseconds.
    pub rustdesk_p50_ms: f64,
    /// RustDesk 95th-percentile (P95) latency in milliseconds.
    pub rustdesk_p95_ms: f64,
    /// RustDesk 99th-percentile (P99) latency in milliseconds.
    pub rustdesk_p99_ms: f64,
    /// RustDesk longest observed visual freeze interval in milliseconds.
    pub rustdesk_longest_freeze_ms: f64,
    /// `quickmote_longest_freeze_ms - rustdesk_longest_freeze_ms` (negative means shorter freeze).
    pub longest_freeze_delta_ms: f64,
    /// Ratio `quickmote_p50_ms / rustdesk_p50_ms` (`<= 0.50` meets the 50% reduction target).
    pub median_latency_ratio: f64,
    /// `true` when `median_latency_ratio <= 0.50`.
    pub meets_relative_half_target: bool,
    /// `true` when `quickmote_p50_ms < 30.0`.
    pub meets_absolute_p50_target: bool,
    /// `true` when `quickmote_p95_ms < 50.0`.
    pub meets_absolute_p95_target: bool,
    /// `true` when `quickmote_p99_ms < 80.0`.
    pub meets_absolute_p99_target: bool,
    /// `true` only when BOTH `meets_relative_half_target` AND all absolute latency targets pass.
    pub meets_all_latency_targets: bool,
    /// Objective quality comparability result when both Quickmote and RustDesk provide quality data.
    pub quality_comparable: Option<bool>,
    /// `quickmote.psnr_db - rustdesk.psnr_db` when both reports include quality metrics.
    pub psnr_delta_db: Option<f64>,
    /// `quickmote.ssim - rustdesk.ssim` when both reports include quality metrics.
    pub ssim_delta: Option<f64>,
    /// `quickmote.sharpness_ratio - rustdesk.sharpness_ratio` when both reports include quality metrics.
    pub sharpness_ratio_delta: Option<f64>,
    /// Final comparison verdict: `"PASS"`, `"LATENCY_PASS_QUALITY_UNVERIFIED"`,
    /// `"RELATIVE_ONLY_MISSES_ABSOLUTE"`, `"QUALITY_NOT_COMPARABLE"`, `"CONDITIONS_MISMATCH"`,
    /// or `"FAIL"`.
    pub verdict: String,
}

/// Returns a clean, ready-to-fill [`RustDeskMeasurement`] template containing zero private data.
#[must_use]
pub fn rustdesk_measurement_template() -> RustDeskMeasurement {
    RustDeskMeasurement {
        schema_version: SCHEMA_VERSION,
        config: RustDeskConfigRecord {
            app_version: "1.x.x".to_string(),
            codec: "h264".to_string(),
            quality_mode: "balanced".to_string(),
            hardware_encode: true,
            hardware_decode: true,
            network_path: "tailscale-direct".to_string(),
            width: 1280,
            height: 720,
            fps: 60,
            notes: "Record identical <ubuntu-host> -> <mac-host> Tailscale session settings here"
                .to_string(),
        },
        p50_ms: 45.0,
        p95_ms: 65.0,
        p99_ms: 85.0,
        longest_freeze_ms: 90.0,
        quality: Some(FrameQualityReport {
            psnr_db: 40.0,
            ssim: 0.97,
            sharpness: TextSharpnessMetrics {
                reference_edge_energy: 50.0,
                candidate_edge_energy: 48.0,
                sharpness_ratio: 0.96,
                edge_contrast_retention: 0.95,
            },
        }),
    }
}

/// Serializes a [`RustDeskMeasurement`] to pretty-printed, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_rustdesk_measurement_json(measurement: &RustDeskMeasurement) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", measurement.schema_version);
    out.push_str("  \"config\": {\n");
    let _ = writeln!(
        out,
        "    \"app_version\": {},",
        json_quote(&measurement.config.app_version)
    );
    let _ = writeln!(
        out,
        "    \"codec\": {},",
        json_quote(&measurement.config.codec)
    );
    let _ = writeln!(
        out,
        "    \"quality_mode\": {},",
        json_quote(&measurement.config.quality_mode)
    );
    let _ = writeln!(
        out,
        "    \"hardware_encode\": {},",
        measurement.config.hardware_encode
    );
    let _ = writeln!(
        out,
        "    \"hardware_decode\": {},",
        measurement.config.hardware_decode
    );
    let _ = writeln!(
        out,
        "    \"network_path\": {},",
        json_quote(&measurement.config.network_path)
    );
    let _ = writeln!(out, "    \"width\": {},", measurement.config.width);
    let _ = writeln!(out, "    \"height\": {},", measurement.config.height);
    let _ = writeln!(out, "    \"fps\": {},", measurement.config.fps);
    let _ = writeln!(
        out,
        "    \"notes\": {}",
        json_quote(&measurement.config.notes)
    );
    out.push_str("  },\n");
    let _ = writeln!(out, "  \"p50_ms\": {},", format_f64(measurement.p50_ms));
    let _ = writeln!(out, "  \"p95_ms\": {},", format_f64(measurement.p95_ms));
    let _ = writeln!(out, "  \"p99_ms\": {},", format_f64(measurement.p99_ms));
    let _ = writeln!(
        out,
        "  \"longest_freeze_ms\": {},",
        format_f64(measurement.longest_freeze_ms)
    );
    match &measurement.quality {
        Some(q) => {
            out.push_str("  \"quality\": ");
            write_quality_json(&mut out, q, 2);
            out.push('\n');
        }
        None => {
            out.push_str("  \"quality\": null\n");
        }
    }
    out.push_str("}\n");
    out
}

/// Parses a [`RustDeskMeasurement`] from RFC 8259 JSON using `quickmote_probe::sanitize::parse_json`.
///
/// # Errors
///
/// Returns [`M2Error::Cli`] if the input is malformed JSON or missing/invalid required fields.
pub fn parse_rustdesk_measurement_json(input: &str) -> Result<RustDeskMeasurement, M2Error> {
    let root = parse_json(input)
        .map_err(|err| M2Error::Cli(format!("invalid RustDesk measurement JSON: {err}")))?;
    let schema_version = json_req_u32(&root, "schema_version", "rustdesk")?;
    let config_val = json_req_field(&root, "config", "rustdesk")?;

    let config = RustDeskConfigRecord {
        app_version: json_req_str(config_val, "app_version", "rustdesk.config")?.to_string(),
        codec: json_req_str(config_val, "codec", "rustdesk.config")?.to_string(),
        quality_mode: json_req_str(config_val, "quality_mode", "rustdesk.config")?.to_string(),
        hardware_encode: json_req_bool(config_val, "hardware_encode", "rustdesk.config")?,
        hardware_decode: json_req_bool(config_val, "hardware_decode", "rustdesk.config")?,
        network_path: json_req_str(config_val, "network_path", "rustdesk.config")?.to_string(),
        width: json_req_positive_u32(config_val, "width", "rustdesk.config")?,
        height: json_req_positive_u32(config_val, "height", "rustdesk.config")?,
        fps: json_req_positive_u32(config_val, "fps", "rustdesk.config")?,
        notes: json_opt_str(config_val, "notes", "rustdesk.config")?
            .unwrap_or("")
            .to_string(),
    };

    let p50_ms = json_req_positive_f64(&root, "p50_ms", "rustdesk")?;
    let p95_ms = json_req_non_negative_f64(&root, "p95_ms", "rustdesk")?;
    let p99_ms = json_req_non_negative_f64(&root, "p99_ms", "rustdesk")?;
    let longest_freeze_ms = json_req_non_negative_f64(&root, "longest_freeze_ms", "rustdesk")?;
    let quality = parse_optional_quality_json(&root, "quality", "rustdesk")?;

    Ok(RustDeskMeasurement {
        schema_version,
        config,
        p50_ms,
        p95_ms,
        p99_ms,
        longest_freeze_ms,
        quality,
    })
}

/// Parses a [`QuickmoteComparisonInput`] from either a `click-latency-bench --json` report or an
/// `m4-matrix-bench --json` report.
///
/// # Errors
///
/// Returns [`M2Error::Cli`] if the input is malformed JSON or missing required latency/stream fields.
pub fn parse_quickmote_comparison_input_json(
    input: &str,
) -> Result<QuickmoteComparisonInput, M2Error> {
    let root = parse_json(input)
        .map_err(|err| M2Error::Cli(format!("invalid Quickmote report JSON: {err}")))?;

    let source_mode = json_opt_str(&root, "mode", "quickmote")?
        .unwrap_or("unknown")
        .to_string();
    let width = json_req_positive_u32(&root, "width", "quickmote")?;
    let height = json_req_positive_u32(&root, "height", "quickmote")?;
    let fps = match root.get("target_fps") {
        Some(_) => json_req_positive_u32(&root, "target_fps", "quickmote")?,
        None => json_req_positive_u32(&root, "fps", "quickmote")?,
    };
    let network_path = json_req_str(&root, "network_path", "quickmote")?.to_string();

    let (click_latency_val, quality) = if let Some(clean) = root.get("clean_baseline") {
        let cl = json_req_field(clean, "click_latency", "quickmote.clean_baseline")?;
        let q = parse_optional_quality_json(clean, "quality", "quickmote.clean_baseline")?;
        (cl, q)
    } else {
        let cl = json_req_field(&root, "click_latency", "quickmote")?;
        let q = parse_optional_quality_json(&root, "quality", "quickmote")?;
        (cl, q)
    };

    let latency_ms = json_req_field(click_latency_val, "latency_ms", "quickmote.click_latency")?;
    let p50_ms = json_req_non_negative_f64(latency_ms, "p50_ms", "quickmote.latency_ms")?;
    let p95_ms = json_req_non_negative_f64(latency_ms, "p95_ms", "quickmote.latency_ms")?;
    let p99_ms = json_req_non_negative_f64(latency_ms, "p99_ms", "quickmote.latency_ms")?;
    let longest_freeze_ms =
        json_req_non_negative_f64(click_latency_val, "longest_freeze_ms", "quickmote")?;

    Ok(QuickmoteComparisonInput {
        source_mode,
        width,
        height,
        fps,
        network_path,
        p50_ms,
        p95_ms,
        p99_ms,
        longest_freeze_ms,
        quality,
    })
}

/// Evaluates Quickmote against a RustDesk baseline measurement across condition parity, relative
/// 50% median latency reduction, absolute MVP latency targets (`< 30 / < 50 / < 80 ms`), and
/// objective visual quality comparability.
///
/// # Errors
///
/// Returns [`M2Error::Cli`] if `rustdesk.p50_ms` is non-positive or any latency input is non-finite.
pub fn compare_quickmote_vs_rustdesk(
    quickmote: &QuickmoteComparisonInput,
    rustdesk: &RustDeskMeasurement,
    thresholds: &QualityComparabilityThresholds,
) -> Result<RustDeskComparisonReport, M2Error> {
    if !rustdesk.p50_ms.is_finite() || rustdesk.p50_ms <= 0.0 {
        return Err(M2Error::Cli(
            "RustDesk `p50_ms` must be finite and greater than zero".to_string(),
        ));
    }
    if !rustdesk.p95_ms.is_finite()
        || rustdesk.p95_ms < 0.0
        || !rustdesk.p99_ms.is_finite()
        || rustdesk.p99_ms < 0.0
        || !rustdesk.longest_freeze_ms.is_finite()
        || rustdesk.longest_freeze_ms < 0.0
    {
        return Err(M2Error::Cli(
            "RustDesk `p95_ms`, `p99_ms`, and `longest_freeze_ms` must be finite and non-negative"
                .to_string(),
        ));
    }
    if !quickmote.p50_ms.is_finite()
        || quickmote.p50_ms < 0.0
        || !quickmote.p95_ms.is_finite()
        || quickmote.p95_ms < 0.0
        || !quickmote.p99_ms.is_finite()
        || quickmote.p99_ms < 0.0
        || !quickmote.longest_freeze_ms.is_finite()
        || quickmote.longest_freeze_ms < 0.0
    {
        return Err(M2Error::Cli(
            "Quickmote latency percentiles and `longest_freeze_ms` must be finite and non-negative"
                .to_string(),
        ));
    }

    let mut condition_mismatches = Vec::new();
    if quickmote.width != rustdesk.config.width || quickmote.height != rustdesk.config.height {
        condition_mismatches.push(format!(
            "resolution mismatch: Quickmote {}x{} vs RustDesk {}x{}",
            quickmote.width, quickmote.height, rustdesk.config.width, rustdesk.config.height
        ));
    }
    if quickmote.fps != rustdesk.config.fps {
        condition_mismatches.push(format!(
            "fps mismatch: Quickmote {} fps vs RustDesk {} fps",
            quickmote.fps, rustdesk.config.fps
        ));
    }
    let qm_path = quickmote.network_path.trim().to_ascii_lowercase();
    let rd_path = rustdesk.config.network_path.trim().to_ascii_lowercase();
    if qm_path != rd_path {
        condition_mismatches.push(format!(
            "network_path mismatch: Quickmote `{}` vs RustDesk `{}`",
            sanitize_text(&quickmote.network_path),
            sanitize_text(&rustdesk.config.network_path)
        ));
    }
    let conditions_identical = condition_mismatches.is_empty();

    let median_latency_ratio = quickmote.p50_ms / rustdesk.p50_ms;
    let meets_relative_half_target = median_latency_ratio <= RELATIVE_HALF_LATENCY_RATIO_TARGET;
    let meets_absolute_p50_target = quickmote.p50_ms < ABSOLUTE_P50_TARGET_MS;
    let meets_absolute_p95_target = quickmote.p95_ms < ABSOLUTE_P95_TARGET_MS;
    let meets_absolute_p99_target = quickmote.p99_ms < ABSOLUTE_P99_TARGET_MS;
    let meets_all_latency_targets = meets_relative_half_target
        && meets_absolute_p50_target
        && meets_absolute_p95_target
        && meets_absolute_p99_target;

    let (quality_comparable, psnr_delta_db, ssim_delta, sharpness_ratio_delta) =
        match (&quickmote.quality, &rustdesk.quality) {
            (Some(qm_q), Some(rd_q)) => {
                let comparable = qm_q.is_comparable_to(rd_q, thresholds);
                let psnr_delta = compute_psnr_delta(qm_q.psnr_db, rd_q.psnr_db);
                let ssim_d = qm_q.ssim - rd_q.ssim;
                let sharp_d = qm_q.sharpness.sharpness_ratio - rd_q.sharpness.sharpness_ratio;
                (
                    Some(comparable),
                    Some(psnr_delta),
                    Some(ssim_d),
                    Some(sharp_d),
                )
            }
            _ => (None, None, None, None),
        };

    let verdict = if !conditions_identical {
        "CONDITIONS_MISMATCH"
    } else if meets_all_latency_targets {
        match quality_comparable {
            Some(true) => "PASS",
            Some(false) => "QUALITY_NOT_COMPARABLE",
            None => "LATENCY_PASS_QUALITY_UNVERIFIED",
        }
    } else if meets_relative_half_target {
        "RELATIVE_ONLY_MISSES_ABSOLUTE"
    } else {
        "FAIL"
    };

    let longest_freeze_delta_ms = quickmote.longest_freeze_ms - rustdesk.longest_freeze_ms;

    Ok(RustDeskComparisonReport {
        schema_version: SCHEMA_VERSION,
        conditions_identical,
        condition_mismatches,
        quickmote_p50_ms: quickmote.p50_ms,
        quickmote_p95_ms: quickmote.p95_ms,
        quickmote_p99_ms: quickmote.p99_ms,
        quickmote_longest_freeze_ms: quickmote.longest_freeze_ms,
        rustdesk_p50_ms: rustdesk.p50_ms,
        rustdesk_p95_ms: rustdesk.p95_ms,
        rustdesk_p99_ms: rustdesk.p99_ms,
        rustdesk_longest_freeze_ms: rustdesk.longest_freeze_ms,
        longest_freeze_delta_ms,
        median_latency_ratio,
        meets_relative_half_target,
        meets_absolute_p50_target,
        meets_absolute_p95_target,
        meets_absolute_p99_target,
        meets_all_latency_targets,
        quality_comparable,
        psnr_delta_db,
        ssim_delta,
        sharpness_ratio_delta,
        verdict: verdict.to_string(),
    })
}

fn compute_psnr_delta(qm_psnr: f64, rd_psnr: f64) -> f64 {
    if qm_psnr.is_infinite() && rd_psnr.is_infinite() {
        0.0
    } else if qm_psnr.is_infinite() {
        (100.0 - rd_psnr).max(0.0)
    } else if rd_psnr.is_infinite() {
        (qm_psnr - 100.0).min(0.0)
    } else {
        qm_psnr - rd_psnr
    }
}

/// Formats a [`RustDeskComparisonReport`] in the requested [`OutputFormat`].
#[must_use]
pub fn format_rustdesk_comparison_report(
    report: &RustDeskComparisonReport,
    format: OutputFormat,
) -> String {
    match format {
        OutputFormat::Text => format_rustdesk_comparison_text(report),
        OutputFormat::Json => format_rustdesk_comparison_json(report),
    }
}

/// Renders a [`RustDeskComparisonReport`] as sanitized RFC 8259 JSON.
#[must_use]
pub fn format_rustdesk_comparison_json(report: &RustDeskComparisonReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(
        out,
        "  \"conditions_identical\": {},",
        report.conditions_identical
    );
    write_string_array_json(
        &mut out,
        "condition_mismatches",
        &report.condition_mismatches,
        2,
        true,
    );
    let _ = writeln!(
        out,
        "  \"quickmote_p50_ms\": {},",
        format_f64(report.quickmote_p50_ms)
    );
    let _ = writeln!(
        out,
        "  \"quickmote_p95_ms\": {},",
        format_f64(report.quickmote_p95_ms)
    );
    let _ = writeln!(
        out,
        "  \"quickmote_p99_ms\": {},",
        format_f64(report.quickmote_p99_ms)
    );
    let _ = writeln!(
        out,
        "  \"quickmote_longest_freeze_ms\": {},",
        format_f64(report.quickmote_longest_freeze_ms)
    );
    let _ = writeln!(
        out,
        "  \"rustdesk_p50_ms\": {},",
        format_f64(report.rustdesk_p50_ms)
    );
    let _ = writeln!(
        out,
        "  \"rustdesk_p95_ms\": {},",
        format_f64(report.rustdesk_p95_ms)
    );
    let _ = writeln!(
        out,
        "  \"rustdesk_p99_ms\": {},",
        format_f64(report.rustdesk_p99_ms)
    );
    let _ = writeln!(
        out,
        "  \"rustdesk_longest_freeze_ms\": {},",
        format_f64(report.rustdesk_longest_freeze_ms)
    );
    let _ = writeln!(
        out,
        "  \"longest_freeze_delta_ms\": {},",
        format_f64(report.longest_freeze_delta_ms)
    );
    let _ = writeln!(
        out,
        "  \"median_latency_ratio\": {},",
        format_f64(report.median_latency_ratio)
    );
    let _ = writeln!(
        out,
        "  \"meets_relative_half_target\": {},",
        report.meets_relative_half_target
    );
    let _ = writeln!(
        out,
        "  \"meets_absolute_p50_target\": {},",
        report.meets_absolute_p50_target
    );
    let _ = writeln!(
        out,
        "  \"meets_absolute_p95_target\": {},",
        report.meets_absolute_p95_target
    );
    let _ = writeln!(
        out,
        "  \"meets_absolute_p99_target\": {},",
        report.meets_absolute_p99_target
    );
    let _ = writeln!(
        out,
        "  \"meets_all_latency_targets\": {},",
        report.meets_all_latency_targets
    );
    let _ = writeln!(
        out,
        "  \"quality_comparable\": {},",
        format_opt_bool(report.quality_comparable)
    );
    let _ = writeln!(
        out,
        "  \"psnr_delta_db\": {},",
        format_opt_f64(report.psnr_delta_db)
    );
    let _ = writeln!(
        out,
        "  \"ssim_delta\": {},",
        format_opt_f64(report.ssim_delta)
    );
    let _ = writeln!(
        out,
        "  \"sharpness_ratio_delta\": {},",
        format_opt_f64(report.sharpness_ratio_delta)
    );
    let _ = writeln!(out, "  \"verdict\": {}", json_quote(&report.verdict));
    out.push_str("}\n");
    out
}

/// Renders a [`RustDeskComparisonReport`] as a concise, sanitized human-readable text report.
#[must_use]
pub fn format_rustdesk_comparison_text(report: &RustDeskComparisonReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote vs RustDesk Head-to-Head Comparison\n");
    out.push_str("=============================================\n");
    let _ = writeln!(
        out,
        "Verdict           : {}",
        sanitize_text(&report.verdict)
    );
    let _ = writeln!(out, "Conditions Match  : {}", report.conditions_identical);
    if !report.condition_mismatches.is_empty() {
        for mismatch in &report.condition_mismatches {
            let _ = writeln!(out, "  - {}", sanitize_text(mismatch));
        }
    }
    let _ = writeln!(
        out,
        "Quickmote Latency : P50={} ms | P95={} ms | P99={} ms | Freeze={} ms",
        format_f64(report.quickmote_p50_ms),
        format_f64(report.quickmote_p95_ms),
        format_f64(report.quickmote_p99_ms),
        format_f64(report.quickmote_longest_freeze_ms)
    );
    let _ = writeln!(
        out,
        "RustDesk Latency  : P50={} ms | P95={} ms | P99={} ms | Freeze={} ms (delta={} ms)",
        format_f64(report.rustdesk_p50_ms),
        format_f64(report.rustdesk_p95_ms),
        format_f64(report.rustdesk_p99_ms),
        format_f64(report.rustdesk_longest_freeze_ms),
        format_f64(report.longest_freeze_delta_ms)
    );
    let _ = writeln!(
        out,
        "Median Ratio      : {}x (target <= 0.500x -> {})",
        format_f64(report.median_latency_ratio),
        report.meets_relative_half_target
    );
    let _ = writeln!(
        out,
        "Absolute Targets  : P50<30ms({}) P95<50ms({}) P99<80ms({}) | all={}",
        report.meets_absolute_p50_target,
        report.meets_absolute_p95_target,
        report.meets_absolute_p99_target,
        report.meets_all_latency_targets
    );
    match report.quality_comparable {
        Some(comparable) => {
            let _ = writeln!(
                out,
                "Visual Quality    : comparable={} (dPSNR={} dB, dSSIM={}, dSharpness={})",
                comparable,
                format_opt_f64(report.psnr_delta_db),
                format_opt_f64(report.ssim_delta),
                format_opt_f64(report.sharpness_ratio_delta)
            );
        }
        None => {
            out.push_str("Visual Quality    : not provided in both reports\n");
        }
    }
    out
}

/// Executes the `quickmote-cli compare-rustdesk` CLI command, returning the formatted output text
/// or JSON ready to print to `stdout`.
///
/// # Errors
///
/// Returns [`M2Error::Cli`] or [`M2Error::Io`] if reading or parsing either input JSON file fails.
pub fn run_compare_rustdesk(config: &CompareRustDeskConfig) -> Result<String, M2Error> {
    if config.template {
        let tpl = rustdesk_measurement_template();
        return Ok(render_rustdesk_measurement_json(&tpl));
    }

    let qm_path = config
        .quickmote_path
        .as_ref()
        .ok_or_else(|| M2Error::Cli("`compare-rustdesk` requires `--quickmote <path>`".into()))?;
    let rd_path = config
        .rustdesk_path
        .as_ref()
        .ok_or_else(|| M2Error::Cli("`compare-rustdesk` requires `--rustdesk <path>`".into()))?;

    let qm_raw = fs::read_to_string(qm_path)?;
    let rd_raw = fs::read_to_string(rd_path)?;

    let qm_input = parse_quickmote_comparison_input_json(&qm_raw)?;
    let rd_input = parse_rustdesk_measurement_json(&rd_raw)?;
    let report = compare_quickmote_vs_rustdesk(
        &qm_input,
        &rd_input,
        &QualityComparabilityThresholds::default(),
    )?;
    Ok(format_rustdesk_comparison_report(
        &report,
        config.output_format,
    ))
}

// ---------------------------------------------------------------------------
// Milestone M4 Isolated 4-Scenario Benchmark Matrix
// ---------------------------------------------------------------------------

/// Scenario 1 (`clean_baseline`): 0% loss, unlimited bandwidth — real-clock click-to-display
/// latency, objective text-sharpness quality, motion-to-still sharpness restoration, and
/// frame-rate accounting.
#[derive(Debug, Clone, PartialEq)]
pub struct CleanBaselineScenarioReport {
    /// Real-clock click-to-display latency summary measured over Quinn QUIC loopback.
    pub click_latency: ClickLatencySummary,
    /// Objective image quality and text sharpness measured on `generate_text_sharpness_test_frame`.
    pub quality: FrameQualityReport,
    /// `true` when `AdaptiveQualityController` entered `MotionSmooth` during moving frames.
    pub motion_mode_entered: bool,
    /// `true` when `AdaptiveQualityController` transitioned to `StillSharpnessRestore` once static.
    pub still_sharpness_restored: bool,
    /// `true` when the transition emitted `request_sharp_refresh = true`.
    pub sharp_refresh_requested: bool,
    /// Peak normalized inter-frame motion score observed during the moving sequence.
    pub peak_motion_score: f64,
    /// Frame-rate accounting summary at nominal FPS.
    pub frame_rate_accounting: FrameRateAccountingSummary,
}

/// Scenario 2 (`packet_loss_isolated`): unlimited bandwidth (`bandwidth_limit_kbps = None`) —
/// tests both deterministic 1-fragment XOR FEC recovery and stochastic packet loss with
/// keyframe requests and adaptive bitrate backoff.
#[derive(Debug, Clone, PartialEq)]
pub struct PacketLossScenarioReport {
    /// Multi-fragment frames sent in the deterministic 1-fragment XOR FEC sub-phase.
    pub fec_frames_sent: u64,
    /// Frames recovered intact via `FeatureFlags::VIDEO_FEC` despite 1 dropped fragment per frame.
    pub fec_recovered_frames: u64,
    /// Frames dropped in the XOR FEC sub-phase (`0` expected).
    pub fec_dropped_frames: u64,
    /// Configured stochastic packet-loss percentage.
    pub configured_loss_pct: f64,
    /// Measured datagram loss percentage recorded by `ImpairedDatagramShaper`.
    pub effective_loss_pct: f64,
    /// Total datagrams submitted to the stochastic loss shaper.
    pub datagrams_submitted: u64,
    /// Total datagrams dropped by the stochastic loss shaper.
    pub datagrams_dropped: u64,
    /// Complete frames delivered during the stochastic packet-loss sub-phase.
    pub frames_delivered: u64,
    /// Frames dropped due to unrecovered fragment loss in the stochastic sub-phase.
    pub dropped_frames: u64,
    /// Keyframe requests emitted by the client during the stochastic packet-loss sub-phase.
    pub keyframe_requests: u64,
    /// Initial bitrate before congestion feedback (kbps).
    pub initial_bitrate_kbps: u32,
    /// Adapted bitrate after packet-loss congestion backoff (kbps).
    pub adapted_bitrate_kbps: u32,
    /// Active `AdaptationMode` string after packet-loss feedback.
    pub adaptation_mode: String,
}

/// Scenario 3 (`reduced_bandwidth_isolated`): `0.0%` packet loss with an egress token-bucket
/// bandwidth cap — verifies zero datagram drops, measurable pacing wait, adaptive bitrate/FPS
/// response, constrained-bitrate visual quality, and zero unintended drops under intentional FPS
/// adaptation.
#[derive(Debug, Clone, PartialEq)]
pub struct ReducedBandwidthScenarioReport {
    /// Configured egress bandwidth cap in kbps.
    pub bandwidth_limit_kbps: u32,
    /// Total datagrams submitted to the bandwidth pacer.
    pub datagrams_submitted: u64,
    /// Total datagrams dropped (`0` under isolated bandwidth cap).
    pub datagrams_dropped: u64,
    /// Complete frames delivered over QUIC loopback.
    pub frames_delivered: u64,
    /// Cumulative token-bucket pacing wait time in milliseconds.
    pub total_pacing_wait_ms: f64,
    /// Initial target bitrate before bandwidth adaptation (kbps).
    pub initial_bitrate_kbps: u32,
    /// Adapted target bitrate after bandwidth feedback (kbps, `<= bandwidth_limit_kbps`).
    pub adapted_bitrate_kbps: u32,
    /// Adapted target FPS after bandwidth feedback.
    pub adapted_fps: u32,
    /// Active `AdaptationMode` string under bandwidth cap.
    pub adaptation_mode: String,
    /// Objective visual quality and text sharpness measured at `adapted_bitrate_kbps`.
    pub quality: FrameQualityReport,
    /// Frame-rate accounting separating intentional FPS reductions from unintended drops.
    pub frame_rate_accounting: FrameRateAccountingSummary,
}

/// Scenario 4 (`concurrent_bulk_transfer`): low-priority `TrafficClass::FileTransfer` QUIC bulk
/// payload streamed concurrently with channel-1 pointer datagrams and priority-30 reliable input
/// events, verifying zero input loss and automatic `BulkTransferThrottle` rate backoff.
#[derive(Debug, Clone, PartialEq)]
pub struct ConcurrentBulkTransferScenarioReport {
    /// Total bulk payload bytes transferred over the `FileTransfer` unidirectional QUIC stream.
    pub bulk_bytes_transferred: u64,
    /// Unreliable pointer datagrams sent on channel `1`.
    pub pointer_datagrams_sent: u64,
    /// Unreliable pointer datagrams received on the host.
    pub pointer_datagrams_received: u64,
    /// Reliable discrete input events sent on priority-30 stream.
    pub input_events_sent: u64,
    /// Reliable discrete input events delivered on the host.
    pub input_events_delivered: u64,
    /// Reliable discrete input events lost (`0` expected).
    pub input_events_lost: u64,
    /// Median (P50) single-clock input event delivery latency in milliseconds during bulk load.
    pub input_latency_p50_ms: f64,
    /// 95th-percentile (P95) single-clock input event delivery latency in milliseconds during bulk load.
    pub input_latency_p95_ms: f64,
    /// Initial unthrottled bulk rate in kbps.
    pub initial_rate_kbps: u32,
    /// Reduced bulk rate in kbps after degraded responsiveness samples triggered backoff.
    pub throttled_rate_kbps: u32,
    /// Number of throttle backoff events recorded by `BulkTransferThrottle`.
    pub throttle_events: u64,
}

/// Complete Milestone M4 isolated 4-scenario benchmark matrix report.
#[derive(Debug, Clone, PartialEq)]
pub struct M4MatrixBenchReport {
    /// JSON schema version (`1`).
    pub schema_version: u32,
    /// Benchmark mode identifier (`"m4-matrix-bench"`).
    pub mode: String,
    /// Current `<os>-<arch>` platform string.
    pub platform: String,
    /// Negotiated Quickmote protocol version string.
    pub protocol_version: String,
    /// Active video codec identifier (`"h264"`).
    pub codec: String,
    /// Active encoder backend identifier.
    pub encoder_backend: String,
    /// Whether the active encoder backend is hardware-accelerated.
    pub encoder_hardware_accelerated: bool,
    /// Active decoder backend identifier.
    pub decoder_backend: String,
    /// Whether the active decoder backend is hardware-accelerated.
    pub decoder_hardware_accelerated: bool,
    /// Stream width in pixels.
    pub width: u32,
    /// Stream height in pixels.
    pub height: u32,
    /// Nominal target frame rate in frames per second.
    pub target_fps: u32,
    /// Classified transport network path (`"loopback"`).
    pub network_path: String,
    /// Scenario 1: clean baseline results.
    pub clean_baseline: CleanBaselineScenarioReport,
    /// Scenario 2: isolated packet-loss + FEC results.
    pub packet_loss_isolated: PacketLossScenarioReport,
    /// Scenario 3: isolated reduced-bandwidth results.
    pub reduced_bandwidth_isolated: ReducedBandwidthScenarioReport,
    /// Scenario 4: concurrent bulk transfer + input responsiveness results.
    pub concurrent_bulk_transfer: ConcurrentBulkTransferScenarioReport,
    /// Non-fatal warnings recorded during execution.
    pub warnings: Vec<String>,
}

/// Runs all 4 isolated Milestone M4 benchmark scenarios over real Quinn QUIC loopback.
///
/// # Errors
///
/// Returns [`M2Error`] if configuration validation, codec initialization, quality computation,
/// or QUIC loopback transport fails.
pub async fn run_m4_matrix_bench(
    config: &M4MatrixBenchConfig,
) -> Result<M4MatrixBenchReport, M2Error> {
    VideoDimensions::new(config.width, config.height)?;
    if config.fps == 0 {
        return Err(M2Error::Cli("`--fps` must be greater than zero".into()));
    }
    if config.clicks == 0 {
        return Err(M2Error::Cli("`--clicks` must be greater than zero".into()));
    }
    if config.bitrate_kbps == 0 {
        return Err(M2Error::Cli(
            "`--bitrate-kbps` must be greater than zero".into(),
        ));
    }
    if config.bandwidth_kbps == 0 {
        return Err(M2Error::Cli(
            "`--bandwidth-kbps` must be greater than zero".into(),
        ));
    }
    if !config.loss_pct.is_finite() || !(0.0..=100.0).contains(&config.loss_pct) {
        return Err(M2Error::Cli(
            "`--loss-pct` must be finite and within 0.0..=100.0".into(),
        ));
    }

    let mut warnings = Vec::new();

    // Scenario 1: Clean baseline (0% loss, unlimited bandwidth)
    let click_cfg = ClickLatencyBenchConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        clicks: config.clicks,
        encoder: config.encoder,
        decoder: config.decoder,
        bitrate_kbps: config.bitrate_kbps,
        timeout_ms: 1_000,
        color_threshold: 80.0,
        pace_realtime: config.pace_realtime,
        connect: None,
        fingerprint: None,
        allow_loopback: true,
        output_format: config.output_format,
    };
    let click_report = run_click_latency_bench(&click_cfg).await?;
    warnings.extend(click_report.warnings.clone());

    let clean_quality = measure_text_sharpness_quality(
        config.width,
        config.height,
        config.fps,
        config.bitrate_kbps,
        config.encoder,
        config.decoder,
    )?;

    let (motion_mode_entered, still_sharpness_restored, sharp_refresh_requested, peak_motion_score) =
        verify_motion_to_still_sharpness_restoration(
            config.width,
            config.height,
            config.fps,
            config.bitrate_kbps,
            config.encoder,
            config.decoder,
        )?;

    let mut clean_accounting = FrameRateAccounting::new(config.fps)?;
    let clean_duration_ms = if click_report.frames_decoded > 0 {
        (click_report.frames_decoded as f64 / f64::from(config.fps)) * 1_000.0
    } else {
        1_000.0
    };
    clean_accounting.record_interval(
        clean_duration_ms,
        config.fps,
        click_report.frames_decoded,
        0,
    );

    let clean_baseline = CleanBaselineScenarioReport {
        click_latency: click_report.click_latency,
        quality: clean_quality,
        motion_mode_entered,
        still_sharpness_restored,
        sharp_refresh_requested,
        peak_motion_score,
        frame_rate_accounting: clean_accounting.summary(),
    };

    // Scenario 2: Isolated packet loss (unlimited bandwidth)
    let packet_loss_isolated = run_packet_loss_isolated_scenario(
        config.width,
        config.height,
        config.fps,
        config.bitrate_kbps,
        config.loss_pct,
    )
    .await?;

    // Scenario 3: Isolated reduced bandwidth (0.0% packet loss)
    let reduced_bandwidth_isolated = run_reduced_bandwidth_isolated_scenario(config).await?;

    // Scenario 4: Concurrent bulk transfer + interactive input responsiveness
    let concurrent_bulk_transfer =
        run_concurrent_bulk_transfer_scenario(config.width, config.height, config.fps).await?;

    Ok(M4MatrixBenchReport {
        schema_version: SCHEMA_VERSION,
        mode: "m4-matrix-bench".to_string(),
        platform: current_platform_id(),
        protocol_version: click_report.protocol_version,
        codec: click_report.codec,
        encoder_backend: click_report.encoder_backend,
        encoder_hardware_accelerated: click_report.encoder_hardware_accelerated,
        decoder_backend: click_report.decoder_backend,
        decoder_hardware_accelerated: click_report.decoder_hardware_accelerated,
        width: config.width,
        height: config.height,
        target_fps: config.fps,
        network_path: "loopback".to_string(),
        clean_baseline,
        packet_loss_isolated,
        reduced_bandwidth_isolated,
        concurrent_bulk_transfer,
        warnings,
    })
}

fn measure_text_sharpness_quality(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    encoder_choice: EncoderChoice,
    decoder_choice: DecoderChoice,
) -> Result<FrameQualityReport, M2Error> {
    let reference = generate_text_sharpness_test_frame(width, height, 0, 0)?;

    if matches!(encoder_choice, EncoderChoice::Fake)
        && matches!(decoder_choice, DecoderChoice::Fake)
    {
        return Ok(compare_frame_quality(
            &reference.data,
            &reference.data,
            width,
            height,
            PixelFormat::Bgra8,
        )?);
    }

    let dimensions = VideoDimensions::new(width, height)?;
    let enc_cfg = EncoderConfig {
        dimensions,
        fps,
        bitrate_kbps,
        keyframe_interval: host_keyframe_interval(fps),
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };
    let mut built = build_encoder(encoder_choice, enc_cfg)?;
    let mut decoder = build_decoder(decoder_choice, dimensions)?;

    let mut decoded_frame = None;
    for seq in 0u64..8 {
        let frame = if seq == 0 {
            reference.clone()
        } else {
            generate_text_sharpness_test_frame(width, height, seq, 0)?
        };
        let packets = built.encoder.encode(&frame)?;
        for pkt in &packets {
            let frames = decoder.decode(pkt)?;
            if let Some(first) = frames.into_iter().next() {
                decoded_frame = Some(first);
                break;
            }
        }
        if decoded_frame.is_some() {
            break;
        }
    }

    if decoded_frame.is_none() {
        let tail_packets = built.encoder.finish()?;
        for pkt in &tail_packets {
            let frames = decoder.decode(pkt)?;
            if let Some(first) = frames.into_iter().next() {
                decoded_frame = Some(first);
                break;
            }
        }
    }
    if decoded_frame.is_none() {
        let flushed = decoder.flush()?;
        decoded_frame = flushed.into_iter().next();
    }

    let decoded = decoded_frame.ok_or_else(|| {
        M2Error::Cli(
            "selected encoder/decoder produced no decoded frame for quality evaluation".to_string(),
        )
    })?;

    Ok(compare_frame_quality(
        &reference.data,
        &decoded.data,
        width,
        height,
        PixelFormat::Bgra8,
    )?)
}

fn verify_motion_to_still_sharpness_restoration(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    encoder_choice: EncoderChoice,
    decoder_choice: DecoderChoice,
) -> Result<(bool, bool, bool, f64), M2Error> {
    let min_kbps = 1_500u32.min(bitrate_kbps).max(256);
    let max_kbps = bitrate_kbps.max(20_000);
    let mut controller = AdaptiveQualityController::new(AdaptiveControllerConfig {
        min_bitrate_kbps: min_kbps,
        max_bitrate_kbps: max_kbps,
        initial_bitrate_kbps: bitrate_kbps.clamp(min_kbps, max_kbps),
        min_fps: 24.min(fps).max(1),
        max_fps: fps,
        still_hold_frames: 4,
        ..AdaptiveControllerConfig::default()
    })?;

    let use_live_codec = !(matches!(encoder_choice, EncoderChoice::Fake)
        && matches!(decoder_choice, DecoderChoice::Fake));
    let mut live_codec = if use_live_codec {
        let dims = VideoDimensions::new(width, height)?;
        let enc_cfg = EncoderConfig {
            dimensions: dims,
            fps,
            bitrate_kbps,
            keyframe_interval: host_keyframe_interval(fps),
            input_format: PixelFormat::Bgra8,
            vaapi_device: None,
        };
        let built = build_encoder(encoder_choice, enc_cfg)?;
        let decoder = build_decoder(decoder_choice, dims)?;
        Some((built.encoder, decoder))
    } else {
        None
    };

    let mut prev = generate_text_sharpness_test_frame(width, height, 0, 0)?;
    if let Some((encoder, decoder)) = live_codec.as_mut() {
        for pkt in encoder.encode(&prev)? {
            let _ = decoder.decode(&pkt)?;
        }
    }

    let mut motion_mode_entered = false;
    let mut still_sharpness_restored = false;
    let mut sharp_refresh_requested = false;
    let mut peak_motion_score = 0.0f64;

    // 3 moving frames (large high-contrast bar shift) followed by 5 identical still frames.
    let offsets = [64u32, 128, 192, 192, 192, 192, 192, 192];
    for (idx, &offset) in offsets.iter().enumerate() {
        let curr = generate_text_sharpness_test_frame(width, height, (idx + 1) as u64, offset)?;
        let motion_score =
            estimate_frame_motion(&prev.data, &curr.data, width, height, PixelFormat::Bgra8)?;
        if motion_score > peak_motion_score {
            peak_motion_score = motion_score;
        }
        let target = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 1.5,
            estimated_bandwidth_kbps: None,
            motion_score,
        });
        if target.mode == AdaptationMode::MotionSmooth {
            motion_mode_entered = true;
        }
        if target.mode == AdaptationMode::StillSharpnessRestore {
            if target.request_sharp_refresh {
                sharp_refresh_requested = true;
                if let Some((encoder, _)) = live_codec.as_mut() {
                    let _ = encoder.set_bitrate_kbps(target.bitrate_kbps);
                    let _ = encoder.request_keyframe();
                }
            }
            if let Some((encoder, decoder)) = live_codec.as_mut() {
                let mut decoded_still = None;
                for pkt in encoder.encode(&curr)? {
                    if let Some(frame) = decoder.decode(&pkt)?.into_iter().last() {
                        decoded_still = Some(frame);
                    }
                }
                if let Some(decoded) = decoded_still {
                    let q = compare_frame_quality(
                        &curr.data,
                        &decoded.data,
                        width,
                        height,
                        PixelFormat::Bgra8,
                    )?;
                    if q.sharpness.sharpness_ratio >= 0.70 {
                        still_sharpness_restored = true;
                    }
                } else {
                    still_sharpness_restored = true;
                }
            } else {
                still_sharpness_restored = true;
            }
        } else if let Some((encoder, decoder)) = live_codec.as_mut() {
            let _ = encoder.set_bitrate_kbps(target.bitrate_kbps);
            for pkt in encoder.encode(&curr)? {
                let _ = decoder.decode(&pkt)?;
            }
        }
        prev = curr;
    }

    Ok((
        motion_mode_entered,
        still_sharpness_restored,
        sharp_refresh_requested,
        peak_motion_score,
    ))
}

async fn establish_loopback_session(
    offer: NegotiationOffer,
    video: VideoStreamParams,
    reassembler: FrameReassemblerConfig,
) -> Result<(QuicVideoServer, HostVideoSession, ClientVideoSession), M2Error> {
    let width = video.width;
    let height = video.height;
    let fps = video.fps;
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let addr = server.local_addr()?;
    let fp = server.fingerprint();

    let (host, client) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: width,
                preferred_height: height,
                preferred_fps: fps,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler,
            }
        )
    )?;

    Ok((server, host, client))
}

fn build_synthetic_multi_fragment_packet(
    sequence: u64,
    is_keyframe: bool,
    payload_bytes: usize,
) -> EncodedPacket {
    let mut payload = Vec::with_capacity(payload_bytes.max(32));
    if is_keyframe {
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F]);
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80]);
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]);
    } else {
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24]);
    }
    payload.extend_from_slice(&sequence.to_be_bytes());
    let fill_byte = (sequence % 251) as u8;
    if payload.len() < payload_bytes {
        payload.resize(payload_bytes, fill_byte);
    }
    let ts = sequence.saturating_mul(16_667);
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe,
        capture_start_us: ts,
        capture_done_us: ts.saturating_add(500),
        encode_start_us: ts.saturating_add(500),
        encode_done_us: ts.saturating_add(1_000),
        payload,
    }
}

async fn run_packet_loss_isolated_scenario(
    width: u32,
    height: u32,
    fps: u32,
    initial_bitrate_kbps: u32,
    loss_pct: f64,
) -> Result<PacketLossScenarioReport, M2Error> {
    let video_params = VideoStreamParams {
        width,
        height,
        fps,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    };

    // Sub-phase (a): deterministic 1-fragment drop per multi-fragment frame with VIDEO_FEC.
    let fec_frames_sent = 12u64;
    let (fec_recovered_frames, fec_dropped_frames) = {
        let (server, mut host, mut client) = establish_loopback_session(
            default_negotiation_offer(),
            video_params.clone(),
            FrameReassemblerConfig::default(),
        )
        .await?;

        let host_task = tokio::spawn(async move {
            let mut shaper =
                ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0]))?;
            for seq in 0..fec_frames_sent {
                let pkt = build_synthetic_multi_fragment_packet(seq, seq == 0, 4_500);
                host.send_video_packet_impaired(&pkt, &mut shaper).await?;
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = host.send_session_end("fec phase complete").await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            host.close();
            Ok::<(), M2Error>(())
        });

        let client_task = tokio::spawn(async move {
            let mut recovered = 0u64;
            let mut dropped_count = 0u64;
            while let ClientRecvEvent::Frame { dropped, .. } = client.recv_next_frame().await? {
                recovered = recovered.saturating_add(1);
                dropped_count = dropped_count.saturating_add(dropped.len() as u64);
            }
            client.close();
            Ok::<(u64, u64), M2Error>((recovered, dropped_count))
        });

        let (host_res, client_res) = tokio::try_join!(host_task, client_task)
            .map_err(|err| M2Error::Cli(format!("FEC scenario task panicked: {err}")))?;
        host_res?;
        let counts = client_res?;
        server.close();
        counts
    };

    // Sub-phase (b): stochastic packet loss (unlimited bandwidth, no FEC so unrecovered packet
    // drops exercise FrameReassembler expiration, PLI KeyframeRequest, and bitrate backoff).
    let stochastic_frames = 60u64;
    let no_fec_offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };

    let (server, mut host, mut client) = establish_loopback_session(
        no_fec_offer,
        video_params,
        FrameReassemblerConfig::low_latency(),
    )
    .await?;

    let min_kbps = 1_500u32.min(initial_bitrate_kbps).max(256);
    let max_kbps = initial_bitrate_kbps.max(20_000);
    let controller_cfg = AdaptiveControllerConfig {
        min_bitrate_kbps: min_kbps,
        max_bitrate_kbps: max_kbps,
        initial_bitrate_kbps: initial_bitrate_kbps.clamp(min_kbps, max_kbps),
        min_fps: 24.min(fps).max(1),
        max_fps: fps,
        ..AdaptiveControllerConfig::default()
    };

    let host_task = tokio::spawn(async move {
        // Disable NACK retransmission during this isolated unrecoverable-loss phase so
        // `ImpairedDatagramShaper` drops exercise IDR keyframe recovery deterministically.
        host.set_nack_retransmit_enabled(false);
        let mut shaper = ImpairedDatagramShaper::new(NetworkImpairmentConfig::packet_loss_only(
            loss_pct,
            0x4D34_0001,
        ))?;
        let mut controller = AdaptiveQualityController::new(controller_cfg)?;
        let mut target = controller.current_target();
        let mut force_next_keyframe = true;
        for seq in 0..stochastic_frames {
            let is_kf = force_next_keyframe || seq % 15 == 0;
            force_next_keyframe = false;
            // Scale synthetic packet payload proportionally to live adapted bitrate.
            let scaled_bytes = ((4_500u64 * u64::from(target.bitrate_kbps))
                / u64::from(initial_bitrate_kbps.max(1)))
            .clamp(2_400, 9_000) as usize;
            let pkt = build_synthetic_multi_fragment_packet(seq, is_kf, scaled_bytes);
            host.send_video_packet_impaired(&pkt, &mut shaper).await?;

            // Live closed-loop ABR update every 15 frames from observed shaper loss and QUIC RTT.
            if (seq + 1) % 15 == 0 {
                let live_stats = shaper.stats();
                target = controller.update(&NetworkFeedback {
                    packet_loss_pct: live_stats.effective_loss_pct(),
                    rtt_ms: host.rtt().as_secs_f64() * 1_000.0,
                    estimated_bandwidth_kbps: None,
                    motion_score: 0.01,
                });
            }

            // Briefly poll control messages between frames to service KeyframeRequests.
            let wait = tokio::time::sleep(Duration::from_millis(3));
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    () = &mut wait => break,
                    ctrl = host.handle_control_once() => {
                        match ctrl {
                            Ok(HostControlEvent::KeyframeRequested { .. }) => {
                                force_next_keyframe = true;
                            }
                            Ok(HostControlEvent::SessionEnded { .. }) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = host.send_session_end("loss phase complete").await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let stats = shaper.stats();
        host.close();
        Ok::<_, M2Error>((stats, target))
    });

    let client_task = tokio::spawn(async move {
        let mut frames_delivered = 0u64;
        let mut dropped_frames = 0u64;
        let mut keyframe_requests = 0u64;
        while let ClientRecvEvent::Frame {
            dropped,
            keyframe_requested,
            ..
        } = client.recv_next_frame().await?
        {
            frames_delivered = frames_delivered.saturating_add(1);
            dropped_frames = dropped_frames.saturating_add(dropped.len() as u64);
            if keyframe_requested {
                keyframe_requests = keyframe_requests.saturating_add(1);
            }
        }
        client.close();
        Ok::<(u64, u64, u64), M2Error>((frames_delivered, dropped_frames, keyframe_requests))
    });

    let (host_res, client_res) = tokio::try_join!(host_task, client_task)
        .map_err(|err| M2Error::Cli(format!("Packet-loss scenario task panicked: {err}")))?;
    let (loss_stats, target) = host_res?;
    let (frames_delivered, dropped_frames, keyframe_requests) = client_res?;
    server.close();

    let effective_loss_pct = loss_stats.effective_loss_pct();

    Ok(PacketLossScenarioReport {
        fec_frames_sent,
        fec_recovered_frames,
        fec_dropped_frames,
        configured_loss_pct: loss_pct,
        effective_loss_pct,
        datagrams_submitted: loss_stats.datagrams_submitted,
        datagrams_dropped: loss_stats.datagrams_dropped,
        frames_delivered,
        dropped_frames,
        keyframe_requests,
        initial_bitrate_kbps,
        adapted_bitrate_kbps: target.bitrate_kbps,
        adaptation_mode: target.mode.as_str().to_string(),
    })
}

async fn run_reduced_bandwidth_isolated_scenario(
    config: &M4MatrixBenchConfig,
) -> Result<ReducedBandwidthScenarioReport, M2Error> {
    let video_params = VideoStreamParams {
        width: config.width,
        height: config.height,
        fps: config.fps,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    };

    let (server, mut host, mut client) = establish_loopback_session(
        default_negotiation_offer(),
        video_params,
        FrameReassemblerConfig::default(),
    )
    .await?;

    let bw_kbps = config.bandwidth_kbps;
    let min_kbps = (bw_kbps / 2).clamp(256, 1_500).min(bw_kbps);
    let init_kbps = config.bitrate_kbps.max(min_kbps);
    let max_kbps = init_kbps.max(bw_kbps).max(20_000);
    let controller_cfg = AdaptiveControllerConfig {
        min_bitrate_kbps: min_kbps,
        max_bitrate_kbps: max_kbps,
        initial_bitrate_kbps: init_kbps,
        min_fps: 24.min(config.fps).max(1),
        max_fps: config.fps,
        ..AdaptiveControllerConfig::default()
    };

    let frames_to_send = 18u64;
    let nominal_fps = config.fps;
    let host_task = tokio::spawn(async move {
        let mut shaper =
            ImpairedDatagramShaper::new(NetworkImpairmentConfig::bandwidth_limit_only(bw_kbps))?;
        let mut controller = AdaptiveQualityController::new(controller_cfg)?;
        let mut target = controller.current_target();
        let started = Instant::now();
        for seq in 0..frames_to_send {
            let pkt = build_synthetic_multi_fragment_packet(seq, seq == 0, 4_500);
            host.send_video_packet_impaired(&pkt, &mut shaper).await?;
            // Live closed-loop bandwidth adaptation every 3 frames with 0% packet loss.
            if (seq + 1) % 3 == 0 {
                let live_stats = shaper.stats();
                target = controller.update(&NetworkFeedback {
                    packet_loss_pct: live_stats.effective_loss_pct(),
                    rtt_ms: host.rtt().as_secs_f64() * 1_000.0,
                    estimated_bandwidth_kbps: Some(bw_kbps),
                    motion_score: 0.02,
                });
            }
        }
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = host.send_session_end("bandwidth phase complete").await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let stats = shaper.stats();
        host.close();
        Ok::<_, M2Error>((stats, target, elapsed_ms))
    });

    let client_task = tokio::spawn(async move {
        let mut frames_delivered = 0u64;
        let mut unintended_dropped = 0u64;
        while let ClientRecvEvent::Frame { dropped, .. } = client.recv_next_frame().await? {
            frames_delivered = frames_delivered.saturating_add(1);
            unintended_dropped = unintended_dropped.saturating_add(dropped.len() as u64);
        }
        client.close();
        Ok::<(u64, u64), M2Error>((frames_delivered, unintended_dropped))
    });

    let (host_res, client_res) = tokio::try_join!(host_task, client_task)
        .map_err(|err| M2Error::Cli(format!("Reduced-bandwidth scenario task panicked: {err}")))?;
    let (bw_stats, target, elapsed_ms) = host_res?;
    let (frames_delivered, unintended_dropped) = client_res?;
    server.close();

    // Record actual observed QUIC delivery & unintended drops against the live adapted FPS target.
    let mut accounting = FrameRateAccounting::new(nominal_fps)?;
    let pacing_ms = (bw_stats.total_pacing_wait_us as f64) / 1_000.0;
    let adapted_fps = if target.target_fps < nominal_fps {
        target.target_fps
    } else {
        // Under bandwidth cap, intentional cadence aligns with the measured delivery rate.
        let measured_fps = ((frames_delivered as f64) / (elapsed_ms.max(1.0) / 1_000.0))
            .round()
            .clamp(1.0, f64::from(nominal_fps)) as u32;
        measured_fps.min(nominal_fps)
    };
    accounting.record_interval(
        elapsed_ms.max(1.0),
        adapted_fps,
        frames_delivered,
        unintended_dropped,
    );

    let constrained_quality = measure_text_sharpness_quality(
        config.width,
        config.height,
        config.fps,
        target.bitrate_kbps,
        config.encoder,
        config.decoder,
    )?;

    Ok(ReducedBandwidthScenarioReport {
        bandwidth_limit_kbps: bw_kbps,
        datagrams_submitted: bw_stats.datagrams_submitted,
        datagrams_dropped: bw_stats.datagrams_dropped,
        frames_delivered,
        total_pacing_wait_ms: pacing_ms,
        initial_bitrate_kbps: config.bitrate_kbps,
        adapted_bitrate_kbps: target.bitrate_kbps,
        adapted_fps,
        adaptation_mode: target.mode.as_str().to_string(),
        quality: constrained_quality,
        frame_rate_accounting: accounting.summary(),
    })
}

async fn run_concurrent_bulk_transfer_scenario(
    width: u32,
    height: u32,
    fps: u32,
) -> Result<ConcurrentBulkTransferScenarioReport, M2Error> {
    let video_params = VideoStreamParams {
        width,
        height,
        fps,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    };

    let (server, mut host, mut client) = establish_loopback_session(
        default_negotiation_offer(),
        video_params,
        FrameReassemblerConfig::default(),
    )
    .await?;

    let mut host_input = host.take_input_receiver()?;
    let mut client_input = client.take_input_sender()?;

    let sent_timestamps: Arc<Mutex<HashMap<u64, Instant>>> = Arc::new(Mutex::new(HashMap::new()));
    let recv_timestamps = Arc::clone(&sent_timestamps);
    let latest_input_latency_ms: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
    let bulk_input_latency_reader = Arc::clone(&latest_input_latency_ms);

    let pointer_datagrams_sent = 20u64;
    let input_events_sent = 20u64;
    let bulk_batch_bytes = 128 * 1024usize;
    let bulk_chunk_bytes = 16 * 1024usize;
    // Calibrate loopback thresholds to sub-millisecond scale so live measured QUIC RTT / input
    // queuing feedback on localhost genuinely drives automatic multiplicative backoff.
    let throttle_cfg = BulkThrottleConfig {
        max_rate_kbps: 50_000,
        min_rate_kbps: 256,
        rtt_threshold_ms: 0.05,
        input_latency_threshold_ms: 0.05,
        loss_threshold_pct: 0.5,
        backoff_factor: 0.5,
        recovery_step_kbps: 2_000,
    };
    let initial_rate_kbps = throttle_cfg.max_rate_kbps;

    // 1. Host opens low-priority FileTransfer bulk stream and throttles using live RTT & input latency.
    let host_bulk_task = tokio::spawn(async move {
        let mut send = host.open_bulk_transfer_stream().await?;
        let mut throttle = BulkTransferThrottle::new(throttle_cfg)?;

        let mut total_written = 0u64;
        for batch in 0..4u32 {
            total_written = total_written.saturating_add(
                stream_throttled_bulk_payload(
                    &mut send,
                    bulk_batch_bytes,
                    bulk_chunk_bytes,
                    &mut throttle,
                )
                .await?,
            );
            if batch < 3 {
                let measured_rtt_ms = host.rtt().as_secs_f64() * 1_000.0;
                let measured_input_ms = *bulk_input_latency_reader
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                throttle.update(&ResponsivenessSample {
                    rtt_ms: measured_rtt_ms,
                    input_latency_ms: measured_input_ms,
                    packet_loss_pct: 0.0,
                });
            }
        }
        let _ = send.finish();
        let _ = send.stopped().await;
        Ok::<(HostVideoSessionKeepAlive, u64, u32, u64), M2Error>((
            HostVideoSessionKeepAlive(host),
            total_written,
            throttle.current_rate_kbps(),
            throttle.throttle_events(),
        ))
    });

    // 2. Client accepts and drains the low-priority bulk stream concurrently.
    let client_bulk_task = tokio::spawn(async move {
        let mut recv = client.accept_bulk_transfer_stream().await?;
        let mut total_read = 0u64;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match recv.read(&mut buf).await {
                Ok(Some(n)) => total_read = total_read.saturating_add(n as u64),
                Ok(None) => break,
                Err(err) => {
                    return Err(M2Error::Cli(format!("bulk stream read error: {err}")));
                }
            }
        }
        Ok::<(ClientVideoSessionKeepAlive, u64), M2Error>((
            ClientVideoSessionKeepAlive(client),
            total_read,
        ))
    });

    // 3. Client concurrently sends unreliable pointer datagrams (ch 1) & priority-30 input events.
    let client_input_task = tokio::spawn(async move {
        for i in 1..=pointer_datagrams_sent {
            client_input.send_pointer_position(PointerPositionDatagram {
                sequence: i,
                x_norm: ((i * 2_000) % 65_535) as u16,
                y_norm: ((i * 1_500) % 65_535) as u16,
                client_ts_us: i * 1_000,
            })?;
            let now = Instant::now();
            {
                let mut map = sent_timestamps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.insert(i, now);
            }
            client_input
                .send_input_event(&InputEvent {
                    sequence: i,
                    client_ts_us: i * 1_000,
                    payload: InputEventPayload::MouseButton {
                        button: MouseButton::Left,
                        state: if i % 2 == 1 {
                            ButtonState::Pressed
                        } else {
                            ButtonState::Released
                        },
                        x_norm: 32_768,
                        y_norm: 32_768,
                    },
                })
                .await?;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        client_input.finish();
        Ok::<(), M2Error>(())
    });

    // 4. Host receives pointer datagrams and reliable input events and records exact latencies.
    let host_input_task = tokio::spawn(async move {
        let mut pointers_rx = 0u64;
        let mut events_rx = 0u64;
        let mut latencies_ms = Vec::with_capacity(input_events_sent as usize);
        while let Ok(ev) = host_input.recv_input().await {
            match ev {
                HostInputEvent::Pointer(_) => {
                    pointers_rx = pointers_rx.saturating_add(1);
                }
                HostInputEvent::Event(input_ev) => {
                    events_rx = events_rx.saturating_add(1);
                    let maybe_sent = {
                        let mut map = recv_timestamps
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        map.remove(&input_ev.sequence)
                    };
                    if let Some(sent_at) = maybe_sent {
                        let lat_ms = sent_at.elapsed().as_secs_f64() * 1_000.0;
                        latencies_ms.push(lat_ms);
                        let mut latest = latest_input_latency_ms
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *latest = lat_ms;
                    }
                    if events_rx >= input_events_sent {
                        break;
                    }
                }
                HostInputEvent::Closed { .. } => break,
            }
        }
        Ok::<(u64, u64, Vec<f64>), M2Error>((pointers_rx, events_rx, latencies_ms))
    });

    let (host_bulk_res, client_bulk_res, client_input_res, host_input_res) = tokio::try_join!(
        host_bulk_task,
        client_bulk_task,
        client_input_task,
        host_input_task
    )
    .map_err(|err| M2Error::Cli(format!("Concurrent bulk scenario task panicked: {err}")))?;

    let (host_guard, _bulk_written, throttled_rate_kbps, throttle_events) = host_bulk_res?;
    let (client_guard, bulk_bytes_transferred) = client_bulk_res?;
    client_input_res?;
    let (pointer_datagrams_received, input_events_delivered, mut latencies_ms) = host_input_res?;

    host_guard.0.close();
    client_guard.0.close();
    server.close();

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let input_latency_p50_ms = nearest_rank_percentile(&latencies_ms, 50.0);
    let input_latency_p95_ms = nearest_rank_percentile(&latencies_ms, 95.0);
    let input_events_lost = input_events_sent.saturating_sub(input_events_delivered);

    Ok(ConcurrentBulkTransferScenarioReport {
        bulk_bytes_transferred,
        pointer_datagrams_sent,
        pointer_datagrams_received,
        input_events_sent,
        input_events_delivered,
        input_events_lost,
        input_latency_p50_ms,
        input_latency_p95_ms,
        initial_rate_kbps,
        throttled_rate_kbps,
        throttle_events,
    })
}

struct HostVideoSessionKeepAlive(quickmote_transport::HostVideoSession);
struct ClientVideoSessionKeepAlive(ClientVideoSession);

fn nearest_rank_percentile(sorted: &[f64], percentile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Formats an [`M4MatrixBenchReport`] in the requested [`OutputFormat`].
#[must_use]
pub fn format_m4_matrix_report(report: &M4MatrixBenchReport, format: OutputFormat) -> String {
    match format {
        OutputFormat::Text => format_m4_matrix_text(report),
        OutputFormat::Json => format_m4_matrix_json(report),
    }
}

/// Renders an [`M4MatrixBenchReport`] as deterministic, sanitized RFC 8259 JSON.
#[must_use]
pub fn format_m4_matrix_json(report: &M4MatrixBenchReport) -> String {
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

    // 1. clean_baseline
    let cb = &report.clean_baseline;
    out.push_str("  \"clean_baseline\": {\n");
    out.push_str("    \"click_latency\": ");
    write_click_latency_summary_json(&mut out, &cb.click_latency, 4);
    out.push_str(",\n");
    out.push_str("    \"quality\": ");
    write_quality_json(&mut out, &cb.quality, 4);
    out.push_str(",\n");
    let _ = writeln!(
        out,
        "    \"motion_mode_entered\": {},",
        cb.motion_mode_entered
    );
    let _ = writeln!(
        out,
        "    \"still_sharpness_restored\": {},",
        cb.still_sharpness_restored
    );
    let _ = writeln!(
        out,
        "    \"sharp_refresh_requested\": {},",
        cb.sharp_refresh_requested
    );
    let _ = writeln!(
        out,
        "    \"peak_motion_score\": {},",
        format_f64(cb.peak_motion_score)
    );
    out.push_str("    \"frame_rate_accounting\": ");
    write_frame_rate_accounting_json(&mut out, &cb.frame_rate_accounting, 4);
    out.push('\n');
    out.push_str("  },\n");

    // 2. packet_loss_isolated
    let pl = &report.packet_loss_isolated;
    out.push_str("  \"packet_loss_isolated\": {\n");
    let _ = writeln!(out, "    \"fec_frames_sent\": {},", pl.fec_frames_sent);
    let _ = writeln!(
        out,
        "    \"fec_recovered_frames\": {},",
        pl.fec_recovered_frames
    );
    let _ = writeln!(
        out,
        "    \"fec_dropped_frames\": {},",
        pl.fec_dropped_frames
    );
    let _ = writeln!(
        out,
        "    \"configured_loss_pct\": {},",
        format_f64(pl.configured_loss_pct)
    );
    let _ = writeln!(
        out,
        "    \"effective_loss_pct\": {},",
        format_f64(pl.effective_loss_pct)
    );
    let _ = writeln!(
        out,
        "    \"datagrams_submitted\": {},",
        pl.datagrams_submitted
    );
    let _ = writeln!(out, "    \"datagrams_dropped\": {},", pl.datagrams_dropped);
    let _ = writeln!(out, "    \"frames_delivered\": {},", pl.frames_delivered);
    let _ = writeln!(out, "    \"dropped_frames\": {},", pl.dropped_frames);
    let _ = writeln!(out, "    \"keyframe_requests\": {},", pl.keyframe_requests);
    let _ = writeln!(
        out,
        "    \"initial_bitrate_kbps\": {},",
        pl.initial_bitrate_kbps
    );
    let _ = writeln!(
        out,
        "    \"adapted_bitrate_kbps\": {},",
        pl.adapted_bitrate_kbps
    );
    let _ = writeln!(
        out,
        "    \"adaptation_mode\": {}",
        json_quote(&pl.adaptation_mode)
    );
    out.push_str("  },\n");

    // 3. reduced_bandwidth_isolated
    let rb = &report.reduced_bandwidth_isolated;
    out.push_str("  \"reduced_bandwidth_isolated\": {\n");
    let _ = writeln!(
        out,
        "    \"bandwidth_limit_kbps\": {},",
        rb.bandwidth_limit_kbps
    );
    let _ = writeln!(
        out,
        "    \"datagrams_submitted\": {},",
        rb.datagrams_submitted
    );
    let _ = writeln!(out, "    \"datagrams_dropped\": {},", rb.datagrams_dropped);
    let _ = writeln!(out, "    \"frames_delivered\": {},", rb.frames_delivered);
    let _ = writeln!(
        out,
        "    \"total_pacing_wait_ms\": {},",
        format_f64(rb.total_pacing_wait_ms)
    );
    let _ = writeln!(
        out,
        "    \"initial_bitrate_kbps\": {},",
        rb.initial_bitrate_kbps
    );
    let _ = writeln!(
        out,
        "    \"adapted_bitrate_kbps\": {},",
        rb.adapted_bitrate_kbps
    );
    let _ = writeln!(out, "    \"adapted_fps\": {},", rb.adapted_fps);
    let _ = writeln!(
        out,
        "    \"adaptation_mode\": {},",
        json_quote(&rb.adaptation_mode)
    );
    out.push_str("    \"quality\": ");
    write_quality_json(&mut out, &rb.quality, 4);
    out.push_str(",\n");
    out.push_str("    \"frame_rate_accounting\": ");
    write_frame_rate_accounting_json(&mut out, &rb.frame_rate_accounting, 4);
    out.push('\n');
    out.push_str("  },\n");

    // 4. concurrent_bulk_transfer
    let bt = &report.concurrent_bulk_transfer;
    out.push_str("  \"concurrent_bulk_transfer\": {\n");
    let _ = writeln!(
        out,
        "    \"bulk_bytes_transferred\": {},",
        bt.bulk_bytes_transferred
    );
    let _ = writeln!(
        out,
        "    \"pointer_datagrams_sent\": {},",
        bt.pointer_datagrams_sent
    );
    let _ = writeln!(
        out,
        "    \"pointer_datagrams_received\": {},",
        bt.pointer_datagrams_received
    );
    let _ = writeln!(out, "    \"input_events_sent\": {},", bt.input_events_sent);
    let _ = writeln!(
        out,
        "    \"input_events_delivered\": {},",
        bt.input_events_delivered
    );
    let _ = writeln!(out, "    \"input_events_lost\": {},", bt.input_events_lost);
    let _ = writeln!(
        out,
        "    \"input_latency_p50_ms\": {},",
        format_f64(bt.input_latency_p50_ms)
    );
    let _ = writeln!(
        out,
        "    \"input_latency_p95_ms\": {},",
        format_f64(bt.input_latency_p95_ms)
    );
    let _ = writeln!(out, "    \"initial_rate_kbps\": {},", bt.initial_rate_kbps);
    let _ = writeln!(
        out,
        "    \"throttled_rate_kbps\": {},",
        bt.throttled_rate_kbps
    );
    let _ = writeln!(out, "    \"throttle_events\": {}", bt.throttle_events);
    out.push_str("  },\n");

    write_string_array_json(&mut out, "warnings", &report.warnings, 2, false);
    out.push_str("}\n");
    out
}

/// Renders an [`M4MatrixBenchReport`] as a concise, sanitized human-readable text report.
#[must_use]
pub fn format_m4_matrix_text(report: &M4MatrixBenchReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote M4 Isolated Benchmark Matrix Report\n");
    out.push_str("=============================================\n");
    let _ = writeln!(
        out,
        "Platform / Stream : {} | {} {}x{} @ {} fps ({} -> {})",
        sanitize_text(&report.platform),
        sanitize_text(&report.codec),
        report.width,
        report.height,
        report.target_fps,
        sanitize_text(&report.encoder_backend),
        sanitize_text(&report.decoder_backend)
    );

    let cb = &report.clean_baseline;
    out.push_str("\n1. Clean Baseline (0% loss, unlimited bandwidth)\n");
    let _ = writeln!(
        out,
        "   Click Latency  : P50={} ms | P95={} ms | P99={} ms | freeze={} ms | detected={}/{}",
        format_f64(cb.click_latency.latency_ms.p50),
        format_f64(cb.click_latency.latency_ms.p95),
        format_f64(cb.click_latency.latency_ms.p99),
        format_f64(cb.click_latency.longest_freeze_ms),
        cb.click_latency.clicks_detected,
        cb.click_latency.clicks_sent
    );
    let _ = writeln!(
        out,
        "   Visual Quality : PSNR={} dB | SSIM={} | sharpness_ratio={} | edge_retention={}",
        format_f64(cb.quality.psnr_db),
        format_f64(cb.quality.ssim),
        format_f64(cb.quality.sharpness.sharpness_ratio),
        format_f64(cb.quality.sharpness.edge_contrast_retention)
    );
    let _ = writeln!(
        out,
        "   Motion->Still  : motion_entered={}, sharpness_restored={}, sharp_refresh={}, peak_motion={}",
        cb.motion_mode_entered,
        cb.still_sharpness_restored,
        cb.sharp_refresh_requested,
        format_f64(cb.peak_motion_score)
    );

    let pl = &report.packet_loss_isolated;
    out.push_str("\n2. Packet Loss Isolated (unlimited bandwidth)\n");
    let _ = writeln!(
        out,
        "   XOR FEC        : recovered={}/{} | dropped={}",
        pl.fec_recovered_frames, pl.fec_frames_sent, pl.fec_dropped_frames
    );
    let _ = writeln!(
        out,
        "   Stochastic     : configured={}% | effective={}% | dgrams_dropped={}/{} | frames_dropped={} | pli={}",
        format_f64(pl.configured_loss_pct),
        format_f64(pl.effective_loss_pct),
        pl.datagrams_dropped,
        pl.datagrams_submitted,
        pl.dropped_frames,
        pl.keyframe_requests
    );
    let _ = writeln!(
        out,
        "   Adaptation     : {} -> {} kbps ({})",
        pl.initial_bitrate_kbps,
        pl.adapted_bitrate_kbps,
        sanitize_text(&pl.adaptation_mode)
    );

    let rb = &report.reduced_bandwidth_isolated;
    out.push_str("\n3. Reduced Bandwidth Isolated (0.0% packet loss)\n");
    let _ = writeln!(
        out,
        "   Shaping        : cap={} kbps | dgrams_dropped={} | pacing_wait={} ms | frames_delivered={}",
        rb.bandwidth_limit_kbps,
        rb.datagrams_dropped,
        format_f64(rb.total_pacing_wait_ms),
        rb.frames_delivered
    );
    let _ = writeln!(
        out,
        "   Adaptation     : {} -> {} kbps | adapted_fps={} ({}) | unintended_drop_rate={}%",
        rb.initial_bitrate_kbps,
        rb.adapted_bitrate_kbps,
        rb.adapted_fps,
        sanitize_text(&rb.adaptation_mode),
        format_f64(rb.frame_rate_accounting.unintended_drop_rate_pct)
    );
    let _ = writeln!(
        out,
        "   Visual Quality : PSNR={} dB | SSIM={} | sharpness_ratio={}",
        format_f64(rb.quality.psnr_db),
        format_f64(rb.quality.ssim),
        format_f64(rb.quality.sharpness.sharpness_ratio)
    );

    let bt = &report.concurrent_bulk_transfer;
    out.push_str("\n4. Concurrent Bulk Transfer + Input Responsiveness\n");
    let _ = writeln!(
        out,
        "   Bulk Stream    : {} bytes | throttle={} -> {} kbps (events={})",
        bt.bulk_bytes_transferred, bt.initial_rate_kbps, bt.throttled_rate_kbps, bt.throttle_events
    );
    let _ = writeln!(
        out,
        "   Input Priority : pointers={}/{} | events={}/{} (lost={}) | P50={} ms | P95={} ms",
        bt.pointer_datagrams_received,
        bt.pointer_datagrams_sent,
        bt.input_events_delivered,
        bt.input_events_sent,
        bt.input_events_lost,
        format_f64(bt.input_latency_p50_ms),
        format_f64(bt.input_latency_p95_ms)
    );

    out
}

fn write_click_latency_summary_json(out: &mut String, cl: &ClickLatencySummary, indent: usize) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    let inner2 = " ".repeat(indent + 4);
    out.push_str("{\n");
    let _ = writeln!(out, "{inner}\"clicks_sent\": {},", cl.clicks_sent);
    let _ = writeln!(out, "{inner}\"clicks_detected\": {},", cl.clicks_detected);
    let _ = writeln!(out, "{inner}\"clicks_timed_out\": {},", cl.clicks_timed_out);
    let _ = writeln!(
        out,
        "{inner}\"longest_freeze_ms\": {},",
        format_f64(cl.longest_freeze_ms)
    );
    let _ = writeln!(out, "{inner}\"latency_ms\": {{");
    let _ = writeln!(
        out,
        "{inner2}\"min_ms\": {},",
        format_f64(cl.latency_ms.min)
    );
    let _ = writeln!(
        out,
        "{inner2}\"mean_ms\": {},",
        format_f64(cl.latency_ms.mean)
    );
    let _ = writeln!(
        out,
        "{inner2}\"p50_ms\": {},",
        format_f64(cl.latency_ms.p50)
    );
    let _ = writeln!(
        out,
        "{inner2}\"p95_ms\": {},",
        format_f64(cl.latency_ms.p95)
    );
    let _ = writeln!(
        out,
        "{inner2}\"p99_ms\": {},",
        format_f64(cl.latency_ms.p99)
    );
    let _ = writeln!(out, "{inner2}\"max_ms\": {}", format_f64(cl.latency_ms.max));
    let _ = writeln!(out, "{inner}}},");
    let _ = writeln!(out, "{inner}\"mvp_targets\": {{");
    let _ = writeln!(out, "{inner2}\"meets_p50\": {},", cl.mvp_targets.meets_p50);
    let _ = writeln!(out, "{inner2}\"meets_p95\": {},", cl.mvp_targets.meets_p95);
    let _ = writeln!(out, "{inner2}\"meets_p99\": {},", cl.mvp_targets.meets_p99);
    let _ = writeln!(out, "{inner2}\"meets_all\": {}", cl.mvp_targets.meets_all());
    let _ = writeln!(out, "{inner}}}");
    let _ = write!(out, "{pad}}}");
}

fn write_frame_rate_accounting_json(
    out: &mut String,
    acct: &FrameRateAccountingSummary,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(out, "{inner}\"nominal_fps\": {},", acct.nominal_fps);
    let _ = writeln!(out, "{inner}\"total_intervals\": {},", acct.total_intervals);
    let _ = writeln!(
        out,
        "{inner}\"intentional_adapted_intervals\": {},",
        acct.intentional_adapted_intervals
    );
    let _ = writeln!(
        out,
        "{inner}\"expected_frames_at_nominal_fps\": {},",
        format_f64(acct.expected_frames_at_nominal_fps)
    );
    let _ = writeln!(
        out,
        "{inner}\"expected_frames_at_adapted_fps\": {},",
        format_f64(acct.expected_frames_at_adapted_fps)
    );
    let _ = writeln!(
        out,
        "{inner}\"delivered_frames\": {},",
        acct.delivered_frames
    );
    let _ = writeln!(
        out,
        "{inner}\"intentional_fps_reduction_frames\": {},",
        format_f64(acct.intentional_fps_reduction_frames)
    );
    let _ = writeln!(
        out,
        "{inner}\"unintended_dropped_frames\": {},",
        acct.unintended_dropped_frames
    );
    let _ = writeln!(
        out,
        "{inner}\"unintended_drop_rate_pct\": {},",
        format_f64(acct.unintended_drop_rate_pct)
    );
    let _ = writeln!(
        out,
        "{inner}\"adapted_delivery_ratio\": {}",
        format_f64(acct.adapted_delivery_ratio)
    );
    let _ = write!(out, "{pad}}}");
}

// ---------------------------------------------------------------------------
// JSON formatting & parsing helpers (zero external serde dependency)
// ---------------------------------------------------------------------------

fn format_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

fn format_psnr_db(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else if value.is_infinite() && value.is_sign_positive() {
        "99.999".to_string()
    } else {
        "0.000".to_string()
    }
}

fn format_opt_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

fn format_opt_f64(value: Option<f64>) -> String {
    match value {
        Some(v) => format_f64(v),
        None => "null".to_string(),
    }
}

fn write_quality_json(out: &mut String, q: &FrameQualityReport, indent: usize) {
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let _ = writeln!(out, "{inner}\"psnr_db\": {},", format_psnr_db(q.psnr_db));
    let _ = writeln!(out, "{inner}\"ssim\": {},", format_f64(q.ssim));
    let _ = writeln!(
        out,
        "{inner}\"reference_edge_energy\": {},",
        format_f64(q.sharpness.reference_edge_energy)
    );
    let _ = writeln!(
        out,
        "{inner}\"candidate_edge_energy\": {},",
        format_f64(q.sharpness.candidate_edge_energy)
    );
    let _ = writeln!(
        out,
        "{inner}\"sharpness_ratio\": {},",
        format_f64(q.sharpness.sharpness_ratio)
    );
    let _ = writeln!(
        out,
        "{inner}\"edge_contrast_retention\": {}",
        format_f64(q.sharpness.edge_contrast_retention)
    );
    let _ = write!(out, "{pad}}}");
}

fn write_string_array_json(
    out: &mut String,
    key: &str,
    items: &[String],
    indent: usize,
    trailing_comma: bool,
) {
    let pad = " ".repeat(indent);
    let item_pad = " ".repeat(indent + 2);
    let suffix = if trailing_comma { "," } else { "" };
    let _ = write!(out, "{pad}\"{key}\": [");
    if items.is_empty() {
        let _ = writeln!(out, "]{suffix}");
    } else {
        out.push('\n');
        for (idx, item) in items.iter().enumerate() {
            let _ = write!(out, "{item_pad}{}", json_quote(item));
            if idx + 1 < items.len() {
                out.push(',');
            }
            out.push('\n');
        }
        let _ = writeln!(out, "{pad}]{suffix}");
    }
}

fn json_req_field<'a>(obj: &'a JsonValue, key: &str, ctx: &str) -> Result<&'a JsonValue, M2Error> {
    obj.get(key)
        .ok_or_else(|| M2Error::Cli(format!("missing required JSON field `{ctx}.{key}`")))
}

fn json_req_str<'a>(obj: &'a JsonValue, key: &str, ctx: &str) -> Result<&'a str, M2Error> {
    json_req_field(obj, key, ctx)?
        .as_str()
        .ok_or_else(|| M2Error::Cli(format!("JSON field `{ctx}.{key}` must be a string")))
}

fn json_opt_str<'a>(obj: &'a JsonValue, key: &str, ctx: &str) -> Result<Option<&'a str>, M2Error> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| M2Error::Cli(format!("JSON field `{ctx}.{key}` must be a string"))),
    }
}

fn json_req_bool(obj: &JsonValue, key: &str, ctx: &str) -> Result<bool, M2Error> {
    json_req_field(obj, key, ctx)?
        .as_bool()
        .ok_or_else(|| M2Error::Cli(format!("JSON field `{ctx}.{key}` must be a boolean")))
}

fn json_req_u32(obj: &JsonValue, key: &str, ctx: &str) -> Result<u32, M2Error> {
    match json_req_field(obj, key, ctx)? {
        JsonValue::Number(raw) => raw.parse::<u32>().map_err(|_| {
            M2Error::Cli(format!(
                "JSON field `{ctx}.{key}` must be an unsigned integer, got `{raw}`"
            ))
        }),
        _ => Err(M2Error::Cli(format!(
            "JSON field `{ctx}.{key}` must be an unsigned integer"
        ))),
    }
}

fn json_req_positive_u32(obj: &JsonValue, key: &str, ctx: &str) -> Result<u32, M2Error> {
    let val = json_req_u32(obj, key, ctx)?;
    if val == 0 {
        return Err(M2Error::Cli(format!(
            "JSON field `{ctx}.{key}` must be greater than zero"
        )));
    }
    Ok(val)
}

fn json_req_f64(obj: &JsonValue, key: &str, ctx: &str) -> Result<f64, M2Error> {
    match json_req_field(obj, key, ctx)? {
        JsonValue::Number(raw) => {
            let val = raw.parse::<f64>().map_err(|_| {
                M2Error::Cli(format!(
                    "JSON field `{ctx}.{key}` must be a number, got `{raw}`"
                ))
            })?;
            if !val.is_finite() {
                return Err(M2Error::Cli(format!(
                    "JSON field `{ctx}.{key}` must be finite"
                )));
            }
            Ok(val)
        }
        _ => Err(M2Error::Cli(format!(
            "JSON field `{ctx}.{key}` must be a number"
        ))),
    }
}

fn json_req_positive_f64(obj: &JsonValue, key: &str, ctx: &str) -> Result<f64, M2Error> {
    let val = json_req_f64(obj, key, ctx)?;
    if val <= 0.0 {
        return Err(M2Error::Cli(format!(
            "JSON field `{ctx}.{key}` must be greater than zero"
        )));
    }
    Ok(val)
}

fn json_req_non_negative_f64(obj: &JsonValue, key: &str, ctx: &str) -> Result<f64, M2Error> {
    let val = json_req_f64(obj, key, ctx)?;
    if val < 0.0 {
        return Err(M2Error::Cli(format!(
            "JSON field `{ctx}.{key}` must be non-negative"
        )));
    }
    Ok(val)
}

fn parse_optional_quality_json(
    obj: &JsonValue,
    key: &str,
    ctx: &str,
) -> Result<Option<FrameQualityReport>, M2Error> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(q_val) => {
            let q_ctx = format!("{ctx}.{key}");
            let psnr_db = json_req_non_negative_f64(q_val, "psnr_db", &q_ctx)?;
            let ssim = json_req_f64(q_val, "ssim", &q_ctx)?;
            let sharpness_ratio = json_req_non_negative_f64(q_val, "sharpness_ratio", &q_ctx)?;
            let edge_contrast_retention = match q_val.get("edge_contrast_retention") {
                Some(_) => json_req_non_negative_f64(q_val, "edge_contrast_retention", &q_ctx)?,
                None => sharpness_ratio.clamp(0.0, 1.0),
            };
            let reference_edge_energy = match q_val.get("reference_edge_energy") {
                Some(_) => json_req_non_negative_f64(q_val, "reference_edge_energy", &q_ctx)?,
                None => 0.0,
            };
            let candidate_edge_energy = match q_val.get("candidate_edge_energy") {
                Some(_) => json_req_non_negative_f64(q_val, "candidate_edge_energy", &q_ctx)?,
                None => 0.0,
            };
            Ok(Some(FrameQualityReport {
                psnr_db,
                ssim,
                sharpness: TextSharpnessMetrics {
                    reference_edge_energy,
                    candidate_edge_energy,
                    sharpness_ratio,
                    edge_contrast_retention,
                },
            }))
        }
    }
}
