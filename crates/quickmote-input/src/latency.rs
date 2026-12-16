//! Click-to-display latency measurement, BGRA ROI color-change detection, and nearest-rank
//! percentile summarization against Quickmote MVP latency targets.

use std::time::Duration;

use crate::error::InputError;

/// MVP median (P50) click-to-display latency target in milliseconds (`<= 30 ms`).
pub const MVP_P50_TARGET_MS: f64 = 30.0;

/// MVP 95th-percentile (P95) click-to-display latency target in milliseconds (`<= 50 ms`).
pub const MVP_P95_TARGET_MS: f64 = 50.0;

/// MVP 99th-percentile (P99) click-to-display latency target in milliseconds (`<= 80 ms`).
pub const MVP_P99_TARGET_MS: f64 = 80.0;

/// Rectangular pixel region of interest (ROI) within a decoded video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRegion {
    /// Horizontal origin of the region in pixels.
    pub x: u32,
    /// Vertical origin of the region in pixels.
    pub y: u32,
    /// Region width in pixels (must be non-zero).
    pub width: u32,
    /// Region height in pixels (must be non-zero).
    pub height: u32,
}

impl PixelRegion {
    /// Constructs a centered square (or clamped rectangle) ROI of side length `box_size` inside
    /// a `frame_width x frame_height` frame.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `frame_width`, `frame_height`, or `box_size`
    /// is zero.
    pub fn center_box(
        frame_width: u32,
        frame_height: u32,
        box_size: u32,
    ) -> Result<Self, InputError> {
        if frame_width == 0 || frame_height == 0 || box_size == 0 {
            return Err(InputError::InvalidArgument(
                "frame_width, frame_height, and box_size must be greater than zero".to_owned(),
            ));
        }
        let width = box_size.min(frame_width);
        let height = box_size.min(frame_height);
        let x = (frame_width - width) / 2;
        let y = (frame_height - height) / 2;
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// Validates that this region has non-zero dimensions and fits completely within
    /// `frame_width x frame_height`.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if the region is empty or exceeds frame bounds.
    pub fn validate(&self, frame_width: u32, frame_height: u32) -> Result<(), InputError> {
        if self.width == 0 || self.height == 0 {
            return Err(InputError::InvalidArgument(
                "pixel region width and height must be greater than zero".to_owned(),
            ));
        }
        let right = self.x.checked_add(self.width).ok_or_else(|| {
            InputError::InvalidArgument("pixel region x + width overflow".to_owned())
        })?;
        let bottom = self.y.checked_add(self.height).ok_or_else(|| {
            InputError::InvalidArgument("pixel region y + height overflow".to_owned())
        })?;
        if right > frame_width || bottom > frame_height {
            return Err(InputError::InvalidArgument(format!(
                "pixel region ({}, {}, {}x{}) exceeds frame bounds {}x{}",
                self.x, self.y, self.width, self.height, frame_width, frame_height
            )));
        }
        Ok(())
    }
}

/// Mean RGB color sampled from a decoded frame region (`0.0..=255.0` per channel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbColor {
    /// Mean red channel value (`0.0..=255.0`).
    pub r: f64,
    /// Mean green channel value (`0.0..=255.0`).
    pub g: f64,
    /// Mean blue channel value (`0.0..=255.0`).
    pub b: f64,
}

impl RgbColor {
    /// Computes the Euclidean RGB color distance between `self` and `other`.
    #[must_use]
    pub fn euclidean_distance(&self, other: &Self) -> f64 {
        let dr = self.r - other.r;
        let dg = self.g - other.g;
        let db = self.b - other.b;
        (dr * dr + dg * dg + db * db).sqrt()
    }
}

