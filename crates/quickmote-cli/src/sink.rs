//! Client frame presentation sinks: headless benchmark validator, binary pipe protocol writer,
//! and native macOS SwiftUI viewer subprocess bridge.

use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use quickmote_media::{Codec, DecodedFrame, EncodedPacket, PixelFormat, VideoDimensions};
use quickmote_probe::sanitize::json_quote;
use quickmote_protocol::AudioDatagram;

use crate::error::M2Error;

/// Wire magic bytes for a decoded BGRA8 video frame packet (`"QM2F"`).
pub const PIPE_MAGIC_FRAME: &[u8; 4] = b"QM2F";
/// Wire magic bytes for a compressed H.264 Annex-B Access Unit packet (`"QM2H"`).
pub const PIPE_MAGIC_H264: &[u8; 4] = b"QM2H";
/// Wire magic bytes for a compressed application audio packet (`"QM2A"`).
pub const PIPE_MAGIC_AUDIO: &[u8; 4] = b"QM2A";
/// Wire magic bytes for a UTF-8 JSON telemetry snapshot packet (`"QM2M"`).
pub const PIPE_MAGIC_TELEMETRY: &[u8; 4] = b"QM2M";
/// Wire magic bytes for a zero-length end-of-stream packet (`"QM2E"`).
pub const PIPE_MAGIC_END_OF_STREAM: &[u8; 4] = b"QM2E";

/// Fixed byte length of the `QM2F` frame subheader (`sequence` + `width` + `height` + `capture_to_decode_us`).
pub const PIPE_FRAME_SUBHEADER_BYTES: usize = 24;
/// Fixed byte length of the `QM2H` subheader (`sequence` + `width` + `height` + `flags` + `capture_us` + `encode_us`).
pub const PIPE_H264_SUBHEADER_BYTES: usize = 36;
/// Fixed byte length of the `QM2A` header including the 4-byte magic and 4-byte payload length
/// (`4B magic + 4B payload_len + 8B sequence + 4B sample_rate_hz + 1B channels + 1B codec + 2B reserved`).
pub const PIPE_AUDIO_HEADER_BYTES: usize = 24;
/// Audio codec identifier for Opus inside `QM2A` packets.
pub const PIPE_AUDIO_CODEC_OPUS: u8 = 1;
/// Flag bit in `QM2H` subheader `flags` indicating an IDR/IRAP keyframe Access Unit.
pub const PIPE_H264_FLAG_KEYFRAME: u32 = 0x01;
/// Flag bit in `QM2H` subheader `flags` indicating an HEVC (H.265) Annex-B Access Unit instead of H.264.
pub const PIPE_H264_FLAG_HEVC: u32 = 0x02;
/// Maximum permitted `QM2F` payload size (64 MiB), matching `PipeProtocol.swift`.
pub const PIPE_MAX_FRAME_PAYLOAD_BYTES: u32 = 64 * 1024 * 1024;
/// Maximum permitted `QM2H` payload size (16 MiB), matching `PipeProtocol.swift`.
pub const PIPE_MAX_H264_PAYLOAD_BYTES: u32 = 16 * 1024 * 1024;
/// Maximum permitted `QM2A` raw audio payload size in bytes (4 KiB), matching `PipeProtocol.swift`.
pub const PIPE_MAX_AUDIO_PAYLOAD_BYTES: u32 = 4096;
/// Maximum permitted `QM2M` JSON payload size (1 MiB), matching `PipeProtocol.swift`.
pub const PIPE_MAX_JSON_PAYLOAD_BYTES: u32 = 1024 * 1024;

/// Formats a finite floating-point number to 3 decimal places, replacing non-finite values
/// (`NaN`, `±Inf`) with `"0.000"` so emitted JSON complies with RFC 8259.
fn format_json_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

/// Live telemetry snapshot serialized into `"QM2M"` JSON packets for the native viewer HUD.
///
/// Field names match `TelemetrySnapshot.CodingKeys` in `apps/macos-viewer`.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerTelemetry {
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Current rendered frame rate in frames per second.
    pub fps: f64,
    /// Active video codec identifier (e.g. `"h264"`).
    pub codec: String,
    /// Active client decoder backend identifier (e.g. `"videotoolbox"`, `"software-h264"`).
    pub decoder_backend: String,
    /// Whether the active client decoder backend uses hardware acceleration.
    pub hardware_accelerated: bool,
    /// Average received video bitrate in kilobits per second.
    pub bitrate_kbps: f64,
    /// Transport network path classification (e.g. `"loopback"`, `"tailscale-direct"`).
    pub network_path: String,
    /// Current smoothed transport RTT in milliseconds.
    pub rtt_ms: f64,
    /// Cumulative dropped frame count across network, dependency, and render categories.
    pub dropped_frames: u64,
    /// Median host capture latency in milliseconds.
    pub capture_p50_ms: f64,
    /// Median host encode latency in milliseconds.
    pub encode_p50_ms: f64,
    /// Median client decode latency in milliseconds.
    pub decode_p50_ms: f64,
    /// Median client render/presentation latency in milliseconds.
    pub render_p50_ms: f64,
    /// Human-readable session status text displayed in the viewer HUD.
    pub status_text: String,
    /// Optional flag indicating whether M3 remote input forwarding is active.
    pub input_enabled: Option<bool>,
    /// Optional cumulative count of remote input events forwarded to the host.
    pub input_events_sent: Option<u64>,
    /// Optional median click-to-display latency in milliseconds.
    pub click_to_display_p50_ms: Option<f64>,
    /// Optional host encoder backend identifier (e.g. `"videotoolbox"`, `"nvenc"`, `"vaapi"`).
    pub encoder_backend: Option<String>,
    /// Optional flag indicating whether the host encoder is hardware-accelerated.
    pub encoder_hardware_accelerated: Option<bool>,
    /// Optional median client receive-to-consumer queue wait latency in milliseconds.
    pub queue_wait_p50_ms: Option<f64>,
    /// Optional cumulative frames dropped due to incomplete network reassembly.
    pub network_dropped_frames: Option<u64>,
    /// Optional cumulative frames skipped on the client before rendering due to backpressure.
    pub render_skipped_frames: Option<u64>,
    /// Optional cumulative keyframe (IDR/PLI) requests sent to the host.
    pub keyframe_requests: Option<u64>,
    /// Optional active streaming quality mode/profile label (e.g. `"auto"`, `"coding"`).
    pub quality_mode: Option<String>,
    /// Optional flag indicating compressed `QM2H` passthrough handoff rather than in-client decode+render.
    pub passthrough_handoff: Option<bool>,
    /// Optional cumulative frames skipped while waiting for an IDR keyframe dependency.
    pub dependency_dropped_frames: Option<u64>,
    /// Optional 95th percentile client inter-frame presentation interval in milliseconds.
    pub frame_interval_p95_ms: Option<f64>,
    /// Optional 99th percentile client inter-frame presentation interval in milliseconds.
    pub frame_interval_p99_ms: Option<f64>,
    /// Optional cumulative count of inter-frame presentation gaps exceeding `100 ms`.
    pub stutter_count_100ms: Option<u64>,
    /// Subset of long gaps also present between consecutive host capture timestamps.
    pub source_pause_count_100ms: Option<u64>,
    /// Optional automatic content-aware streaming mode (`"desktop"`, `"motion"`, `"video"`).
    pub content_mode: Option<String>,
    /// Optional cumulative selective retransmission (`Nack`) requests sent to the host.
    pub nack_requests_sent: Option<u64>,
    /// Optional cumulative frames recovered via selective NACK retransmission on the client.
    pub nack_recovered_frames: Option<u64>,
    /// Optional cumulative frames recovered via XOR FEC parity on the client.
    pub fec_recovered_frames: Option<u64>,
}

