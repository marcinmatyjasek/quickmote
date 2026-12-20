//! Adaptive bitrate/quality control, motion-to-sharpness restoration, and intentional versus
//! unintended frame-drop accounting.

use std::fmt;

use crate::types::MediaError;

/// Operating mode selected by [`AdaptiveQualityController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdaptationMode {
    /// Balanced steady-state streaming under clean network conditions.
    Normal,
    /// Prioritizes smooth playback cadence and low input latency during rapid visual motion.
    MotionSmooth,
    /// Restores crisp text sharpness after rapid motion subsides into a still desktop view.
    StillSharpnessRestore,
    /// Reduces bitrate (and gracefully steps down FPS near minimum bitrate) under congestion.
    CongestionBackoff,
}

impl AdaptationMode {
    /// Returns the canonical lowercase string identifier for this adaptation mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::MotionSmooth => "motion-smooth",
            Self::StillSharpnessRestore => "still-sharpness-restore",
            Self::CongestionBackoff => "congestion-backoff",
        }
    }
}

impl fmt::Display for AdaptationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level streaming quality profile controlling bitrate scaling, frame-rate targets,
/// congestion sensitivity, and still-image sharpness restoration cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QualityProfile {
    /// Automatic balanced defaults suitable for general desktop streaming.
    #[default]
    Auto,
    /// Optimized for IDEs, terminals, and dense text: higher bitrate and rapid sharpness restore.
    Coding,
    /// Balanced visual fidelity and latency for mixed desktop and media workloads.
    Balanced,
    /// Minimizes end-to-end latency with leaner bitrates and stricter congestion backoff.
    UltraLowLatency,
    /// Maximizes visual sharpness and detail with generous bitrate headroom.
    MaximumQuality,
}

impl QualityProfile {
    /// Returns the canonical lowercase CLI/telemetry identifier for this quality profile.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Coding => "coding",
            Self::Balanced => "balanced",
            Self::UltraLowLatency => "ultra-low-latency",
            Self::MaximumQuality => "max-quality",
        }
    }

    /// Parses a quality profile from a case-insensitive string identifier.
    #[must_use]
    pub fn parse_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "coding" => Some(Self::Coding),
            "balanced" => Some(Self::Balanced),
            "ultra-low-latency" => Some(Self::UltraLowLatency),
            "max-quality" | "maximum-quality" => Some(Self::MaximumQuality),
            _ => None,
        }
    }

    /// Returns the nominal target frame rate in frames per second for this profile.
    #[must_use]
    pub const fn target_fps(self) -> u32 {
        match self {
            Self::Auto | Self::Coding | Self::Balanced | Self::MaximumQuality => 60,
            Self::UltraLowLatency => 120,
        }
    }

    /// Returns the bitrate multiplier percentage applied to automatic base bitrate calculation.
    #[must_use]
    pub const fn bitrate_scale_percent(self) -> u32 {
        match self {
            Self::Auto | Self::Balanced => 100,
            Self::Coding => 125,
            Self::UltraLowLatency => 80,
            Self::MaximumQuality => 150,
        }
    }

    /// Returns the number of consecutive still frames after motion before requesting a
    /// sharpness-restoring keyframe.
    #[must_use]
    pub const fn still_hold_frames(self) -> u32 {
        match self {
            Self::Auto | Self::Balanced => 6,
            Self::Coding => 3,
            Self::UltraLowLatency => 10,
            Self::MaximumQuality => 2,
        }
    }

    /// Builds a validated [`AdaptiveControllerConfig`] tailored to this profile for the given
    /// `base_bitrate_kbps` and `max_fps`.
    #[must_use]
    pub fn to_adaptive_config(
        self,
        base_bitrate_kbps: u32,
        max_fps: u32,
    ) -> AdaptiveControllerConfig {
        let safe_base = base_bitrate_kbps.max(500);
        let initial_scaled =
            (u64::from(safe_base) * u64::from(self.bitrate_scale_percent()) + 50) / 100;
        let initial_bitrate_kbps = u32::try_from(initial_scaled)
            .unwrap_or(90_000)
            .clamp(500, 90_000);

        let (min_div, max_mult_pct, loss_pct, rtt_ms, motion_thresh) = match self {
            Self::Auto | Self::Balanced => (6u32, 150u64, 1.0, 50.0, 0.015),
            Self::Coding => (4u32, 160u64, 1.5, 60.0, 0.012),
            Self::UltraLowLatency => (8u32, 130u64, 0.5, 30.0, 0.020),
            Self::MaximumQuality => (4u32, 175u64, 2.0, 75.0, 0.010),
        };

        let min_bitrate_kbps = (initial_bitrate_kbps / min_div)
            .clamp(500, initial_bitrate_kbps)
            .max(1);
        let max_scaled = (u64::from(initial_bitrate_kbps) * max_mult_pct + 50) / 100;
        let max_bitrate_kbps = u32::try_from(max_scaled)
            .unwrap_or(100_000)
            .clamp(initial_bitrate_kbps, 100_000);

        let effective_max_fps = if max_fps == 0 {
            self.target_fps()
        } else {
            max_fps
        };
        let min_fps = match self {
            Self::Auto | Self::Balanced => 24.min(effective_max_fps).max(1),
            Self::Coding | Self::MaximumQuality => 20.min(effective_max_fps).max(1),
            Self::UltraLowLatency => 30.min(effective_max_fps).max(1),
        };

        AdaptiveControllerConfig {
            min_bitrate_kbps,
            max_bitrate_kbps,
            initial_bitrate_kbps,
            min_fps,
            max_fps: effective_max_fps,
            loss_backoff_threshold_pct: loss_pct,
            high_rtt_threshold_ms: rtt_ms,
            motion_threshold: motion_thresh,
            still_hold_frames: self.still_hold_frames(),
        }
    }
}