/// Computes the exact mean [`RgbColor`] inside `roi` from a tightly packed BGRA8 frame buffer
/// (`[B, G, R, A]` byte order per pixel).
///
/// # Errors
///
/// Returns [`InputError::InvalidArgument`] if `frame_width` or `frame_height` is zero, `roi`
/// is out of bounds, or `bgra.len()` does not match `frame_width * frame_height * 4`.
pub fn sample_bgra_region(
    bgra: &[u8],
    frame_width: u32,
    frame_height: u32,
    roi: PixelRegion,
) -> Result<RgbColor, InputError> {
    if frame_width == 0 || frame_height == 0 {
        return Err(InputError::InvalidArgument(
            "frame_width and frame_height must be greater than zero".to_owned(),
        ));
    }
    roi.validate(frame_width, frame_height)?;

    let width_usize = usize::try_from(frame_width)
        .map_err(|_| InputError::InvalidArgument("frame_width exceeds usize".to_owned()))?;
    let height_usize = usize::try_from(frame_height)
        .map_err(|_| InputError::InvalidArgument("frame_height exceeds usize".to_owned()))?;
    let expected_bytes = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| InputError::InvalidArgument("BGRA buffer size overflow".to_owned()))?;

    if bgra.len() != expected_bytes {
        return Err(InputError::InvalidArgument(format!(
            "BGRA buffer length {} does not match expected {} bytes for {}x{}",
            bgra.len(),
            expected_bytes,
            frame_width,
            frame_height
        )));
    }

    let mut sum_r = 0.0_f64;
    let mut sum_g = 0.0_f64;
    let mut sum_b = 0.0_f64;

    let start_y = roi.y as usize;
    let end_y = (roi.y + roi.height) as usize;
    let start_x = roi.x as usize;
    let end_x = (roi.x + roi.width) as usize;

    for y in start_y..end_y {
        let row_offset = y * width_usize;
        for x in start_x..end_x {
            let idx = (row_offset + x) * 4;
            sum_b += f64::from(bgra[idx]);
            sum_g += f64::from(bgra[idx + 1]);
            sum_r += f64::from(bgra[idx + 2]);
        }
    }

    let pixel_count = f64::from(roi.width) * f64::from(roi.height);
    Ok(RgbColor {
        r: sum_r / pixel_count,
        g: sum_g / pixel_count,
        b: sum_b / pixel_count,
    })
}

/// Stateful ROI color-transition detector used to pinpoint the exact decoded frame that reflects
/// a host click response.
#[derive(Debug, Clone)]
pub struct RegionColorDetector {
    roi: PixelRegion,
    change_threshold: f64,
    baseline: Option<RgbColor>,
}

impl RegionColorDetector {
    /// Creates a new [`RegionColorDetector`] monitoring `roi` with Euclidean RGB threshold
    /// `change_threshold`.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `roi` has zero width/height or
    /// `change_threshold` is non-positive or non-finite.
    pub fn new(roi: PixelRegion, change_threshold: f64) -> Result<Self, InputError> {
        if roi.width == 0 || roi.height == 0 {
            return Err(InputError::InvalidArgument(
                "detector ROI width and height must be greater than zero".to_owned(),
            ));
        }
        if !change_threshold.is_finite() || change_threshold <= 0.0 {
            return Err(InputError::InvalidArgument(
                "change_threshold must be a finite positive number".to_owned(),
            ));
        }
        Ok(Self {
            roi,
            change_threshold,
            baseline: None,
        })
    }

    /// Returns the configured region of interest.
    #[must_use]
    pub const fn roi(&self) -> PixelRegion {
        self.roi
    }

    /// Returns the Euclidean RGB color distance required to register a transition.
    #[must_use]
    pub const fn change_threshold(&self) -> f64 {
        self.change_threshold
    }

    /// Returns the currently tracked baseline color, if initialized.
    #[must_use]
    pub const fn baseline(&self) -> Option<RgbColor> {
        self.baseline
    }

    /// Explicitly sets or overrides the baseline color for subsequent transition checks.
    pub fn set_baseline(&mut self, color: RgbColor) {
        self.baseline = Some(color);
    }

    /// Clears the baseline color so the next observed sample establishes a fresh baseline.
    pub fn reset(&mut self) {
        self.baseline = None;
    }