impl ViewerTelemetry {
    /// Serializes this telemetry snapshot into compact, sanitized RFC 8259 JSON matching
    /// `apps/macos-viewer`'s `TelemetrySnapshot` schema.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(384);
        out.push('{');
        let _ = write!(out, "\"width\":{},", self.width);
        let _ = write!(out, "\"height\":{},", self.height);
        let _ = write!(out, "\"fps\":{},", format_json_f64(self.fps));
        let _ = write!(out, "\"codec\":{},", json_quote(&self.codec));
        let _ = write!(
            out,
            "\"decoder_backend\":{},",
            json_quote(&self.decoder_backend)
        );
        let _ = write!(
            out,
            "\"hardware_accelerated\":{},",
            self.hardware_accelerated
        );
        let _ = write!(
            out,
            "\"bitrate_kbps\":{},",
            format_json_f64(self.bitrate_kbps)
        );
        let _ = write!(out, "\"network_path\":{},", json_quote(&self.network_path));
        let _ = write!(out, "\"rtt_ms\":{},", format_json_f64(self.rtt_ms));
        let _ = write!(out, "\"dropped_frames\":{},", self.dropped_frames);
        let _ = write!(
            out,
            "\"capture_p50_ms\":{},",
            format_json_f64(self.capture_p50_ms)
        );
        let _ = write!(
            out,
            "\"encode_p50_ms\":{},",
            format_json_f64(self.encode_p50_ms)
        );
        let _ = write!(
            out,
            "\"decode_p50_ms\":{},",
            format_json_f64(self.decode_p50_ms)
        );
        let _ = write!(
            out,
            "\"render_p50_ms\":{},",
            format_json_f64(self.render_p50_ms)
        );
        let _ = write!(out, "\"status_text\":{}", json_quote(&self.status_text));
        if let Some(enabled) = self.input_enabled {
            let _ = write!(out, ",\"input_enabled\":{enabled}");
        }
        if let Some(sent) = self.input_events_sent {
            let _ = write!(out, ",\"input_events_sent\":{sent}");
        }
        if let Some(click_p50) = self.click_to_display_p50_ms {
            let _ = write!(
                out,
                ",\"click_to_display_p50_ms\":{}",
                format_json_f64(click_p50)
            );
        }
        if let Some(ref encoder_backend) = self.encoder_backend {
            let _ = write!(out, ",\"encoder_backend\":{}", json_quote(encoder_backend));
        }
        if let Some(encoder_hw) = self.encoder_hardware_accelerated {
            let _ = write!(out, ",\"encoder_hardware_accelerated\":{encoder_hw}");
        }
        if let Some(queue_wait_p50) = self.queue_wait_p50_ms {
            let _ = write!(
                out,
                ",\"queue_wait_p50_ms\":{}",
                format_json_f64(queue_wait_p50)
            );
        }
        if let Some(network_dropped) = self.network_dropped_frames {
            let _ = write!(out, ",\"network_dropped_frames\":{network_dropped}");
        }
        if let Some(render_skipped) = self.render_skipped_frames {
            let _ = write!(out, ",\"render_skipped_frames\":{render_skipped}");
        }
        if let Some(keyframe_requests) = self.keyframe_requests {
            let _ = write!(out, ",\"keyframe_requests\":{keyframe_requests}");
        }
        if let Some(ref quality_mode) = self.quality_mode {
            let _ = write!(out, ",\"quality_mode\":{}", json_quote(quality_mode));
        }
        if let Some(passthrough_handoff) = self.passthrough_handoff {
            let _ = write!(out, ",\"passthrough_handoff\":{passthrough_handoff}");
        }
        if let Some(dependency_dropped) = self.dependency_dropped_frames {
            let _ = write!(out, ",\"dependency_dropped_frames\":{dependency_dropped}");
        }
        if let Some(p95_ms) = self.frame_interval_p95_ms {
            let _ = write!(
                out,
                ",\"frame_interval_p95_ms\":{}",
                format_json_f64(p95_ms)
            );
        }
        if let Some(p99_ms) = self.frame_interval_p99_ms {
            let _ = write!(
                out,
                ",\"frame_interval_p99_ms\":{}",
                format_json_f64(p99_ms)
            );
        }
        if let Some(stutter_count) = self.stutter_count_100ms {
            let _ = write!(out, ",\"stutter_count_100ms\":{stutter_count}");
        }
        if let Some(source_pauses) = self.source_pause_count_100ms {
            let _ = write!(out, ",\"source_pause_count_100ms\":{source_pauses}");
        }
        if let Some(ref content_mode) = self.content_mode {
            let _ = write!(out, ",\"content_mode\":{}", json_quote(content_mode));
        }
        if let Some(nack_requests) = self.nack_requests_sent {
            let _ = write!(out, ",\"nack_requests_sent\":{nack_requests}");
        }
        if let Some(nack_recovered) = self.nack_recovered_frames {
            let _ = write!(out, ",\"nack_recovered_frames\":{nack_recovered}");
        }
        if let Some(fec_recovered) = self.fec_recovered_frames {
            let _ = write!(out, ",\"fec_recovered_frames\":{fec_recovered}");
        }
        out.push('}');
        out
    }
}

/// Sink seam receiving decoded video frames and periodic telemetry updates on the client.
pub trait FrameSink: Send {
    /// Returns the canonical lowercase identifier for this frame sink.
    fn name(&self) -> &'static str;