impl fmt::Display for QualityProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Chroma subsampling format for encoded video streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChromaSubsampling {
    /// Standard 4:2:0 chroma subsampling with universal hardware encode/decode support.
    #[default]
    Yuv420,
    /// Experimental 4:4:4 full-chroma mode for ultra-crisp colored text when supported.
    Yuv444Experimental,
}

impl ChromaSubsampling {
    /// Returns the canonical lowercase identifier for this chroma subsampling format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yuv420 => "yuv420",
            Self::Yuv444Experimental => "yuv444-experimental",
        }
    }
}

impl fmt::Display for ChromaSubsampling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Automatic content-aware streaming mode derived from frame-to-frame motion characteristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ContentMode {
    /// Static desktop or sparse small-area edits (text editing, terminals, documents).
    #[default]
    Desktop,
    /// Short burst motion such as scrolling or window dragging.
    Motion,
    /// Sustained continuous motion such as video playback or animation.
    Video,
}

impl ContentMode {
    /// Returns the canonical lowercase identifier for this content mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Motion => "motion",
            Self::Video => "video",
        }
    }
}

impl fmt::Display for ContentMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Default normalized motion score threshold separating still desktop frames from active motion.
const CONTENT_MODE_MOTION_THRESHOLD: f64 = 0.015;
/// Consecutive low-motion frames required to return to [`ContentMode::Desktop`].
const CONTENT_MODE_DESKTOP_HOLD_FRAMES: u32 = 6;
/// Consecutive high-motion frames required to promote from [`ContentMode::Motion`] to
/// [`ContentMode::Video`].
const CONTENT_MODE_VIDEO_MIN_FRAMES: u32 = 15;

/// Stateful classifier that maps normalized inter-frame motion scores (`0.0..=1.0`) into
/// [`ContentMode`] (`Desktop`, `Motion`, or `Video`).
#[derive(Debug, Clone, PartialEq)]
pub struct ContentModeClassifier {
    motion_threshold: f64,
    desktop_hold_frames: u32,
    video_min_frames: u32,
    consecutive_motion_frames: u32,
    consecutive_still_frames: u32,
    current_mode: ContentMode,
}

