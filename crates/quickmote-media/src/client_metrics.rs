//! Client-side video streaming telemetry: datagrams, frame drop breakdown, FPS, bitrate, and
//! per-stage latency percentiles (capture, encode, decode, render, and RTT).

use std::fmt;

use crate::decoder::DecodedFrame;
use crate::metrics::PercentileSummary;

/// Reason a video frame was dropped on the client side before presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameDropKind {
    /// Frame was incomplete due to missing or late network datagram fragments.
    NetworkIncomplete,
    /// Inter-frame (P-frame) was skipped while waiting for an IDR keyframe dependency.
    DependencySkip,
    /// Decoded frame was superseded or skipped prior to rendering to keep live latency low.
    RenderSkip,
}

impl FrameDropKind {
    /// Returns the canonical lowercase string identifier for this drop category.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NetworkIncomplete => "network-incomplete",
            Self::DependencySkip => "dependency-skip",
            Self::RenderSkip => "render-skip",
        }
    }
}

impl fmt::Display for FrameDropKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Aggregated client-side throughput, drop-rate, and per-stage latency summary.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientVideoMetricsSummary {
    /// Total complete encoded frames reassembled from incoming network packets.
    pub frames_received: u64,
    /// Total frames successfully decoded into uncompressed pixel buffers.
    pub frames_decoded: u64,
    /// Total decoded frames presented/rendered on the client.
    pub frames_rendered: u64,
    /// Frames dropped due to incomplete network reassembly.
    pub frames_dropped_network: u64,
    /// Frames skipped because decoder was waiting for an IDR keyframe dependency.
    pub frames_dropped_dependency: u64,
    /// Decoded frames skipped before presentation to avoid queue buildup.
    pub frames_dropped_render: u64,
    /// Total dropped frames across all categories (`network + dependency + render`).
    pub frames_dropped_total: u64,
    /// Percentage of accounted frames (`frames_rendered + frames_dropped_total`) that were dropped
    /// (`0.0` if no frames were accounted).
    pub drop_rate_percent: f64,
    /// Total decoded frames that were IDR keyframes.
    pub keyframes_decoded: u64,
    /// Total keyframe (PLI/IDR) requests sent back to the host.
    pub keyframe_requests_sent: u64,
    /// Total video datagrams received over the transport.
    pub datagrams_received: u64,
    /// Total video datagram bytes received over the transport.
    pub total_bytes_received: u64,
    /// Total measurement window duration in milliseconds.
    pub elapsed_ms: f64,
    /// Effective rendered frame rate (`frames_rendered / elapsed_seconds`, or `0.0` if elapsed is 0).
    pub achieved_fps: f64,
    /// Average received video bitrate in kilobits per second (`0.0` if elapsed is 0).
    pub avg_bitrate_kbps: f64,
    /// Host capture latency summary in milliseconds (from decoded frame metadata).
    pub capture_ms: PercentileSummary,
    /// Host encode latency summary in milliseconds (from decoded frame metadata).
    pub encode_ms: PercentileSummary,
    /// Client decode latency summary in milliseconds.
    pub decode_ms: PercentileSummary,
    /// Client render/present latency summary in milliseconds.
    pub render_ms: PercentileSummary,
    /// Measured transport round-trip time summary in milliseconds.
    pub rtt_ms: PercentileSummary,
}

/// Incremental collector recording client video receive, decode, render, drop, and RTT telemetry.
#[derive(Debug, Default, Clone)]
pub struct ClientVideoMetricsCollector {
    frames_received: u64,
    frames_decoded: u64,
    frames_rendered: u64,
    frames_dropped_network: u64,
    frames_dropped_dependency: u64,
    frames_dropped_render: u64,
    keyframes_decoded: u64,
    keyframe_requests_sent: u64,
    datagrams_received: u64,
    total_bytes_received: u64,
    capture_us: Vec<u64>,
    encode_us: Vec<u64>,
    decode_us: Vec<u64>,
    render_us: Vec<u64>,
    rtt_us: Vec<u64>,
}

impl ClientVideoMetricsCollector {
    /// Creates an empty [`ClientVideoMetricsCollector`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records receipt of a network datagram of `bytes` length.
    pub fn record_datagram(&mut self, bytes: usize) {
        self.datagrams_received = self.datagrams_received.saturating_add(1);
        self.total_bytes_received = self.total_bytes_received.saturating_add(bytes as u64);
    }