    /// Presents a decoded frame and returns the measured presentation/render duration.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if frame validation fails or writing/presenting to the sink fails.
    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error>;

    /// Returns `true` when this sink accepts compressed Annex-B H.264 Access Units directly via
    /// [`FrameSink::present_encoded`] (bypassing client-side FFmpeg decoding).
    fn supports_encoded_h264(&self) -> bool {
        false
    }

    /// Presents a compressed H.264 Annex-B Access Unit directly to the sink and returns the
    /// measured presentation/write duration.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] when the sink does not support compressed H.264 passthrough or
    /// when packet validation or I/O fails.
    fn present_encoded(
        &mut self,
        _packet: &EncodedPacket,
        _dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        Err(M2Error::Sink(format!(
            "sink `{}` does not support compressed QM2H H.264 presentation",
            self.name()
        )))
    }

    /// Presents a compressed application audio packet (e.g. Opus) to the sink.
    ///
    /// Default implementation is a no-op so headless/video-only sinks ignore audio cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if packet validation or I/O fails.
    fn present_audio(&mut self, _datagram: &AudioDatagram) -> Result<(), M2Error> {
        Ok(())
    }

    /// Publishes a periodic telemetry snapshot to the sink (e.g. for HUD display).
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if publishing telemetry fails.
    fn publish_telemetry(&mut self, telemetry: &ViewerTelemetry) -> Result<(), M2Error>;

    /// Signals end-of-stream and flushes/cleans up any underlying sink resources.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if flushing or reaping sink resources fails.
    fn finish(&mut self) -> Result<(), M2Error>;
}

/// Headless frame sink for automated benchmarks and CI verification.
///
/// Validates every decoded frame's dimensions and pixel buffer length, touches the pixel buffer
/// to measure real memory-commit/validation duration and detect non-zero content, and tracks
/// presentation counters.
#[derive(Debug, Default, Clone)]
pub struct HeadlessBenchSink {
    frames_presented: u64,
    last_sequence: Option<u64>,
    non_zero_pixel_frames: u64,
    telemetry_updates: u64,
    finished: bool,
    checksum_sink: u8,
}

impl HeadlessBenchSink {
    /// Creates a new [`HeadlessBenchSink`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the total number of frames successfully validated and presented.
    #[must_use]
    pub const fn frames_presented(&self) -> u64 {
        self.frames_presented
    }

    /// Returns the sequence number of the most recently presented frame, if any.
    #[must_use]
    pub const fn last_sequence(&self) -> Option<u64> {
        self.last_sequence
    }

    /// Returns the number of presented frames whose pixel buffer contained at least one non-zero byte.
    #[must_use]
    pub const fn non_zero_pixel_frames(&self) -> u64 {
        self.non_zero_pixel_frames
    }

    /// Returns the number of telemetry snapshots published to this sink.
    #[must_use]
    pub const fn telemetry_updates(&self) -> u64 {
        self.telemetry_updates
    }

    /// Returns `true` after [`FrameSink::finish`] has been called.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }
}

impl FrameSink for HeadlessBenchSink {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error> {
        let start = Instant::now();
        frame.validate()?;

        let mut xor_word = 0u64;
        let mut or_word = 0u64;
        let (chunks, remainder) = frame.data.as_chunks::<8>();
        for &chunk in chunks {
            let w = u64::from_ne_bytes(chunk);
            xor_word ^= w;
            or_word |= w;
        }
        let mut acc = xor_word.to_ne_bytes().iter().fold(0u8, |a, &b| a ^ b);
        let mut any_non_zero = or_word != 0;
        for &byte in remainder {
            acc ^= byte;
            if byte != 0 {
                any_non_zero = true;
            }
        }
        self.checksum_sink = self.checksum_sink.wrapping_add(acc);

        self.frames_presented = self.frames_presented.saturating_add(1);
        self.last_sequence = Some(frame.sequence);
        if any_non_zero {
            self.non_zero_pixel_frames = self.non_zero_pixel_frames.saturating_add(1);
        }

        Ok(start.elapsed())
    }

    fn publish_telemetry(&mut self, _telemetry: &ViewerTelemetry) -> Result<(), M2Error> {
        self.telemetry_updates = self.telemetry_updates.saturating_add(1);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), M2Error> {
        self.finished = true;
        Ok(())
    }
}

/// Binary pipe frame sink writing big-endian `QM2F` / `QM2H` / `QM2A` / `QM2M` / `QM2E` packets
/// compatible with `apps/macos-viewer/Sources/QuickmoteViewerCore/PipeProtocol.swift`.
pub struct PipeViewerSink<W: Write + Send> {
    writer: W,
    scratch: Vec<u8>,
    frames_written: u64,
    audio_written: u64,
    telemetry_written: u64,
    finished: bool,
}