impl Default for ContentModeClassifier {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentModeClassifier {
    /// Creates a new [`ContentModeClassifier`] starting in [`ContentMode::Desktop`] with default
    /// thresholds (`motion_threshold = 0.015`, `desktop_hold_frames = 6`, `video_min_frames = 15`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            motion_threshold: CONTENT_MODE_MOTION_THRESHOLD,
            desktop_hold_frames: CONTENT_MODE_DESKTOP_HOLD_FRAMES,
            video_min_frames: CONTENT_MODE_VIDEO_MIN_FRAMES,
            consecutive_motion_frames: 0,
            consecutive_still_frames: 0,
            current_mode: ContentMode::Desktop,
        }
    }

    /// Returns the currently classified [`ContentMode`].
    #[must_use]
    pub const fn current_mode(&self) -> ContentMode {
        self.current_mode
    }

    /// Resets the classifier back to [`ContentMode::Desktop`] with zeroed streak counters.
    pub fn reset(&mut self) {
        self.consecutive_motion_frames = 0;
        self.consecutive_still_frames = 0;
        self.current_mode = ContentMode::Desktop;
    }

    /// Observes a normalized inter-frame motion score (`0.0..=1.0`) and returns the updated
    /// [`ContentMode`].
    ///
    /// Non-finite scores are treated as `0.0`.
    pub fn observe(&mut self, motion_score: f64) -> ContentMode {
        let score = if motion_score.is_finite() {
            motion_score.clamp(0.0, 1.0)
        } else {
            0.0
        };

        if score >= self.motion_threshold {
            self.consecutive_still_frames = 0;
            self.consecutive_motion_frames = self.consecutive_motion_frames.saturating_add(1);
            if self.consecutive_motion_frames >= self.video_min_frames {
                self.current_mode = ContentMode::Video;
            } else if self.current_mode != ContentMode::Video {
                self.current_mode = ContentMode::Motion;
            }
        } else {
            self.consecutive_motion_frames = 0;
            self.consecutive_still_frames = self.consecutive_still_frames.saturating_add(1);
            if self.consecutive_still_frames >= self.desktop_hold_frames {
                self.current_mode = ContentMode::Desktop;
            }
        }

        self.current_mode
    }
}

/// Configuration bounds and thresholds for [`AdaptiveQualityController`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveControllerConfig {
    /// Minimum target video bitrate in kilobits per second (default `1_500`).
    pub min_bitrate_kbps: u32,
    /// Maximum target video bitrate in kilobits per second (default `20_000`).
    pub max_bitrate_kbps: u32,
    /// Initial target video bitrate in kilobits per second (default `12_000`).
    pub initial_bitrate_kbps: u32,
    /// Minimum adapted frame rate in frames per second (default `24`).
    pub min_fps: u32,
    /// Maximum (nominal) target frame rate in frames per second (default `60`).
    pub max_fps: u32,
    /// Packet loss percentage at or above which congestion backoff triggers (default `1.0`).
    pub loss_backoff_threshold_pct: f64,
    /// Round-trip time in milliseconds at or above which congestion backoff triggers (default `50.0`).
    pub high_rtt_threshold_ms: f64,
    /// Normalized frame motion score (`0.0..=1.0`) at or above which motion-smooth mode activates
    /// (default `0.015`).
    pub motion_threshold: f64,
    /// Consecutive low-motion updates required after motion before triggering sharpness
    /// restoration (default `6`).
    pub still_hold_frames: u32,
}

impl Default for AdaptiveControllerConfig {
    fn default() -> Self {
        Self {
            min_bitrate_kbps: 1_500,
            max_bitrate_kbps: 20_000,
            initial_bitrate_kbps: 12_000,
            min_fps: 24,
            max_fps: 60,
            loss_backoff_threshold_pct: 1.0,
            high_rtt_threshold_ms: 50.0,
            motion_threshold: 0.015,
            still_hold_frames: 6,
        }
    }
}