    /// Observes a sampled [`RgbColor`].
    ///
    /// The first observation establishes the baseline and returns `None`. Subsequent observations
    /// return `Some(distance)` and advance the baseline whenever `distance >= change_threshold`.
    pub fn observe_color(&mut self, color: RgbColor) -> Option<f64> {
        let Some(base) = self.baseline else {
            self.baseline = Some(color);
            return None;
        };
        let distance = base.euclidean_distance(&color);
        if distance >= self.change_threshold {
            self.baseline = Some(color);
            Some(distance)
        } else {
            None
        }
    }

    /// Samples `roi` from a BGRA8 frame and returns `Ok(Some(distance))` if a color transition
    /// exceeding `change_threshold` occurred.
    ///
    /// # Errors
    ///
    /// Propagates any validation error from [`sample_bgra_region`].
    pub fn observe_bgra_frame(
        &mut self,
        bgra: &[u8],
        frame_width: u32,
        frame_height: u32,
    ) -> Result<Option<f64>, InputError> {
        let color = sample_bgra_region(bgra, frame_width, frame_height, self.roi)?;
        Ok(self.observe_color(color))
    }
}

/// Summary distribution of measured click-to-display latencies in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatencyPercentilesMs {
    /// Minimum observed latency in milliseconds (`0.0` when empty).
    pub min: f64,
    /// Arithmetic mean latency in milliseconds (`0.0` when empty).
    pub mean: f64,
    /// Exact nearest-rank 50th percentile (median) in milliseconds (`0.0` when empty).
    pub p50: f64,
    /// Exact nearest-rank 95th percentile in milliseconds (`0.0` when empty).
    pub p95: f64,
    /// Exact nearest-rank 99th percentile in milliseconds (`0.0` when empty).
    pub p99: f64,
    /// Maximum observed latency in milliseconds (`0.0` when empty).
    pub max: f64,
}

impl LatencyPercentilesMs {
    /// Computes exact nearest-rank summary statistics from a slice of millisecond samples.
    #[must_use]
    pub fn from_samples(samples_ms: &[f64]) -> Self {
        if samples_ms.is_empty() {
            return Self {
                min: 0.0,
                mean: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                max: 0.0,
            };
        }

        let mut sorted: Vec<f64> = samples_ms
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .collect();
        if sorted.is_empty() {
            return Self {
                min: 0.0,
                mean: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                max: 0.0,
            };
        }
        sorted.sort_by(f64::total_cmp);

        let sum: f64 = sorted.iter().sum();
        let mean = sum / (sorted.len() as f64);

        Self {
            min: sorted[0],
            mean,
            p50: nearest_rank_percent(&sorted, 50),
            p95: nearest_rank_percent(&sorted, 95),
            p99: nearest_rank_percent(&sorted, 99),
            max: sorted[sorted.len() - 1],
        }
    }
}

fn nearest_rank_percent(sorted: &[f64], percentile: usize) -> f64 {
    debug_assert!(!sorted.is_empty());
    let len = sorted.len();
    let rank = len.saturating_mul(percentile).div_ceil(100).clamp(1, len);
    sorted[rank - 1]
}

/// Evaluation of measured click-to-display percentiles against Quickmote MVP latency targets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MvpLatencyTargetCheck {
    /// Target ceiling for P50 latency in milliseconds (`30.0`).
    pub p50_target_ms: f64,
    /// Target ceiling for P95 latency in milliseconds (`50.0`).
    pub p95_target_ms: f64,
    /// Target ceiling for P99 latency in milliseconds (`80.0`).
    pub p99_target_ms: f64,
    /// Whether observed P50 meets [`Self::p50_target_ms`].
    pub meets_p50: bool,
    /// Whether observed P95 meets [`Self::p95_target_ms`].
    pub meets_p95: bool,
    /// Whether observed P99 meets [`Self::p99_target_ms`].
    pub meets_p99: bool,
}