impl<W: Write + Send> fmt::Debug for PipeViewerSink<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipeViewerSink")
            .field("frames_written", &self.frames_written)
            .field("audio_written", &self.audio_written)
            .field("telemetry_written", &self.telemetry_written)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl<W: Write + Send> PipeViewerSink<W> {
    /// Wraps `writer` in a [`PipeViewerSink`].
    #[must_use]
    pub const fn new(writer: W) -> Self {
        Self {
            writer,
            scratch: Vec::new(),
            frames_written: 0,
            audio_written: 0,
            telemetry_written: 0,
            finished: false,
        }
    }

    /// Returns the number of `QM2F` or `QM2H` frame packets written so far.
    #[must_use]
    pub const fn frames_written(&self) -> u64 {
        self.frames_written
    }

    /// Returns the number of `QM2A` audio packets written so far.
    #[must_use]
    pub const fn audio_written(&self) -> u64 {
        self.audio_written
    }

    /// Returns the number of `QM2M` telemetry packets written so far.
    #[must_use]
    pub const fn telemetry_written(&self) -> u64 {
        self.telemetry_written
    }

    /// Writes a compressed H.264 or HEVC Annex-B Access Unit (`QM2H`) packet to the pipe and
    /// returns the measured write/flush duration.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if dimensions, codec, or payload size are invalid, or if writing fails.
    pub fn present_h264(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        let start = Instant::now();
        VideoDimensions::new(dimensions.width, dimensions.height)?;

        let codec_flag = match packet.codec {
            Codec::H264 => 0u32,
            Codec::Hevc => PIPE_H264_FLAG_HEVC,
            other => {
                return Err(M2Error::Sink(format!(
                    "QM2H pipe protocol requires h264 or hevc codec, got `{}`",
                    other.as_str()
                )));
            }
        };

        if packet.payload.is_empty() {
            return Err(M2Error::Sink(
                "QM2H packet payload must not be empty".to_string(),
            ));
        }

        let payload_len_usize = PIPE_H264_SUBHEADER_BYTES
            .checked_add(packet.payload.len())
            .ok_or_else(|| M2Error::Sink("QM2H payload size overflow".to_string()))?;
        let payload_len = u32::try_from(payload_len_usize)
            .map_err(|_| M2Error::Sink("QM2H payload exceeds u32 length".to_string()))?;
        if payload_len > PIPE_MAX_H264_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM2H payload size ({payload_len} bytes) exceeds limit ({PIPE_MAX_H264_PAYLOAD_BYTES} bytes)"
            )));
        }

        let flags = codec_flag
            | if packet.is_keyframe {
                PIPE_H264_FLAG_KEYFRAME
            } else {
                0u32
            };

        let total_len = 8 + PIPE_H264_SUBHEADER_BYTES + packet.payload.len();
        self.scratch.clear();
        if self.scratch.capacity() < total_len {
            self.scratch.reserve(total_len - self.scratch.capacity());
        }
        self.scratch.extend_from_slice(PIPE_MAGIC_H264);
        self.scratch.extend_from_slice(&payload_len.to_be_bytes());
        self.scratch
            .extend_from_slice(&packet.sequence.to_be_bytes());
        self.scratch
            .extend_from_slice(&dimensions.width.to_be_bytes());
        self.scratch
            .extend_from_slice(&dimensions.height.to_be_bytes());
        self.scratch.extend_from_slice(&flags.to_be_bytes());
        self.scratch
            .extend_from_slice(&packet.capture_duration_us().to_be_bytes());
        self.scratch
            .extend_from_slice(&packet.encode_duration_us().to_be_bytes());
        self.scratch.extend_from_slice(&packet.payload);

        self.writer.write_all(&self.scratch)?;
        self.writer.flush()?;

        self.frames_written = self.frames_written.saturating_add(1);
        Ok(start.elapsed())
    }

    /// Consumes the sink and returns the underlying writer.
    #[must_use]
    pub fn into_inner(self) -> W {
        self.writer
    }
}

impl<W: Write + Send> FrameSink for PipeViewerSink<W> {
    fn name(&self) -> &'static str {
        "pipe-viewer"
    }

    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error> {
        let start = Instant::now();
        frame.validate()?;

        if frame.pixel_format != PixelFormat::Bgra8 {
            return Err(M2Error::Sink(format!(
                "QM2F pipe protocol requires bgra pixel format, got `{}`",
                frame.pixel_format.ffmpeg_pix_fmt()
            )));
        }

        let payload_len_usize = PIPE_FRAME_SUBHEADER_BYTES
            .checked_add(frame.data.len())
            .ok_or_else(|| M2Error::Sink("QM2F payload size overflow".to_string()))?;
        let payload_len = u32::try_from(payload_len_usize)
            .map_err(|_| M2Error::Sink("QM2F payload exceeds u32 length".to_string()))?;
        if payload_len > PIPE_MAX_FRAME_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM2F payload size ({payload_len} bytes) exceeds limit ({PIPE_MAX_FRAME_PAYLOAD_BYTES} bytes)"
            )));
        }

        let capture_to_decode_us = frame
            .capture_duration_us()
            .saturating_add(frame.encode_duration_us())
            .saturating_add(frame.decode_duration_us());

        let mut header = [0u8; 8 + PIPE_FRAME_SUBHEADER_BYTES];
        header[0..4].copy_from_slice(PIPE_MAGIC_FRAME);
        header[4..8].copy_from_slice(&payload_len.to_be_bytes());
        header[8..16].copy_from_slice(&frame.sequence.to_be_bytes());
        header[16..20].copy_from_slice(&frame.dimensions.width.to_be_bytes());
        header[20..24].copy_from_slice(&frame.dimensions.height.to_be_bytes());
        header[24..32].copy_from_slice(&capture_to_decode_us.to_be_bytes());

        self.writer.write_all(&header)?;
        self.writer.write_all(&frame.data)?;
        self.writer.flush()?;

        self.frames_written = self.frames_written.saturating_add(1);
        Ok(start.elapsed())
    }

    fn supports_encoded_h264(&self) -> bool {
        true
    }

    fn present_encoded(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        self.present_h264(packet, dimensions)
    }

    fn present_audio(&mut self, datagram: &AudioDatagram) -> Result<(), M2Error> {
        if datagram.sample_rate_hz == 0 || datagram.channels == 0 {
            return Err(M2Error::Sink(format!(
                "QM2A audio packet has invalid config (sample_rate_hz={}, channels={})",
                datagram.sample_rate_hz, datagram.channels
            )));
        }
        if datagram.payload.is_empty() {
            return Err(M2Error::Sink(
                "QM2A audio payload must not be empty".to_string(),
            ));
        }
        let payload_len = u32::try_from(datagram.payload.len())
            .map_err(|_| M2Error::Sink("QM2A audio payload exceeds u32 length".to_string()))?;
        if payload_len > PIPE_MAX_AUDIO_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM2A audio payload size ({payload_len} bytes) exceeds limit ({PIPE_MAX_AUDIO_PAYLOAD_BYTES} bytes)"
            )));
        }

        let total_len = PIPE_AUDIO_HEADER_BYTES + datagram.payload.len();
        self.scratch.clear();
        if self.scratch.capacity() < total_len {
            self.scratch.reserve(total_len - self.scratch.capacity());
        }
        self.scratch.extend_from_slice(PIPE_MAGIC_AUDIO);
        self.scratch.extend_from_slice(&payload_len.to_be_bytes());
        self.scratch
            .extend_from_slice(&datagram.sequence.to_be_bytes());
        self.scratch
            .extend_from_slice(&datagram.sample_rate_hz.to_be_bytes());
        self.scratch.push(datagram.channels);
        self.scratch.push(PIPE_AUDIO_CODEC_OPUS);
        self.scratch.extend_from_slice(&0u16.to_be_bytes());
        self.scratch.extend_from_slice(&datagram.payload);

        self.writer.write_all(&self.scratch)?;
        self.writer.flush()?;

        self.audio_written = self.audio_written.saturating_add(1);
        Ok(())
    }

    fn publish_telemetry(&mut self, telemetry: &ViewerTelemetry) -> Result<(), M2Error> {
        let json = telemetry.to_json();
        let json_bytes = json.as_bytes();
        let payload_len = u32::try_from(json_bytes.len())
            .map_err(|_| M2Error::Sink("QM2M JSON payload exceeds u32 length".to_string()))?;
        if payload_len > PIPE_MAX_JSON_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM2M JSON payload size ({payload_len} bytes) exceeds limit ({PIPE_MAX_JSON_PAYLOAD_BYTES} bytes)"
            )));
        }

        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(PIPE_MAGIC_TELEMETRY);
        header[4..8].copy_from_slice(&payload_len.to_be_bytes());

        self.writer.write_all(&header)?;
        self.writer.write_all(json_bytes)?;
        self.writer.flush()?;

        self.telemetry_written = self.telemetry_written.saturating_add(1);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), M2Error> {
        if self.finished {
            return Ok(());
        }
        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(PIPE_MAGIC_END_OF_STREAM);
        header[4..8].copy_from_slice(&0u32.to_be_bytes());
        self.writer.write_all(&header)?;
        self.writer.flush()?;
        self.finished = true;
        Ok(())
    }
}