impl AdaptiveControllerConfig {
    /// Validates all bitrate, frame-rate, and threshold bounds.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidConfig`] when any bound or threshold is invalid.
    pub fn validate(&self) -> Result<(), MediaError> {
        if self.min_bitrate_kbps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "min_bitrate_kbps must be greater than zero".to_string(),
            });
        }
        if self.max_bitrate_kbps < self.min_bitrate_kbps {
            return Err(MediaError::InvalidConfig {
                reason: "max_bitrate_kbps must be greater than or equal to min_bitrate_kbps"
                    .to_string(),
            });
        }
        if self.initial_bitrate_kbps < self.min_bitrate_kbps
            || self.initial_bitrate_kbps > self.max_bitrate_kbps
        {
            return Err(MediaError::InvalidConfig {
                reason: "initial_bitrate_kbps must be within [min_bitrate_kbps, max_bitrate_kbps]"
                    .to_string(),
            });
        }
        if self.min_fps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "min_fps must be greater than zero".to_string(),
            });
        }
        if self.max_fps < self.min_fps {
            return Err(MediaError::InvalidConfig {
                reason: "max_fps must be greater than or equal to min_fps".to_string(),
            });
        }
        if !self.loss_backoff_threshold_pct.is_finite()
            || self.loss_backoff_threshold_pct <= 0.0
            || self.loss_backoff_threshold_pct > 100.0
        {
            return Err(MediaError::InvalidConfig {
                reason: "loss_backoff_threshold_pct must be finite and in (0.0, 100.0]".to_string(),
            });
        }
        if !self.high_rtt_threshold_ms.is_finite() || self.high_rtt_threshold_ms <= 0.0 {
            return Err(MediaError::InvalidConfig {
                reason: "high_rtt_threshold_ms must be finite and greater than zero".to_string(),
            });
        }
        if !self.motion_threshold.is_finite()
            || self.motion_threshold <= 0.0
            || self.motion_threshold > 1.0
        {
            return Err(MediaError::InvalidConfig {
                reason: "motion_threshold must be finite and in (0.0, 1.0]".to_string(),
            });
        }
        if self.still_hold_frames == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "still_hold_frames must be greater than zero".to_string(),
            });
        }
        Ok(())
    }
}

/// Real-time transport and scene-motion telemetry fed into [`AdaptiveQualityController::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetworkFeedback {
    /// Observed packet loss percentage (`0.0..=100.0`).
    pub packet_loss_pct: f64,
    /// Observed network round-trip time in milliseconds.
    pub rtt_ms: f64,
    /// Optional estimated available transport bandwidth in kilobits per second.
    pub estimated_bandwidth_kbps: Option<u32>,
    /// Normalized inter-frame motion score (`0.0..=1.0`, e.g., from
    /// [`crate::quality::estimate_frame_motion`]).
    pub motion_score: f64,
}

/// Encoder bitrate, frame-rate, and quality-mode target emitted by [`AdaptiveQualityController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveTarget {
    /// Target video bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Target capture/encode frame rate in frames per second.
    pub target_fps: u32,
    /// Active [`AdaptationMode`].
    pub mode: AdaptationMode,
    /// `true` once on transition into [`AdaptationMode::StillSharpnessRestore`] to request an
    /// IDR or high-quality text sharpness refresh frame.
    pub request_sharp_refresh: bool,
    /// Relative quality/bitrate weighting percentage (`100` normal, `85` motion-smooth,
    /// `120` still-sharpness-restore capped by configured max bitrate and bandwidth headroom).
    pub quality_boost_pct: u32,
}

/// Stateful adaptive bitrate/quality and motion-to-sharpness controller.
#[derive(Debug, Clone)]
pub struct AdaptiveQualityController {
    config: AdaptiveControllerConfig,
    base_bitrate_kbps: u32,
    target_fps: u32,
    had_motion: bool,
    still_frames: u32,
    current_target: AdaptiveTarget,
}

