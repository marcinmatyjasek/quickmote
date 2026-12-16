//! Latency percentiles, FPS, bitrate, and dropped-frame telemetry for the media pipeline.

use crate::types::EncodedPacket;

/// Summary statistics (in milliseconds) for a distribution of latency samples.
///
/// Percentiles use the deterministic **nearest-rank** method: given `n` ascending sorted samples
/// and integer percentile `p`, the zero-based index is `ceil(p * n / 100) - 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct PercentileSummary {
    /// Number of latency samples included in this summary.
    pub count: usize,
    /// Minimum observed latency in milliseconds (`0.0` when `count == 0`).
    pub min_ms: f64,
    /// Arithmetic mean latency in milliseconds (`0.0` when `count == 0`).
    pub mean_ms: f64,
    /// 50th percentile (median) latency in milliseconds.
    pub p50_ms: f64,
    /// 95th percentile latency in milliseconds.
    pub p95_ms: f64,
    /// 99th percentile latency in milliseconds.
    pub p99_ms: f64,
    /// Maximum observed latency in milliseconds (`0.0` when `count == 0`).
    pub max_ms: f64,
}

impl PercentileSummary {
    /// Computes nearest-rank percentile statistics in milliseconds from raw microsecond durations.
    #[must_use]
    pub fn from_micros(samples_us: &[u64]) -> Self {
        if samples_us.is_empty() {
            return Self {
                count: 0,
                min_ms: 0.0,
                mean_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                p99_ms: 0.0,
                max_ms: 0.0,
            };
        }

        let mut sorted = samples_us.to_vec();
        sorted.sort_unstable();

        let count = sorted.len();
        let sum_us: u128 = sorted.iter().map(|&v| u128::from(v)).sum();
        let mean_ms = (sum_us as f64) / (count as f64) / 1_000.0;

        Self {
            count,
            min_ms: sorted[0] as f64 / 1_000.0,
            mean_ms,
            p50_ms: nearest_rank(&sorted, 50) as f64 / 1_000.0,
            p95_ms: nearest_rank(&sorted, 95) as f64 / 1_000.0,
            p99_ms: nearest_rank(&sorted, 99) as f64 / 1_000.0,
            max_ms: sorted[count - 1] as f64 / 1_000.0,
        }
    }
}

/// Computes the nearest-rank percentile value from a non-empty ascending sorted slice.
///
/// Uses integer ceiling division `(n * p).div_ceil(100) - 1` to avoid floating-point rounding drift.
fn nearest_rank(sorted: &[u64], percentile: u128) -> u64 {
    let n = sorted.len() as u128;
    let rank = (n * percentile).div_ceil(100);
    let idx = usize::try_from(rank.saturating_sub(1))
        .unwrap_or(sorted.len() - 1)
        .min(sorted.len() - 1);
    sorted[idx]
}

/// Aggregated throughput, drop-rate, and latency summary for an encoding run.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineMetricsSummary {
    /// Total frames submitted into the media pipeline.
    pub frames_submitted: u64,
    /// Total encoded packets produced.
    pub frames_encoded: u64,
    /// Total frames dropped before or during encoding.
    pub frames_dropped: u64,
    /// Percentage of submitted frames that were dropped (`0.0` if none submitted).
    pub drop_rate_percent: f64,
    /// Total encoded packets flagged as IDR keyframes.
    pub keyframes: u64,
    /// Total encoded payload size in bytes.
    pub total_bytes: u64,
    /// Total measurement window duration in milliseconds.
    pub elapsed_ms: f64,
    /// Effective encoded frame rate (`frames_encoded / elapsed_seconds`, or `0.0` if elapsed is 0).
    pub achieved_fps: f64,
    /// Average encoded bitrate in kilobits per second (`0.0` if elapsed is 0).
    pub avg_bitrate_kbps: f64,
    /// Per-frame capture latency summary in milliseconds.
    pub capture_ms: PercentileSummary,
    /// Per-frame encode latency summary in milliseconds.
    pub encode_ms: PercentileSummary,
    /// Per-frame total capture-to-encoded latency summary in milliseconds.
    pub total_ms: PercentileSummary,
}

/// Incremental collector recording submitted frames, dropped frames, and encoded packets.
#[derive(Debug, Default, Clone)]
pub struct MetricsCollector {
    frames_submitted: u64,
    frames_encoded: u64,
    frames_dropped: u64,
    keyframes: u64,
    total_bytes: u64,
    capture_us: Vec<u64>,
    encode_us: Vec<u64>,
    total_us: Vec<u64>,
}

impl MetricsCollector {
    /// Creates an empty [`MetricsCollector`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that a captured frame was submitted to the pipeline.
    pub fn record_submitted(&mut self) {
        self.frames_submitted = self.frames_submitted.saturating_add(1);
    }

    /// Records that a frame was dropped before encoding completed.
    pub fn record_dropped(&mut self) {
        self.frames_dropped = self.frames_dropped.saturating_add(1);
    }

    /// Records an encoded packet's byte size, keyframe flag, and latency breakdown.
    pub fn record_encoded(&mut self, packet: &EncodedPacket) {
        self.frames_encoded = self.frames_encoded.saturating_add(1);
        if packet.is_keyframe {
            self.keyframes = self.keyframes.saturating_add(1);
        }
        self.total_bytes = self.total_bytes.saturating_add(packet.payload.len() as u64);
        self.capture_us.push(packet.capture_duration_us());
        self.encode_us.push(packet.encode_duration_us());
        self.total_us.push(packet.total_duration_us());
    }

    /// Produces a [`PipelineMetricsSummary`] over a measurement window of `elapsed_us` microseconds.
    #[must_use]
    pub fn summarize(&self, elapsed_us: u64) -> PipelineMetricsSummary {
        let elapsed_ms = elapsed_us as f64 / 1_000.0;
        let drop_rate_percent = if self.frames_submitted == 0 {
            0.0
        } else {
            (self.frames_dropped as f64 / self.frames_submitted as f64) * 100.0
        };
        let (achieved_fps, avg_bitrate_kbps) = if elapsed_us == 0 {
            (0.0, 0.0)
        } else {
            let elapsed_secs = elapsed_us as f64 / 1_000_000.0;
            let fps = self.frames_encoded as f64 / elapsed_secs;
            let kbps = (self.total_bytes as f64 * 8.0) / elapsed_ms;
            (fps, kbps)
        };

        PipelineMetricsSummary {
            frames_submitted: self.frames_submitted,
            frames_encoded: self.frames_encoded,
            frames_dropped: self.frames_dropped,
            drop_rate_percent,
            keyframes: self.keyframes,
            total_bytes: self.total_bytes,
            elapsed_ms,
            achieved_fps,
            avg_bitrate_kbps,
            capture_ms: PercentileSummary::from_micros(&self.capture_us),
            encode_ms: PercentileSummary::from_micros(&self.encode_us),
            total_ms: PercentileSummary::from_micros(&self.total_us),
        }
    }
}