/// Resolves the native macOS SwiftUI `QuickmoteViewer` binary path.
///
/// Search order:
/// 1. Explicit `--viewer-bin <path>` when supplied.
/// 2. `apps/macos-viewer/.build/release/QuickmoteViewer` (relative to current directory or workspace root).
/// 3. `apps/macos-viewer/.build/debug/QuickmoteViewer` (relative to current directory or workspace root).
///
/// # Errors
///
/// Returns [`M2Error::Sink`] if no matching executable file is found.
pub fn resolve_viewer_binary(explicit: Option<&Path>) -> Result<PathBuf, M2Error> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(M2Error::Sink(
            "specified --viewer-bin path does not exist or is not a regular file".to_string(),
        ));
    }

    // Check sibling binary next to the current executable first (e.g. Quickmote.app/Contents/MacOS/).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let sibling = exe_dir.join("QuickmoteViewer");
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }

    let relative_candidates = [
        "apps/macos-viewer/.build/release/QuickmoteViewer",
        "apps/macos-viewer/.build/debug/QuickmoteViewer",
    ];

    for rel in relative_candidates {
        let candidate = PathBuf::from(rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().skip(1).take(4) {
            for rel in relative_candidates {
                let candidate = ancestor.join(rel);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(M2Error::Sink(
        "could not find QuickmoteViewer binary (build `apps/macos-viewer` with `swift build` or pass `--viewer-bin <path>`)"
            .to_string(),
    ))
}

/// Frame sink that spawns the native macOS SwiftUI `QuickmoteViewer` executable and streams
/// `QM2F` / `QM2H` / `QM2M` / `QM2E` packets into its standard input via [`PipeViewerSink`].
pub struct MacOsWindowSink {
    pipe: Option<PipeViewerSink<ChildStdin>>,
    input_stdout: Option<ChildStdout>,
    child: Option<Child>,
}

impl fmt::Debug for MacOsWindowSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacOsWindowSink")
            .field("pipe_open", &self.pipe.is_some())
            .field("input_stdout_available", &self.input_stdout.is_some())
            .field("child_active", &self.child.is_some())
            .finish()
    }
}

impl MacOsWindowSink {
    /// Resolves and spawns `QuickmoteViewer` with `--lang <lang>` and attaches its `stdin` pipe.
    ///
    /// Delegates to [`Self::spawn_with_input`] with remote input capture disabled so existing M2
    /// callers remain unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer binary cannot be located, cannot be spawned, or
    /// does not provide a writable stdin pipe.
    pub fn spawn(viewer_bin: Option<&Path>, lang: &str) -> Result<Self, M2Error> {
        Self::spawn_with_input(lang, None, viewer_bin, false, "auto-translate")
    }

    /// Resolves and spawns `QuickmoteViewer` with optional M3 remote input capture over `stdout`
    /// (`QM3P` / `QM3I`).
    ///
    /// When `enable_input` is `true`, passes `--enable-input` and `--input-mode <input_mode>` and
    /// configures `Stdio::piped()` on child `stdout` (retrieved via [`Self::take_input_stdout`]).
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer binary cannot be located, cannot be spawned, or
    /// does not expose the expected stdin/stdout pipes.
    pub fn spawn_with_input(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
    ) -> Result<Self, M2Error> {
        Self::spawn_with_input_options(
            lang,
            window_title,
            viewer_bin,
            enable_input,
            input_mode,
            false,
        )
    }

    /// Resolves and spawns `QuickmoteViewer` with optional M3 remote input capture (`QM3P`/`QM3I`)
    /// and optional native multitouch touchpad passthrough (`QM3T`, `--touchpad-passthrough`).
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer binary cannot be located, cannot be spawned, or
    /// does not expose the expected stdin/stdout pipes.
    pub fn spawn_with_input_options(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
        touchpad_passthrough: bool,
    ) -> Result<Self, M2Error> {
        Self::spawn_with_full_options(
            lang,
            window_title,
            viewer_bin,
            enable_input,
            input_mode,
            touchpad_passthrough,
            true,
        )
    }

    /// Resolves and spawns `QuickmoteViewer` with explicit remote input, touchpad passthrough, and
    /// local cursor visibility flags.
    ///
    /// When `hide_local_cursor` is `false` (i.e. host negotiated [`quickmote_protocol::FeatureFlags::CLIENT_CURSOR`]
    /// and omitted its cursor from the video stream), passes `--show-local-cursor` so macOS renders
    /// a 0 ms native local cursor without double-cursor ghosting.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer binary cannot be located, cannot be spawned, or
    /// does not expose the expected stdin/stdout pipes.
    #[allow(clippy::too_many_arguments)] // -- explicit viewer spawn options matching MacOsWindowSink API
    pub fn spawn_with_full_options(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
        touchpad_passthrough: bool,
        hide_local_cursor: bool,
    ) -> Result<Self, M2Error> {
        Self::spawn_viewer(
            lang,
            window_title,
            viewer_bin,
            enable_input,
            input_mode,
            touchpad_passthrough,
            hide_local_cursor,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_viewer(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
        touchpad_passthrough: bool,
        hide_local_cursor: bool,
        app_window: bool,
        app_resize: bool,
    ) -> Result<Self, M2Error> {
        let binary = resolve_viewer_binary(viewer_bin)?;
        let mut cmd = Command::new(&binary);
        cmd.args(["--lang", lang]);
        if app_window {
            cmd.arg("--app-window");
            if app_resize {
                cmd.arg("--resize-app");
            }
        }
        if let Some(title) = window_title {
            if !title.is_empty() {
                cmd.args(["--title", title]);
            }
        }
        if enable_input {
            cmd.arg("--enable-input");
            cmd.args(["--input-mode", input_mode]);
            if touchpad_passthrough {
                cmd.arg("--touchpad-passthrough");
            }
            if !hide_local_cursor {
                cmd.arg("--show-local-cursor");
            }
            cmd.stdout(Stdio::piped());
        } else {
            cmd.stdout(Stdio::inherit());
        }
        cmd.stdin(Stdio::piped()).stderr(Stdio::inherit());

        let mut child = cmd
            .spawn()
            .map_err(|err| M2Error::Sink(format!("failed to spawn QuickmoteViewer: {err}")))?;

        let stdin = child.stdin.take().ok_or_else(|| {
            M2Error::Sink("failed to acquire QuickmoteViewer stdin pipe".to_string())
        })?;
        let input_stdout = if enable_input {
            Some(child.stdout.take().ok_or_else(|| {
                M2Error::Sink("failed to acquire QuickmoteViewer stdout input pipe".to_string())
            })?)
        } else {
            None
        };

        Ok(Self {
            pipe: Some(PipeViewerSink::new(stdin)),
            input_stdout,
            child: Some(child),
        })
    }

    /// Takes ownership of the piped `QuickmoteViewer` standard output carrying `QM3P`/`QM3I`
    /// remote input frames when spawned with `enable_input = true`.
    pub fn take_input_stdout(&mut self) -> Option<ChildStdout> {
        self.input_stdout.take()
    }

    /// Writes a compressed H.264 Annex-B Access Unit (`QM2H`) directly to `QuickmoteViewer`'s
    /// stdin pipe for in-process hardware decoding.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if the pipe is already closed, validation fails, or writing fails.
    pub fn present_h264(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("QuickmoteViewer pipe is already closed".to_string()))?;
        pipe.present_h264(packet, dimensions)
    }
}

impl FrameSink for MacOsWindowSink {
    fn name(&self) -> &'static str {
        "macos-window"
    }

    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("QuickmoteViewer pipe is already closed".to_string()))?;
        pipe.present(frame)
    }

    fn supports_encoded_h264(&self) -> bool {
        true
    }

    fn present_encoded(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        self.present_h264(packet, dimensions)
    }

    fn present_audio(&mut self, datagram: &AudioDatagram) -> Result<(), M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("QuickmoteViewer pipe is already closed".to_string()))?;
        pipe.present_audio(datagram)
    }

    fn publish_telemetry(&mut self, telemetry: &ViewerTelemetry) -> Result<(), M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("QuickmoteViewer pipe is already closed".to_string()))?;
        pipe.publish_telemetry(telemetry)
    }

    fn finish(&mut self) -> Result<(), M2Error> {
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.finish();
            drop(pipe);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        Ok(())
    }
}