impl AdaptiveQualityController {
    /// Creates a new [`AdaptiveQualityController`] after validating `config`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidConfig`] if `config.validate()` fails.
    pub fn new(config: AdaptiveControllerConfig) -> Result<Self, MediaError> {
        config.validate()?;
        let initial_target = AdaptiveTarget {
            bitrate_kbps: config.initial_bitrate_kbps,
            target_fps: config.max_fps,
            mode: AdaptationMode::Normal,
            request_sharp_refresh: false,
            quality_boost_pct: 100,
        };
        Ok(Self {
            base_bitrate_kbps: config.initial_bitrate_kbps,
            target_fps: config.max_fps,
            had_motion: false,
            still_frames: 0,
            config,
            current_target: initial_target,
        })
    }

    /// Returns the most recently computed [`AdaptiveTarget`].
    #[must_use]
    pub const fn current_target(&self) -> AdaptiveTarget {
        self.current_target
    }

    /// Updates the controller state with new [`NetworkFeedback`] and returns the updated
    /// [`AdaptiveTarget`].
    pub fn update(&mut self, feedback: &NetworkFeedback) -> AdaptiveTarget {
        let packet_loss_pct = if feedback.packet_loss_pct.is_finite() {
            feedback.packet_loss_pct.max(0.0)
        } else {
            0.0
        };
        let rtt_ms = if feedback.rtt_ms.is_finite() {
            feedback.rtt_ms.max(0.0)
        } else {
            0.0
        };
        let motion_score = if feedback.motion_score.is_finite() {
            feedback.motion_score.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let raw_headroom_cap = feedback.estimated_bandwidth_kbps.map(|bw| {
            // Keep 15% transport headroom below estimated available bandwidth.
            ((f64::from(bw)) * 0.85).round() as u32
        });
        let bitrate_cap = raw_headroom_cap.map_or(self.config.max_bitrate_kbps, |cap| {
            cap.clamp(self.config.min_bitrate_kbps, self.config.max_bitrate_kbps)
        });

        let loss_congested = packet_loss_pct >= self.config.loss_backoff_threshold_pct;
        let rtt_congested = rtt_ms >= self.config.high_rtt_threshold_ms;
        let bw_congested = raw_headroom_cap.is_some_and(|cap| cap < self.base_bitrate_kbps);
        let is_congested = loss_congested || rtt_congested || bw_congested;

        let fps_step = ((self.config.max_fps - self.config.min_fps) / 4).max(1);
        let near_min_bitrate = self
            .config
            .min_bitrate_kbps
            .saturating_add(self.config.min_bitrate_kbps / 4);

        let target = if is_congested {
            self.still_frames = 0;
            let was_near_min = self.base_bitrate_kbps <= near_min_bitrate;
            let scale = if loss_congested { 0.75 } else { 0.85 };
            let reduced = ((f64::from(self.base_bitrate_kbps)) * scale).round() as u32;
            self.base_bitrate_kbps = reduced
                .min(bitrate_cap)
                .clamp(self.config.min_bitrate_kbps, self.config.max_bitrate_kbps);

            if was_near_min {
                self.target_fps = self
                    .target_fps
                    .saturating_sub(fps_step)
                    .max(self.config.min_fps);
            }

            AdaptiveTarget {
                bitrate_kbps: self.base_bitrate_kbps,
                target_fps: self.target_fps,
                mode: AdaptationMode::CongestionBackoff,
                request_sharp_refresh: false,
                quality_boost_pct: 85,
            }
        } else {
            if packet_loss_pct <= f64::EPSILON && rtt_ms < self.config.high_rtt_threshold_ms {
                let bitrate_step = ((self.config.max_bitrate_kbps - self.config.min_bitrate_kbps)
                    / 20)
                    .clamp(250, 1_000);
                self.base_bitrate_kbps = self
                    .base_bitrate_kbps
                    .saturating_add(bitrate_step)
                    .min(bitrate_cap)
                    .clamp(self.config.min_bitrate_kbps, self.config.max_bitrate_kbps);
                self.target_fps = self
                    .target_fps
                    .saturating_add(fps_step)
                    .min(self.config.max_fps);
            }

            let (mode, quality_boost_pct, request_sharp_refresh) = if motion_score
                >= self.config.motion_threshold
            {
                self.had_motion = true;
                self.still_frames = 0;
                (AdaptationMode::MotionSmooth, 85, false)
            } else if self.had_motion {
                self.still_frames = self.still_frames.saturating_add(1);
                if self.still_frames >= self.config.still_hold_frames {
                    let entered = self.current_target.mode != AdaptationMode::StillSharpnessRestore;
                    (AdaptationMode::StillSharpnessRestore, 120, entered)
                } else {
                    (AdaptationMode::MotionSmooth, 85, false)
                }
            } else {
                (AdaptationMode::Normal, 100, false)
            };

            let scaled = (u64::from(self.base_bitrate_kbps) * u64::from(quality_boost_pct)) / 100;
            let effective_bitrate = u32::try_from(scaled)
                .unwrap_or(self.config.max_bitrate_kbps)
                .min(bitrate_cap)
                .clamp(self.config.min_bitrate_kbps, self.config.max_bitrate_kbps);

            AdaptiveTarget {
                bitrate_kbps: effective_bitrate,
                target_fps: self.target_fps,
                mode,
                request_sharp_refresh,
                quality_boost_pct,
            }
        };

        self.current_target = target;
        target
    }
}

/// Aggregated summary distinguishing intentional adaptive FPS reductions from unintended frame
/// loss.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRateAccountingSummary {
    /// Nominal (baseline) capture/stream frame rate in frames per second.
    pub nominal_fps: u32,
    /// Total measurement intervals recorded.
    pub total_intervals: u64,
    /// Number of recorded intervals where `adapted_target_fps < nominal_fps`.
    pub intentional_adapted_intervals: u64,
    /// Cumulative expected frames if the stream had stayed at `nominal_fps`.
    pub expected_frames_at_nominal_fps: f64,
    /// Cumulative expected frames under the intentionally adapted target FPS.
    pub expected_frames_at_adapted_fps: f64,
    /// Cumulative frames successfully delivered/presented.
    pub delivered_frames: u64,
    /// Cumulative frames intentionally omitted due to adapted target FPS below `nominal_fps`.
    pub intentional_fps_reduction_frames: f64,
    /// Cumulative frames lost unintentionally (e.g., transport/decode/render drops).
    pub unintended_dropped_frames: u64,
    /// Unintended frame-drop rate percentage computed strictly over adapted accounted frames
    /// (`unintended_dropped_frames / (delivered_frames + unintended_dropped_frames) * 100.0`),
    /// never penalizing intentional FPS reductions.
    pub unintended_drop_rate_pct: f64,
    /// Ratio of delivered frames to expected frames at the adapted target FPS (`0.0` when no
    /// adapted frames were expected).
    pub adapted_delivery_ratio: f64,
}