    /// Records that a complete encoded video frame was reassembled from incoming datagrams.
    pub fn record_frame_received(&mut self) {
        self.frames_received = self.frames_received.saturating_add(1);
    }

    /// Records a successfully decoded frame along with its capture, encode, and decode durations.
    pub fn record_frame_decoded(&mut self, frame: &DecodedFrame) {
        self.frames_decoded = self.frames_decoded.saturating_add(1);
        if frame.is_keyframe {
            self.keyframes_decoded = self.keyframes_decoded.saturating_add(1);
        }
        self.capture_us.push(frame.capture_duration_us());
        self.encode_us.push(frame.encode_duration_us());
        self.decode_us.push(frame.decode_duration_us());
    }

    /// Records a rendered frame and its render/present duration in microseconds.
    pub fn record_frame_rendered(&mut self, render_duration_us: u64) {
        self.frames_rendered = self.frames_rendered.saturating_add(1);
        self.render_us.push(render_duration_us);
    }

    /// Records a dropped frame classified by [`FrameDropKind`].
    pub fn record_frame_dropped(&mut self, kind: FrameDropKind) {
        match kind {
            FrameDropKind::NetworkIncomplete => {
                self.frames_dropped_network = self.frames_dropped_network.saturating_add(1);
            }
            FrameDropKind::DependencySkip => {
                self.frames_dropped_dependency = self.frames_dropped_dependency.saturating_add(1);
            }
            FrameDropKind::RenderSkip => {
                self.frames_dropped_render = self.frames_dropped_render.saturating_add(1);
            }
        }
    }

    /// Records that a keyframe request was sent to the host.
    pub fn record_keyframe_request(&mut self) {
        self.keyframe_requests_sent = self.keyframe_requests_sent.saturating_add(1);
    }

    /// Records a measured transport round-trip time sample in microseconds.
    pub fn record_rtt_us(&mut self, rtt_us: u64) {
        self.rtt_us.push(rtt_us);
    }

    /// Produces a [`ClientVideoMetricsSummary`] over a measurement window of `elapsed_us`
    /// microseconds.
    ///
    /// `drop_rate_percent` is computed over total accounted frames
    /// (`frames_rendered + frames_dropped_total`), returning `0.0` when zero frames are accounted.
    #[must_use]
    pub fn summarize(&self, elapsed_us: u64) -> ClientVideoMetricsSummary {
        let frames_dropped_total = self
            .frames_dropped_network
            .saturating_add(self.frames_dropped_dependency)
            .saturating_add(self.frames_dropped_render);
        let frames_accounted = self.frames_rendered.saturating_add(frames_dropped_total);
        let drop_rate_percent = if frames_accounted == 0 {
            0.0
        } else {
            (frames_dropped_total as f64 / frames_accounted as f64) * 100.0
        };

        let elapsed_ms = elapsed_us as f64 / 1_000.0;
        let (achieved_fps, avg_bitrate_kbps) = if elapsed_us == 0 {
            (0.0, 0.0)
        } else {
            let elapsed_secs = elapsed_us as f64 / 1_000_000.0;
            let fps = self.frames_rendered as f64 / elapsed_secs;
            let kbps = (self.total_bytes_received as f64 * 8.0) / elapsed_ms;
            (fps, kbps)
        };

        ClientVideoMetricsSummary {
            frames_received: self.frames_received,
            frames_decoded: self.frames_decoded,
            frames_rendered: self.frames_rendered,
            frames_dropped_network: self.frames_dropped_network,
            frames_dropped_dependency: self.frames_dropped_dependency,
            frames_dropped_render: self.frames_dropped_render,
            frames_dropped_total,
            drop_rate_percent,
            keyframes_decoded: self.keyframes_decoded,
            keyframe_requests_sent: self.keyframe_requests_sent,
            datagrams_received: self.datagrams_received,
            total_bytes_received: self.total_bytes_received,
            elapsed_ms,
            achieved_fps,
            avg_bitrate_kbps,
            capture_ms: PercentileSummary::from_micros(&self.capture_us),
            encode_ms: PercentileSummary::from_micros(&self.encode_us),
            decode_ms: PercentileSummary::from_micros(&self.decode_us),
            render_ms: PercentileSummary::from_micros(&self.render_us),
            rtt_ms: PercentileSummary::from_micros(&self.rtt_us),
        }
    }
}