impl Drop for MacOsWindowSink {
    fn drop(&mut self) {
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.finish();
            drop(pipe);
        }
        if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}

/// Resolves the native Linux GTK4 `quickmote_linux_viewer.py` script path.
///
/// Search order:
/// 1. Explicit `--viewer-bin <path>` when supplied.
/// 2. `apps/linux-viewer/quickmote_linux_viewer.py` relative to current directory or workspace
///    ancestors (up to 4 levels).
///
/// # Errors
///
/// Returns [`M2Error::Sink`] if no matching script file is found.
pub fn resolve_linux_viewer_script(explicit: Option<&Path>) -> Result<PathBuf, M2Error> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(M2Error::Sink(
            "specified --viewer-bin path does not exist or is not a regular file".to_string(),
        ));
    }

    // Check relative to current executable's repo root if launched from a desktop shortcut.
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            let candidate = ancestor.join("apps/linux-viewer/quickmote_linux_viewer.py");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    let relative = "apps/linux-viewer/quickmote_linux_viewer.py";
    let direct = PathBuf::from(relative);
    if direct.is_file() {
        return Ok(direct);
    }

    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().skip(1).take(4) {
            let candidate = ancestor.join(relative);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(M2Error::Sink(
        "could not find apps/linux-viewer/quickmote_linux_viewer.py (run from workspace root or pass `--viewer-bin <path>`)"
            .to_string(),
    ))
}

/// Selects a default `GSK_RENDERER` for the Linux GTK4 viewer child process.
///
/// On Linux systems with NVIDIA GPUs, GTK4's default Vulkan renderer combined with 60 Hz
/// `Gdk.MemoryTexture` uploads can stall the GTK main thread in `nvidia_drm` /
/// `synchronize_rcu_normal`. Defaulting to `"gl"` avoids those kernel stalls while keeping
/// NVDEC decoding and GPU NV12/CICP presentation active. Explicit user overrides are preserved.
#[must_use]
pub fn preferred_linux_gsk_renderer(
    existing: Option<&str>,
    nvidia_present: bool,
) -> Option<&'static str> {
    if existing.is_some_and(|val| !val.trim().is_empty()) {
        return None;
    }
    nvidia_present.then_some("gl")
}

#[cfg(target_os = "linux")]
fn linux_nvidia_gpu_present() -> bool {
    const PROBE_PATHS: [&str; 3] = ["/dev/nvidia0", "/dev/nvidiactl", "/sys/module/nvidia_drm"];
    PROBE_PATHS.iter().any(|path| Path::new(path).exists())
}

#[cfg(not(target_os = "linux"))]
fn linux_nvidia_gpu_present() -> bool {
    false
}

/// Frame sink that spawns the native Linux GTK4 viewer (`apps/linux-viewer/quickmote_linux_viewer.py`)
/// and streams `QM2F` / `QM2M` / `QM2E` packets into its standard input via [`PipeViewerSink`],
/// optionally reading `QM3P` / `QM3I` remote input events from its standard output.
pub struct LinuxWindowSink {
    pipe: Option<PipeViewerSink<ChildStdin>>,
    input_stdout: Option<ChildStdout>,
    child: Option<Child>,
}

impl fmt::Debug for LinuxWindowSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxWindowSink")
            .field("pipe_open", &self.pipe.is_some())
            .field("input_stdout_available", &self.input_stdout.is_some())
            .field("child_active", &self.child.is_some())
            .finish()
    }
}

impl LinuxWindowSink {
    /// Resolves and spawns the Linux GTK4 viewer with optional M5 remote input capture over
    /// `stdout` (`QM3P` / `QM3I` including `"kind": "linux_key"`).
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer script cannot be located, `python3` cannot be
    /// spawned, or stdin/stdout pipes are unavailable.
    pub fn spawn_with_input(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
    ) -> Result<Self, M2Error> {
        Self::spawn_with_input_options(
            lang,
            window_title,
            viewer_bin,
            enable_input,
            input_mode,
            false,
        )
    }