/// Accounts for frame delivery across adaptive FPS intervals so intentional frame-rate changes
/// are tracked separately from unintended frame loss.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameRateAccounting {
    nominal_fps: u32,
    total_intervals: u64,
    intentional_adapted_intervals: u64,
    expected_frames_at_nominal_fps: f64,
    expected_frames_at_adapted_fps: f64,
    delivered_frames: u64,
    unintended_dropped_frames: u64,
}

impl FrameRateAccounting {
    /// Creates a new [`FrameRateAccounting`] tracker for a stream with baseline `nominal_fps`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidConfig`] if `nominal_fps` is zero.
    pub fn new(nominal_fps: u32) -> Result<Self, MediaError> {
        if nominal_fps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "nominal_fps must be greater than zero".to_string(),
            });
        }
        Ok(Self {
            nominal_fps,
            total_intervals: 0,
            intentional_adapted_intervals: 0,
            expected_frames_at_nominal_fps: 0.0,
            expected_frames_at_adapted_fps: 0.0,
            delivered_frames: 0,
            unintended_dropped_frames: 0,
        })
    }

    /// Returns the baseline nominal FPS configured for this tracker.
    #[must_use]
    pub const fn nominal_fps(&self) -> u32 {
        self.nominal_fps
    }

    /// Returns the total number of recorded intervals.
    #[must_use]
    pub const fn total_intervals(&self) -> u64 {
        self.total_intervals
    }

    /// Returns the number of intervals where `adapted_target_fps < nominal_fps`.
    #[must_use]
    pub const fn intentional_adapted_intervals(&self) -> u64 {
        self.intentional_adapted_intervals
    }

    /// Returns cumulative expected frames at `nominal_fps`.
    #[must_use]
    pub const fn expected_frames_at_nominal_fps(&self) -> f64 {
        self.expected_frames_at_nominal_fps
    }

    /// Returns cumulative expected frames at the adapted target FPS.
    #[must_use]
    pub const fn expected_frames_at_adapted_fps(&self) -> f64 {
        self.expected_frames_at_adapted_fps
    }

    /// Returns cumulative delivered frames.
    #[must_use]
    pub const fn delivered_frames(&self) -> u64 {
        self.delivered_frames
    }

    /// Returns cumulative unintended dropped frames.
    #[must_use]
    pub const fn unintended_dropped_frames(&self) -> u64 {
        self.unintended_dropped_frames
    }

    /// Records a single measurement interval with duration `duration_ms` (milliseconds),
    /// active `adapted_target_fps`, `delivered_frames`, and `unintended_dropped_frames`.
    pub fn record_interval(
        &mut self,
        duration_ms: f64,
        adapted_target_fps: u32,
        delivered_frames: u64,
        unintended_dropped_frames: u64,
    ) {
        let duration_secs = if duration_ms.is_finite() && duration_ms > 0.0 {
            duration_ms / 1_000.0
        } else {
            0.0
        };

        self.total_intervals = self.total_intervals.saturating_add(1);
        if adapted_target_fps < self.nominal_fps {
            self.intentional_adapted_intervals =
                self.intentional_adapted_intervals.saturating_add(1);
        }
        self.expected_frames_at_nominal_fps += f64::from(self.nominal_fps) * duration_secs;
        self.expected_frames_at_adapted_fps += f64::from(adapted_target_fps) * duration_secs;
        self.delivered_frames = self.delivered_frames.saturating_add(delivered_frames);
        self.unintended_dropped_frames = self
            .unintended_dropped_frames
            .saturating_add(unintended_dropped_frames);
    }

    /// Produces a [`FrameRateAccountingSummary`] separating intentional FPS reductions from
    /// unintended frame drops.
    #[must_use]
    pub fn summary(&self) -> FrameRateAccountingSummary {
        let intentional_fps_reduction_frames =
            (self.expected_frames_at_nominal_fps - self.expected_frames_at_adapted_fps).max(0.0);

        let accounted = self
            .delivered_frames
            .saturating_add(self.unintended_dropped_frames);
        let unintended_drop_rate_pct = if accounted == 0 {
            0.0
        } else {
            (self.unintended_dropped_frames as f64 / accounted as f64) * 100.0
        };

        let adapted_delivery_ratio = if self.expected_frames_at_adapted_fps <= 0.0 {
            0.0
        } else {
            self.delivered_frames as f64 / self.expected_frames_at_adapted_fps
        };

        FrameRateAccountingSummary {
            nominal_fps: self.nominal_fps,
            total_intervals: self.total_intervals,
            intentional_adapted_intervals: self.intentional_adapted_intervals,
            expected_frames_at_nominal_fps: self.expected_frames_at_nominal_fps,
            expected_frames_at_adapted_fps: self.expected_frames_at_adapted_fps,
            delivered_frames: self.delivered_frames,
            intentional_fps_reduction_frames,
            unintended_dropped_frames: self.unintended_dropped_frames,
            unintended_drop_rate_pct,
            adapted_delivery_ratio,
        }
    }
}
