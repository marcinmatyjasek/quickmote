//! Capture-to-encode pipeline runner and frame conversion utilities.

use std::io::Write;
use std::time::Instant;

use quickmote_capture::{CaptureError, CapturePixelFormat, CapturedFrame, FrameSource};
use quickmote_media::{
    parse_annex_b_nals, EncodedPacket, FrameTimestamps, MetricsCollector, NalUnitType,
    NegotiatedEncoder, PipelineMetricsSummary, PixelFormat, RawFrame, VideoDimensions,
    VideoEncoder,
};
use quickmote_probe::model::Platform;
use quickmote_probe::sanitize::sanitize_text;

use crate::{BenchError, SCHEMA_VERSION};

/// Complete report produced by a capture-to-H.264-encode benchmark run.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineRunReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Host platform and CPU architecture string (e.g. `"macos-aarch64"` or `"linux-x86_64"`).
    pub platform: String,
    /// Capture source identifier (e.g. `"synthetic"`, `"wayland-portal-pipewire"`).
    pub source_kind: String,
    /// Negotiated video codec identifier (e.g. `"h264"`).
    pub codec: String,
    /// Negotiated encoder backend identifier (e.g. `"vaapi"`, `"videotoolbox"`, `"software-x264"`).
    pub encoder_backend: String,
    /// Whether the active encoder backend is hardware-accelerated.
    pub hardware_accelerated: bool,
    /// Whether encoder negotiation fell back from hardware to software encoding.
    pub fallback_used: bool,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second.
    pub target_fps: u32,
    /// Target average encoding bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Whether the capture source reused a persisted portal restore token.
    pub used_restore_token: bool,
    /// Whether an interactive OS display picker was displayed for this capture session.
    pub display_picker_shown: bool,
    /// `true` when at least one encoded packet was emitted, every packet contains valid Annex-B
    /// NAL units, and the combined stream contains SPS, PPS, and at least one IDR slice.
    pub valid_annex_b_stream: bool,
    /// Aggregated throughput, drop-rate, and latency percentile metrics.
    pub metrics: PipelineMetricsSummary,
    /// Non-fatal warnings recorded during negotiation or pipeline execution.
    pub warnings: Vec<String>,
}

/// Converts a capture-layer [`CapturePixelFormat`] to the media-layer [`PixelFormat`].
#[must_use]
pub const fn convert_pixel_format(fmt: CapturePixelFormat) -> PixelFormat {
    match fmt {
        CapturePixelFormat::Bgra8 => PixelFormat::Bgra8,
        CapturePixelFormat::Rgb24 => PixelFormat::Rgb24,
        CapturePixelFormat::Nv12 => PixelFormat::Nv12,
    }
}

/// Converts a [`CapturedFrame`] into a validated media-layer [`RawFrame`].
///
/// # Errors
///
/// Returns [`BenchError::Media`] if the frame dimensions or payload size fail validation.
pub fn frame_to_media(frame: CapturedFrame) -> Result<RawFrame, BenchError> {
    let dimensions = VideoDimensions::new(frame.width, frame.height)?;
    let pixel_format = convert_pixel_format(frame.pixel_format);
    let timestamps = FrameTimestamps {
        capture_start_us: frame.capture_start_us,
        capture_done_us: frame.capture_done_us,
    };
    let raw = RawFrame::new(
        frame.sequence,
        dimensions,
        pixel_format,
        timestamps,
        frame.data,
    )?;
    Ok(raw)
}