    /// Resolves and spawns the Linux GTK4 viewer with explicit remote input and local cursor
    /// visibility flags.
    ///
    /// When `hide_local_cursor` is `true` (host embeds its cursor in the video stream), passes
    /// `--hide-local-cursor` so GTK4 hides the local Ubuntu cursor over the video surface.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if the viewer script cannot be located, `python3` cannot be
    /// spawned, or stdin/stdout pipes are unavailable.
    pub fn spawn_with_input_options(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
        hide_local_cursor: bool,
    ) -> Result<Self, M2Error> {
        Self::spawn_viewer(
            lang,
            window_title,
            viewer_bin,
            enable_input,
            input_mode,
            hide_local_cursor,
            false,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_viewer(
        lang: &str,
        window_title: Option<&str>,
        viewer_bin: Option<&Path>,
        enable_input: bool,
        input_mode: &str,
        hide_local_cursor: bool,
        app_window: bool,
        app_resize: bool,
        clipboard: Option<crate::viewer_clipboard::ViewerClipboard>,
    ) -> Result<Self, M2Error> {
        let script = resolve_linux_viewer_script(viewer_bin)?;
        let mut cmd = Command::new("python3");
        cmd.env_remove("QUICKMOTE_CLIPBOARD_FD");
        if let Some(bridge) = clipboard {
            bridge.attach(&mut cmd);
        }
        cmd.arg(&script).args(["--lang", lang]);
        if app_window {
            cmd.arg("--app-window");
            if app_resize {
                cmd.arg("--app-resize");
            }
        }
        if let Some(title) = window_title {
            if !title.is_empty() {
                cmd.args(["--title", title]);
            }
        }
        if enable_input {
            cmd.arg("--enable-input");
            cmd.args(["--input-mode", input_mode]);
            if hide_local_cursor {
                cmd.arg("--hide-local-cursor");
            }
            cmd.stdout(Stdio::piped());
        } else {
            cmd.stdout(Stdio::inherit());
        }
        cmd.stdin(Stdio::piped()).stderr(Stdio::inherit());
        let existing_renderer = std::env::var("GSK_RENDERER").ok();
        if let Some(renderer) =
            preferred_linux_gsk_renderer(existing_renderer.as_deref(), linux_nvidia_gpu_present())
        {
            cmd.env("GSK_RENDERER", renderer);
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| M2Error::Sink(format!("failed to spawn Linux GTK4 viewer: {err}")))?;

        let stdin = child.stdin.take().ok_or_else(|| {
            M2Error::Sink("failed to acquire Linux GTK4 viewer stdin pipe".to_string())
        })?;
        let input_stdout = if enable_input {
            Some(child.stdout.take().ok_or_else(|| {
                M2Error::Sink("failed to acquire Linux GTK4 viewer stdout input pipe".to_string())
            })?)
        } else {
            None
        };

        Ok(Self {
            pipe: Some(PipeViewerSink::new(stdin)),
            input_stdout,
            child: Some(child),
        })
    }

    /// Takes ownership of the piped Linux GTK4 viewer standard output carrying `QM3P`/`QM3I`
    /// remote input packets when spawned with `enable_input = true`.
    pub fn take_input_stdout(&mut self) -> Option<ChildStdout> {
        self.input_stdout.take()
    }

    /// Writes a compressed H.264 or HEVC Annex-B Access Unit (`QM2H`) directly to the Linux GTK4
    /// viewer's stdin pipe for in-process GStreamer hardware or software decoding.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if the pipe is already closed, validation fails, or writing fails.
    pub fn present_h264(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("Linux GTK4 viewer pipe is already closed".to_string()))?;
        pipe.present_h264(packet, dimensions)
    }
}

impl FrameSink for LinuxWindowSink {
    fn name(&self) -> &'static str {
        "linux-window"
    }

    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("Linux GTK4 viewer pipe is already closed".to_string()))?;
        pipe.present(frame)
    }

    fn supports_encoded_h264(&self) -> bool {
        true
    }

    fn present_encoded(
        &mut self,
        packet: &EncodedPacket,
        dimensions: VideoDimensions,
    ) -> Result<Duration, M2Error> {
        self.present_h264(packet, dimensions)
    }

    fn present_audio(&mut self, datagram: &AudioDatagram) -> Result<(), M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("Linux GTK4 viewer pipe is already closed".to_string()))?;
        pipe.present_audio(datagram)
    }

    fn publish_telemetry(&mut self, telemetry: &ViewerTelemetry) -> Result<(), M2Error> {
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| M2Error::Sink("Linux GTK4 viewer pipe is already closed".to_string()))?;
        pipe.publish_telemetry(telemetry)
    }

    fn finish(&mut self) -> Result<(), M2Error> {
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.finish();
            drop(pipe);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        Ok(())
    }
}

impl Drop for LinuxWindowSink {
    fn drop(&mut self) {
        if let Some(mut pipe) = self.pipe.take() {
            let _ = pipe.finish();
            drop(pipe);
        }
        if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}

/// Parses available GStreamer element factory names from either `gst-inspect-1.0` listing lines
/// (`plugin:  element: description`) or plain newline-delimited element names.
#[must_use]
pub fn parse_gst_inspect_elements(output: &str) -> Vec<String> {
    let mut elements = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let candidate = if let Some((plugin, rest)) = line.split_once(':') {
            // Skip summary lines such as "Total count: ..." where the prefix contains whitespace.
            if plugin.contains(char::is_whitespace) {
                continue;
            }
            let Some((element, _desc)) = rest.split_once(':') else {
                continue;
            };
            element.trim()
        } else if !line.contains(char::is_whitespace) {
            line
        } else {
            continue;
        };

        if !candidate.is_empty()
            && !candidate.contains(char::is_whitespace)
            && !elements.iter().any(|existing| existing == candidate)
        {
            elements.push(candidate.to_string());
        }
    }
    elements
}