impl MvpLatencyTargetCheck {
    /// Evaluates `latency_ms` against the MVP targets (`30 / 50 / 80 ms`).
    ///
    /// When `has_samples` is `false`, all `meets_*` booleans are `false`.
    #[must_use]
    pub fn evaluate(latency_ms: &LatencyPercentilesMs, has_samples: bool) -> Self {
        Self {
            p50_target_ms: MVP_P50_TARGET_MS,
            p95_target_ms: MVP_P95_TARGET_MS,
            p99_target_ms: MVP_P99_TARGET_MS,
            meets_p50: has_samples && latency_ms.p50 <= MVP_P50_TARGET_MS,
            meets_p95: has_samples && latency_ms.p95 <= MVP_P95_TARGET_MS,
            meets_p99: has_samples && latency_ms.p99 <= MVP_P99_TARGET_MS,
        }
    }

    /// Returns `true` only when P50, P95, and P99 all meet their respective MVP targets.
    #[must_use]
    pub const fn meets_all(&self) -> bool {
        self.meets_p50 && self.meets_p95 && self.meets_p99
    }
}

/// Aggregate result emitted by [`ClickLatencyCollector::summarize`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickLatencySummary {
    /// Total click probes sent (`clicks_detected + clicks_timed_out`).
    pub clicks_sent: u64,
    /// Click probes whose visual response was detected in a decoded frame.
    pub clicks_detected: u64,
    /// Click probes that timed out without a detected visual response.
    pub clicks_timed_out: u64,
    /// Distribution of detected click-to-display latencies in milliseconds.
    pub latency_ms: LatencyPercentilesMs,
    /// Longest observed inter-frame gap (freeze duration) in milliseconds.
    pub longest_freeze_ms: f64,
    /// MVP latency target compliance check (`P50 <= 30ms`, `P95 <= 50ms`, `P99 <= 80ms`).
    pub mvp_targets: MvpLatencyTargetCheck,
}

/// Accumulates click-to-display probe durations, timeouts, and inter-frame gaps.
#[derive(Debug, Default, Clone)]
pub struct ClickLatencyCollector {
    samples_ms: Vec<f64>,
    clicks_timed_out: u64,
    longest_freeze_ms: f64,
}

impl ClickLatencyCollector {
    /// Creates an empty [`ClickLatencyCollector`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a successfully detected click-to-display latency sample.
    pub fn record_click_latency(&mut self, duration: Duration) {
        self.samples_ms.push(duration.as_secs_f64() * 1000.0);
    }

    /// Records a click probe that timed out before a visual change was detected.
    pub fn record_timeout(&mut self) {
        self.clicks_timed_out = self.clicks_timed_out.saturating_add(1);
    }

    /// Records an inter-frame display gap to track the longest observed freeze duration.
    pub fn record_frame_gap(&mut self, gap: Duration) {
        let gap_ms = gap.as_secs_f64() * 1000.0;
        if gap_ms > self.longest_freeze_ms {
            self.longest_freeze_ms = gap_ms;
        }
    }

    /// Returns the raw slice of recorded latency samples in milliseconds.
    #[must_use]
    pub fn samples_ms(&self) -> &[f64] {
        &self.samples_ms
    }

    /// Computes a [`ClickLatencySummary`] over all recorded probes and frame gaps.
    #[must_use]
    pub fn summarize(&self) -> ClickLatencySummary {
        let clicks_detected = self.samples_ms.len() as u64;
        let clicks_sent = clicks_detected.saturating_add(self.clicks_timed_out);
        let latency_ms = LatencyPercentilesMs::from_samples(&self.samples_ms);
        let mvp_targets = MvpLatencyTargetCheck::evaluate(&latency_ms, clicks_detected > 0);
        ClickLatencySummary {
            clicks_sent,
            clicks_detected,
            clicks_timed_out: self.clicks_timed_out,
            latency_ms,
            longest_freeze_ms: self.longest_freeze_ms,
            mvp_targets,
        }
    }
}