/// Runs a capture-to-encode benchmark pipeline, pulling up to `max_frames` from `source`,
/// converting each frame to a [`RawFrame`], encoding it with `encoder`, flushing trailing frames
/// via [`VideoEncoder::finish`], optionally writing Annex-B bytes to `output_h264`, validating
/// Annex-B framing plus SPS/PPS/IDR presence, and returning a [`PipelineRunReport`].
///
/// # Errors
///
/// Returns [`BenchError::Capture`] for non-EOS capture errors, [`BenchError::Media`] for frame
/// validation or encoder errors, and [`BenchError::Io`] if writing to `output_h264` fails.
pub fn run_capture_encode_pipeline(
    source: &mut dyn FrameSource,
    encoder: &mut dyn VideoEncoder,
    negotiated: &NegotiatedEncoder,
    target_fps: u32,
    bitrate_kbps: u32,
    max_frames: u64,
    mut output_h264: Option<&mut dyn Write>,
) -> Result<PipelineRunReport, BenchError> {
    let info = source.source_info().clone();
    let mut metrics = MetricsCollector::new();
    let mut submitted: u64 = 0;
    let mut encoded: u64 = 0;
    let mut annex_b = AnnexBValidator::default();
    let started = Instant::now();

    for _ in 0..max_frames {
        match source.next_frame() {
            Ok(captured) => {
                let raw = frame_to_media(captured)?;
                metrics.record_submitted();
                submitted = submitted.saturating_add(1);
                let packets = encoder.encode(&raw)?;
                for packet in &packets {
                    process_packet(
                        packet,
                        &mut metrics,
                        &mut encoded,
                        &mut annex_b,
                        &mut output_h264,
                    )?;
                }
            }
            Err(CaptureError::EndOfStream) => break,
            Err(err) => return Err(BenchError::Capture(err)),
        }
    }

    let trailing = encoder.finish()?;
    for packet in &trailing {
        process_packet(
            packet,
            &mut metrics,
            &mut encoded,
            &mut annex_b,
            &mut output_h264,
        )?;
    }

    if let Some(writer) = output_h264.as_mut() {
        writer.flush()?;
    }

    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    if submitted > encoded {
        for _ in 0..(submitted - encoded) {
            metrics.record_dropped();
        }
    }

    let valid_annex_b_stream = annex_b.is_valid_stream(encoded);
    let mut warnings = Vec::new();
    if negotiated.fallback_used {
        warnings.push(sanitize_text(&format!(
            "Software encoder fallback used: {}",
            negotiated.reason
        )));
    }
    if !valid_annex_b_stream {
        warnings.push(annex_b.failure_reason(encoded));
    }

    let platform = format!(
        "{}-{}",
        Platform::current().as_str(),
        std::env::consts::ARCH
    );

    Ok(PipelineRunReport {
        schema_version: SCHEMA_VERSION,
        platform,
        source_kind: info.kind.as_str().to_string(),
        codec: negotiated.codec.as_str().to_string(),
        encoder_backend: negotiated.backend.as_str().to_string(),
        hardware_accelerated: negotiated.backend.is_hardware(),
        fallback_used: negotiated.fallback_used,
        width: info.width,
        height: info.height,
        target_fps,
        bitrate_kbps,
        used_restore_token: info.used_restore_token,
        display_picker_shown: info.display_picker_shown,
        valid_annex_b_stream,
        metrics: metrics.summarize(elapsed_us),
        warnings,
    })
}

fn process_packet(
    packet: &EncodedPacket,
    metrics: &mut MetricsCollector,
    encoded: &mut u64,
    annex_b: &mut AnnexBValidator,
    output_h264: &mut Option<&mut dyn Write>,
) -> Result<(), BenchError> {
    annex_b.inspect(&packet.payload);
    if let Some(writer) = output_h264.as_mut() {
        writer.write_all(&packet.payload)?;
    }
    metrics.record_encoded(packet);
    *encoded = encoded.saturating_add(1);
    Ok(())
}

#[derive(Debug)]
struct AnnexBValidator {
    all_packets_valid: bool,
    saw_sps: bool,
    saw_pps: bool,
    saw_idr: bool,
}

impl Default for AnnexBValidator {
    fn default() -> Self {
        Self {
            all_packets_valid: true,
            saw_sps: false,
            saw_pps: false,
            saw_idr: false,
        }
    }
}

impl AnnexBValidator {
    fn inspect(&mut self, payload: &[u8]) {
        if !starts_with_annex_b_start_code(payload) {
            self.all_packets_valid = false;
            return;
        }
        let nals = parse_annex_b_nals(payload);
        if nals.is_empty() {
            self.all_packets_valid = false;
            return;
        }
        for nal in nals {
            match nal.nal_type {
                NalUnitType::Sps => self.saw_sps = true,
                NalUnitType::Pps => self.saw_pps = true,
                NalUnitType::IdrSlice => self.saw_idr = true,
                _ => {}
            }
        }
    }

    fn is_valid_stream(&self, encoded_packets: u64) -> bool {
        encoded_packets > 0
            && self.all_packets_valid
            && self.saw_sps
            && self.saw_pps
            && self.saw_idr
    }

    fn failure_reason(&self, encoded_packets: u64) -> String {
        if encoded_packets == 0 {
            return "Encoded stream is empty (0 packets produced).".to_string();
        }
        let mut issues = Vec::new();
        if !self.all_packets_valid {
            issues.push("one or more packets lacked valid Annex-B NAL framing");
        }
        if !self.saw_sps {
            issues.push("missing SPS NAL unit");
        }
        if !self.saw_pps {
            issues.push("missing PPS NAL unit");
        }
        if !self.saw_idr {
            issues.push("missing IDR keyframe NAL unit");
        }
        format!("Invalid H.264 Annex-B stream: {}.", issues.join(", "))
    }
}

fn starts_with_annex_b_start_code(bytes: &[u8]) -> bool {
    (bytes.len() >= 4
        && bytes[0] == 0x00
        && bytes[1] == 0x00
        && bytes[2] == 0x00
        && bytes[3] == 0x01)
        || (bytes.len() >= 3 && bytes[0] == 0x00 && bytes[1] == 0x00 && bytes[2] == 0x01)
}