/// Returns `true` when `elements` contains the required GStreamer pipeline elements (`appsrc`,
/// `appsink`, `capsfilter`) plus a matching parser and decoder for `codec` (including
/// `videoconvert` when only a libav software decoder is available).
#[must_use]
pub fn linux_gst_passthrough_supported_for_codec(elements: &HashSet<String>, codec: Codec) -> bool {
    if !elements.contains("appsrc")
        || !elements.contains("appsink")
        || !elements.contains("capsfilter")
    {
        return false;
    }

    match codec {
        Codec::H264 => {
            if !elements.contains("h264parse") {
                return false;
            }
            let has_hw = ["nvh264dec", "vah264dec", "vulkanh264dec"]
                .iter()
                .any(|dec| elements.contains(*dec));
            let has_sw = elements.contains("avdec_h264") && elements.contains("videoconvert");
            has_hw || has_sw
        }
        Codec::Hevc => {
            if !elements.contains("h265parse") {
                return false;
            }
            let has_hw = ["nvh265dec", "vah265dec", "vulkanh265dec"]
                .iter()
                .any(|dec| elements.contains(*dec));
            let has_sw = elements.contains("avdec_h265") && elements.contains("videoconvert");
            has_hw || has_sw
        }
        Codec::Av1 => false,
    }
}

/// Returns `true` when the provided GStreamer element list contains `appsrc`, `appsink`, and
/// `capsfilter` plus at least one matching parser and decoder pair for H.264 (`h264parse` + H.264
/// decoder) or HEVC (`h265parse` + H.265 decoder).
#[must_use]
pub fn linux_gst_passthrough_supported<S: AsRef<str>>(available_elements: &[S]) -> bool {
    let elements: HashSet<String> = available_elements
        .iter()
        .map(|entry| entry.as_ref().to_string())
        .collect();
    linux_gst_passthrough_supported_for_codec(&elements, Codec::H264)
        || linux_gst_passthrough_supported_for_codec(&elements, Codec::Hevc)
}

/// Extracts canonical hardware GStreamer decoder capability labels (`gst-nvdec`, `gst-vaapi`,
/// `gst-vulkan`) from a list of discovered GStreamer element factory names for any supported
/// codec.
#[must_use]
pub fn linux_gst_hw_decoders_from_elements<S: AsRef<str>>(available_elements: &[S]) -> Vec<String> {
    let has = |target: &str| available_elements.iter().any(|e| e.as_ref() == target);
    let mut caps = Vec::new();
    if has("nvh264dec") || has("nvh265dec") {
        caps.push("gst-nvdec".to_string());
    }
    if has("vah264dec") || has("vah265dec") {
        caps.push("gst-vaapi".to_string());
    }
    if has("vulkanh264dec") || has("vulkanh265dec") {
        caps.push("gst-vulkan".to_string());
    }
    caps
}

/// Extracts canonical hardware GStreamer decoder capability labels (`gst-nvdec`, `gst-vaapi`,
/// `gst-vulkan`) matching a specific video `codec`.
#[must_use]
pub fn linux_gst_hw_decoders_from_elements_for_codec<S: AsRef<str>>(
    available_elements: &[S],
    codec: Codec,
) -> Vec<String> {
    let has = |target: &str| available_elements.iter().any(|e| e.as_ref() == target);
    let mut caps = Vec::new();
    match codec {
        Codec::H264 => {
            if has("nvh264dec") {
                caps.push("gst-nvdec".to_string());
            }
            if has("vah264dec") {
                caps.push("gst-vaapi".to_string());
            }
            if has("vulkanh264dec") {
                caps.push("gst-vulkan".to_string());
            }
        }
        Codec::Hevc => {
            if has("nvh265dec") {
                caps.push("gst-nvdec".to_string());
            }
            if has("vah265dec") {
                caps.push("gst-vaapi".to_string());
            }
            if has("vulkanh265dec") {
                caps.push("gst-vulkan".to_string());
            }
        }
        Codec::Av1 => {}
    }
    caps
}

fn probe_linux_gst_elements() -> &'static [String] {
    static ELEMENTS: OnceLock<Vec<String>> = OnceLock::new();
    ELEMENTS.get_or_init(|| {
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
        #[cfg(target_os = "linux")]
        {
            const PY_PROBE: &str = "\
import gi
gi.require_version('Gst', '1.0')
from gi.repository import Gst
Gst.init(None)
for name in ('appsrc', 'appsink', 'capsfilter', 'videoconvert', 'h264parse', 'h265parse', 'nvh264dec', 'nvh265dec', 'vah264dec', 'vah265dec', 'vulkanh264dec', 'vulkanh265dec', 'avdec_h264', 'avdec_h265'):
    if Gst.ElementFactory.find(name) is not None:
        print(name)
";
            // Only probe through Python PyGObject (`gi.repository.Gst`): if Python cannot load
            // GStreamer bindings, the Linux GTK4 viewer cannot use GStreamer passthrough either.
            let mut cmd = Command::new("python3");
            cmd.args(["-c", PY_PROBE]);
            if let Ok(output) =
                crate::m6_mvp::run_command_with_timeout(&mut cmd, Duration::from_secs(5))
            {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    return parse_gst_inspect_elements(&stdout);
                }
            }
            Vec::new()
        }
    })
}

fn probe_linux_gst_element_set() -> &'static HashSet<String> {
    static ELEMENT_SET: OnceLock<HashSet<String>> = OnceLock::new();
    ELEMENT_SET.get_or_init(|| probe_linux_gst_elements().iter().cloned().collect())
}

/// Returns `true` when the local Linux host can decode `codec` via Python PyGObject GStreamer
/// in-process `QM2H` passthrough.
#[must_use]
pub fn is_linux_gst_decoder_available_for_codec(codec: Codec) -> bool {
    linux_gst_passthrough_supported_for_codec(probe_linux_gst_element_set(), codec)
}

/// Returns `true` when the local Linux host has GStreamer `appsrc`, `appsink`, `capsfilter`, an
/// H.264/HEVC parser, and at least one matching video decoder element available for in-process
/// `QM2H` passthrough.
///
/// The probe result is cached once per process via [`OnceLock`].
#[must_use]
pub fn is_linux_gst_decoder_available() -> bool {
    is_linux_gst_decoder_available_for_codec(Codec::H264)
        || is_linux_gst_decoder_available_for_codec(Codec::Hevc)
}

/// Returns cached GStreamer hardware decoder capability identifiers (`gst-nvdec`, `gst-vaapi`,
/// `gst-vulkan`) discovered on the local Linux host across H.264 and HEVC.
#[must_use]
pub fn probe_linux_gst_hw_decoders() -> Vec<String> {
    linux_gst_hw_decoders_from_elements(probe_linux_gst_elements())
}

/// Returns cached GStreamer hardware decoder capability identifiers (`gst-nvdec`, `gst-vaapi`,
/// `gst-vulkan`) discovered on the local Linux host for a specific video `codec`.
#[must_use]
pub fn probe_linux_gst_hw_decoders_for_codec(codec: Codec) -> Vec<String> {
    linux_gst_hw_decoders_from_elements_for_codec(probe_linux_gst_elements(), codec)
}
