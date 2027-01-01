//! Multi-window traffic priority scheduling, Top-K hardware encoder pool, area/FPS-proportional
//! bitrate allocation, staggered IDR scheduling, single-authority resizing, and sanitized diagnostics.

use std::collections::{BTreeMap, VecDeque};

use quickmote_media::Codec;
use quickmote_probe::sanitize::sanitize_text;

use crate::contracts::{GeometryEpoch, SurfaceId};

/// Connection-wide datagram traffic class ordered strictly by interactive priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrafficClass {
    /// Highest priority: relative pointer / Game Mode mouse deltas (`ch=4`).
    PointerRelative = 0,
    /// Real-time application audio frames.
    Audio = 1,
    /// Video packets for the currently focused active window.
    ActiveWindow = 2,
    /// Video packets for other visible windows with active motion.
    VisibleMotion = 3,
    /// Background/static visible window updates.
    Passive = 4,
    /// Lowest priority: bulk file transfers isolated from media pacing.
    BulkTransfer = 5,
}

impl TrafficClass {
    /// Returns the scheduling weight for this traffic class.
    #[must_use]
    pub const fn weight(self) -> u32 {
        match self {
            Self::PointerRelative => 100,
            Self::Audio => 80,
            Self::ActiveWindow => 60,
            Self::VisibleMotion => 35,
            Self::Passive => 15,
            Self::BulkTransfer => 5,
        }
    }
}

/// Queued datagram awaiting priority scheduling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledDatagram {
    /// Traffic class priority bucket.
    pub class: TrafficClass,
    /// Optional target window surface.
    pub surface_id: Option<SurfaceId>,
    /// Payload size in bytes.
    pub bytes: usize,
    /// Monotonic packet identifier.
    pub packet_id: u64,
}

/// Connection-wide weighted priority datagram scheduler isolating bulk transfer loss
/// from real-time video and input pacing.
#[derive(Debug, Clone)]
pub struct PriorityDatagramScheduler {
    queues: BTreeMap<TrafficClass, VecDeque<ScheduledDatagram>>,
    bulk_loss_throttle_pct: u32,
    video_pacing_bps: u64,
    bulk_pacing_bps: u64,
}

impl PriorityDatagramScheduler {
    /// Creates a new scheduler with independent video and bulk pacing budgets.
    #[must_use]
    pub fn new(video_pacing_bps: u64, bulk_pacing_bps: u64) -> Self {
        Self {
            queues: BTreeMap::new(),
            bulk_loss_throttle_pct: 100,
            video_pacing_bps,
            bulk_pacing_bps,
        }
    }

    /// Enqueues a datagram into its priority class bucket.
    pub fn enqueue(&mut self, datagram: ScheduledDatagram) {
        self.queues
            .entry(datagram.class)
            .or_default()
            .push_back(datagram);
    }

    /// Reports bulk transfer packet loss, throttling ONLY the bulk transfer pacing budget
    /// while keeping interactive and video pacing untouched.
    pub fn report_bulk_loss(&mut self, loss_pct: u32) {
        let clamped = loss_pct.min(95);
        self.bulk_loss_throttle_pct = 100u32.saturating_sub(clamped).max(5);
    }

    /// Returns the current unaffected video pacing budget in bits per second.
    #[must_use]
    pub const fn video_pacing_bps(&self) -> u64 {
        self.video_pacing_bps
    }

    /// Returns the effective bulk transfer pacing budget in bits per second.
    #[must_use]
    pub const fn effective_bulk_pacing_bps(&self) -> u64 {
        self.bulk_pacing_bps
            .saturating_mul(self.bulk_loss_throttle_pct as u64)
            / 100
    }

    /// Dequeues the next highest-priority datagram respecting strict priority ordering.
    pub fn dequeue_next(&mut self) -> Option<ScheduledDatagram> {
        let classes = [
            TrafficClass::PointerRelative,
            TrafficClass::Audio,
            TrafficClass::ActiveWindow,
            TrafficClass::VisibleMotion,
            TrafficClass::Passive,
            TrafficClass::BulkTransfer,
        ];
        for class in classes {
            if let Some(queue) = self.queues.get_mut(&class) {
                if let Some(item) = queue.pop_front() {
                    return Some(item);
                }
            }
        }
        None
    }

    /// Returns total queued datagrams across all classes.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.queues.values().map(VecDeque::len).sum()
    }
}

/// Hardware encoder allocation decision for a window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncoderAllocationMode {
    /// Assigned a dedicated hardware encoder slot (`0..max_hw_slots`).
    HardwareSlot(usize),
    /// Degraded cleanly to lightweight static / dirty-rect encoding without burning CPU.
    StaticDirtyRect,
    /// Suspended (hidden, minimized, or occluded): strictly consumes 0 encoder sessions.
    SuspendedZeroEncoder,
}

/// Per-window visibility and motion metrics fed to [`HardwareEncoderPool`] and [`GlobalWindowAbr`].
#[derive(Debug, Clone, PartialEq)]
pub struct WindowStreamMetrics {
    /// Target window surface.
    pub surface_id: SurfaceId,
    /// Whether the window is currently visible on the viewer.
    pub visible: bool,
    /// Whether the window is minimized locally or remotely.
    pub minimized: bool,
    /// Whether the window is completely occluded by other windows.
    pub occluded: bool,
    /// Whether the window currently has user focus.
    pub active: bool,
    /// Normalized motion intensity (`0.0` static .. `1.0` high motion).
    pub motion_score: f32,
    /// Visible pixel area (`width * height`).
    pub area_px: u64,
    /// Desired target frame rate in frames per second.
    pub target_fps: u32,
}

impl WindowStreamMetrics {
    /// Returns `true` when this window requires zero encoder resources.
    #[must_use]
    pub const fn is_suspended(&self) -> bool {
        !self.visible || self.minimized || self.occluded
    }
}

/// Enforces hardware encoder slot limits (e.g., NVENC 3/5/8 or VideoToolbox Top-K),
/// allocating 0 encoder sessions to hidden/minimized/occluded windows and degrading
/// non-Top-K visible windows to lightweight static/dirty-rect mode.
#[derive(Debug, Clone)]
pub struct HardwareEncoderPool {
    max_hw_slots: usize,
}

impl HardwareEncoderPool {
    /// Creates a hardware encoder pool with a strict cap of `max_hw_slots`.
    #[must_use]
    pub const fn new(max_hw_slots: usize) -> Self {
        Self { max_hw_slots }
    }

    /// Returns the configured hardware encoder slot cap.
    #[must_use]
    pub const fn max_hw_slots(&self) -> usize {
        self.max_hw_slots
    }

    /// Computes deterministic encoder allocations for all tracked windows.
    #[must_use]
    pub fn allocate(
        &self,
        windows: &[WindowStreamMetrics],
    ) -> BTreeMap<SurfaceId, EncoderAllocationMode> {
        let mut result = BTreeMap::new();
        let mut eligible: Vec<&WindowStreamMetrics> = Vec::new();

        for win in windows {
            if win.is_suspended() {
                result.insert(win.surface_id, EncoderAllocationMode::SuspendedZeroEncoder);
            } else {
                eligible.push(win);
            }
        }

        // Active focused window first, then highest motion score, then largest pixel area.
        eligible.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then_with(|| b.motion_score.total_cmp(&a.motion_score))
                .then_with(|| b.area_px.cmp(&a.area_px))
                .then_with(|| a.surface_id.cmp(&b.surface_id))
        });

        for (idx, win) in eligible.into_iter().enumerate() {
            if idx < self.max_hw_slots {
                result.insert(win.surface_id, EncoderAllocationMode::HardwareSlot(idx));
            } else {
                result.insert(win.surface_id, EncoderAllocationMode::StaticDirtyRect);
            }
        }

        result
    }
}

/// Power and performance scaling policy for multi-window streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PowerPolicy {
    /// Balanced automatic adaptation.
    #[default]
    Auto,
    /// Prioritize maximum smoothness and bitrate headroom.
    Performance,
    /// Conserve battery by scaling bitrate and passive frame rates down.
    Battery,
}

/// Area- and FPS-proportional global adaptive bitrate allocator across windows.
#[derive(Debug, Clone)]
pub struct GlobalWindowAbr {
    /// Minimum bitrate floor for any active visible window (`250 kbps` default).
    pub min_visible_window_bps: u64,
    /// Active power policy.
    pub power_policy: PowerPolicy,
}

impl Default for GlobalWindowAbr {
    fn default() -> Self {
        Self::new(PowerPolicy::Auto)
    }
}

impl GlobalWindowAbr {
    /// Minimum default bitrate floor for small or static visible windows (`250 kbps`).
    pub const DEFAULT_FLOOR_BPS: u64 = 250_000;

    /// Creates a new [`GlobalWindowAbr`] with the specified [`PowerPolicy`].
    #[must_use]
    pub const fn new(power_policy: PowerPolicy) -> Self {
        Self {
            min_visible_window_bps: Self::DEFAULT_FLOOR_BPS,
            power_policy,
        }
    }

    /// Allocates `total_budget_bps` proportionally by `area_px * effective_fps` across all
    /// visible windows, enforcing the `250 kbps` floor for visible windows and `0 bps` for
    /// suspended windows.
    #[must_use]
    pub fn allocate_bitrates(
        &self,
        total_budget_bps: u64,
        windows: &[WindowStreamMetrics],
    ) -> BTreeMap<SurfaceId, u64> {
        let mut allocations = BTreeMap::new();
        let policy_scale_pct: u64 = match self.power_policy {
            PowerPolicy::Auto => 100,
            PowerPolicy::Performance => 115,
            PowerPolicy::Battery => 70,
        };
        let effective_budget = total_budget_bps.saturating_mul(policy_scale_pct) / 100;

        let mut visible: Vec<(&WindowStreamMetrics, u128)> = Vec::new();
        for win in windows {
            if win.is_suspended() {
                allocations.insert(win.surface_id, 0);
            } else {
                let fps = u128::from(win.target_fps.max(1));
                let area = u128::from(win.area_px.max(1));
                let active_boost: u128 = if win.active { 2 } else { 1 };
                let weight = area.saturating_mul(fps).saturating_mul(active_boost);
                visible.push((win, weight));
            }
        }

        if visible.is_empty() {
            return allocations;
        }

        let floor = self.min_visible_window_bps;
        let total_floor = floor.saturating_mul(visible.len() as u64);
        let surplus = effective_budget.saturating_sub(total_floor);
        let weight_sum: u128 = visible
            .iter()
            .map(|(_, w)| *w)
            .fold(0u128, u128::saturating_add)
            .max(1);

        for (win, weight) in visible {
            let extra = u64::try_from(
                u128::from(surplus)
                    .saturating_mul(weight)
                    .checked_div(weight_sum)
                    .unwrap_or(0),
            )
            .unwrap_or(u64::MAX);
            allocations.insert(win.surface_id, floor.saturating_add(extra));
        }

        allocations
    }
}

/// Scheduled IDR keyframe emission slot for a window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledIdr {
    /// Target surface requiring a keyframe.
    pub surface_id: SurfaceId,
    /// Monotonic timestamp (milliseconds) when the IDR should be requested.
    pub scheduled_at_ms: u64,
}

/// Staggers IDR keyframe requests across windows during reconnects or multi-window reveals
/// to prevent simultaneous keyframe bitrate spikes.
#[derive(Debug, Clone)]
pub struct StaggeredIdrScheduler {
    stagger_interval_ms: u64,
}

impl StaggeredIdrScheduler {
    /// Creates a new [`StaggeredIdrScheduler`] with `stagger_interval_ms` spacing between IDRs.
    #[must_use]
    pub const fn new(stagger_interval_ms: u64) -> Self {
        Self {
            stagger_interval_ms: if stagger_interval_ms == 0 {
                1
            } else {
                stagger_interval_ms
            },
        }
    }

    /// Computes a staggered IDR schedule starting at `now_ms`, prioritizing `active_surface`
    /// first and spacing remaining surfaces by `stagger_interval_ms`.
    #[must_use]
    pub fn schedule_reconnect_idrs(
        &self,
        now_ms: u64,
        active_surface: Option<SurfaceId>,
        surfaces: &[SurfaceId],
    ) -> Vec<ScheduledIdr> {
        let mut ordered = Vec::with_capacity(surfaces.len());
        if let Some(active) = active_surface {
            if surfaces.contains(&active) {
                ordered.push(active);
            }
        }
        for &id in surfaces {
            if !ordered.contains(&id) {
                ordered.push(id);
            }
        }

        ordered
            .into_iter()
            .enumerate()
            .map(|(idx, surface_id)| ScheduledIdr {
                surface_id,
                scheduled_at_ms: now_ms
                    .saturating_add(self.stagger_interval_ms.saturating_mul(idx as u64)),
            })
            .collect()
    }
}

/// Exact visible content crop rectangle inside an even-dimension NV12 encoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentCropRect {
    /// Horizontal crop origin (always `0`).
    pub x: u32,
    /// Vertical crop origin (always `0`).
    pub y: u32,
    /// Exact logical/physical visible width.
    pub width: u32,
    /// Exact logical/physical visible height.
    pub height: u32,
}

/// Host-authoritative resize output containing even NV12 dimensions, exact crop rect,
/// and monotonically advancing [`GeometryEpoch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthoritativeGeometry {
    /// Monotonic geometry epoch assigned by the host.
    pub geometry_epoch: GeometryEpoch,
    /// Clamped logical width after min/max and grid constraints.
    pub logical_width: u32,
    /// Clamped logical height after min/max and grid constraints.
    pub logical_height: u32,
    /// Even-dimension NV12 encoded width (`>= logical_width`, divisible by 2).
    pub encoded_width: u32,
    /// Even-dimension NV12 encoded height (`>= logical_height`, divisible by 2).
    pub encoded_height: u32,
    /// Exact crop rectangle removing any NV12 padding pixel.
    pub content_crop_rect: ContentCropRect,
}

/// Constraints governing [`SingleAuthorityResizer`] clamping, grid snapping, and debouncing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeConstraints {
    /// Minimum allowed logical width.
    pub min_width: u32,
    /// Minimum allowed logical height.
    pub min_height: u32,
    /// Maximum allowed logical width.
    pub max_width: u32,
    /// Maximum allowed logical height.
    pub max_height: u32,
    /// Optional terminal cell grid step `(cell_width, cell_height)`.
    pub grid_step: Option<(u32, u32)>,
    /// Minimum debounce interval between authoritative resize commits in milliseconds.
    pub debounce_ms: u64,
}

/// Debounced, single-authority host window resizer preventing viewer-host resize oscillation.
#[derive(Debug, Clone)]
pub struct SingleAuthorityResizer {
    min_width: u32,
    min_height: u32,
    max_width: u32,
    max_height: u32,
    grid_step: Option<(u32, u32)>,
    debounce_ms: u64,
    last_commit_ms: Option<u64>,
    current: AuthoritativeGeometry,
}

impl SingleAuthorityResizer {
    /// Creates a new [`SingleAuthorityResizer`] with initial logical size and [`ResizeConstraints`].
    #[must_use]
    pub fn new(initial_width: u32, initial_height: u32, constraints: ResizeConstraints) -> Self {
        let min_w = constraints.min_width.max(2);
        let min_h = constraints.min_height.max(2);
        let mut resizer = Self {
            min_width: min_w,
            min_height: min_h,
            max_width: constraints.max_width.max(min_w),
            max_height: constraints.max_height.max(min_h),
            grid_step: constraints.grid_step,
            debounce_ms: constraints.debounce_ms,
            last_commit_ms: None,
            current: AuthoritativeGeometry {
                geometry_epoch: GeometryEpoch(0),
                logical_width: 2,
                logical_height: 2,
                encoded_width: 2,
                encoded_height: 2,
                content_crop_rect: ContentCropRect {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 2,
                },
            },
        };
        let (lw, lh) = resizer.clamp_and_snap(initial_width, initial_height);
        resizer.current = build_geometry(GeometryEpoch(1), lw, lh);
        resizer
    }

    /// Returns the current host-authoritative geometry.
    #[must_use]
    pub const fn current(&self) -> AuthoritativeGeometry {
        self.current
    }

    /// Processes a viewer resize request tagged with the viewer's `known_epoch`.
    ///
    /// Rejects stale viewer epochs (`known_epoch < current.geometry_epoch`) to eliminate
    /// viewer-host oscillation, enforces debounce spacing, clamps to min/max and optional
    /// terminal grid steps, and advances [`GeometryEpoch`] strictly on accepted changes.
    pub fn request_resize(
        &mut self,
        requested_width: u32,
        requested_height: u32,
        known_epoch: GeometryEpoch,
        now_ms: u64,
    ) -> Option<AuthoritativeGeometry> {
        // Reject stale echoes from viewer that predate the host's authoritative epoch.
        if known_epoch < self.current.geometry_epoch {
            return None;
        }
        if let Some(last_ms) = self.last_commit_ms {
            if now_ms.saturating_sub(last_ms) < self.debounce_ms {
                return None;
            }
        }
        let (lw, lh) = self.clamp_and_snap(requested_width, requested_height);
        if lw == self.current.logical_width && lh == self.current.logical_height {
            return None;
        }
        let next_epoch = self.current.geometry_epoch.next();
        self.current = build_geometry(next_epoch, lw, lh);
        self.last_commit_ms = Some(now_ms);
        Some(self.current)
    }

    fn clamp_and_snap(&self, width: u32, height: u32) -> (u32, u32) {
        let mut w = width.clamp(self.min_width, self.max_width);
        let mut h = height.clamp(self.min_height, self.max_height);
        if let Some((cw, ch)) = self.grid_step {
            let cw = cw.max(1);
            let ch = ch.max(1);
            w = ((w / cw) * cw).clamp(self.min_width, self.max_width);
            h = ((h / ch) * ch).clamp(self.min_height, self.max_height);
        }
        (w, h)
    }
}

const fn build_geometry(epoch: GeometryEpoch, lw: u32, lh: u32) -> AuthoritativeGeometry {
    let encoded_width = if lw.is_multiple_of(2) {
        lw
    } else {
        lw.saturating_add(1)
    };
    let encoded_height = if lh.is_multiple_of(2) {
        lh
    } else {
        lh.saturating_add(1)
    };
    AuthoritativeGeometry {
        geometry_epoch: epoch,
        logical_width: lw,
        logical_height: lh,
        encoded_width,
        encoded_height,
        content_crop_rect: ContentCropRect {
            x: 0,
            y: 0,
            width: lw,
            height: lh,
        },
    }
}

/// Distinguishes healthy idle pauses from network packet loss in diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowStreamState {
    /// Actively transmitting frames.
    Active,
    /// Stream is intentionally paused or idle (static content or minimized); NOT packet loss.
    PausedIdle,
    /// Stream is experiencing packet loss or frame drops.
    PacketLoss,
}

/// Sanitized per-window streaming diagnostics snapshot (contains zero secrets, paths, or content).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowDiagnosticsSnapshot {
    /// Surface identifier.
    pub surface_id: SurfaceId,
    /// Sanitized display label safe for telemetry export.
    pub sanitized_label: String,
    /// Measured frames per second.
    pub fps: f32,
    /// Current stream bitrate in bits per second.
    pub bitrate_bps: u64,
    /// Negotiated video codec.
    pub codec: Codec,
    /// Whether hardware acceleration is active for this window.
    pub hw_accelerated: bool,
    /// Explicit stream state separating paused/idle from packet loss.
    pub state: WindowStreamState,
    /// Count of lost packets (always `0` when purely `PausedIdle`).
    pub lost_packets: u64,
}

impl WindowDiagnosticsSnapshot {
    /// Constructs a strictly sanitized [`WindowDiagnosticsSnapshot`].
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        surface_id: SurfaceId,
        raw_label: &str,
        fps: f32,
        bitrate_bps: u64,
        codec: Codec,
        hw_accelerated: bool,
        state: WindowStreamState,
        lost_packets: u64,
    ) -> Self {
        Self {
            surface_id,
            sanitized_label: sanitize_text(raw_label),
            fps,
            bitrate_bps,
            codec,
            hw_accelerated,
            state,
            lost_packets: if state == WindowStreamState::PausedIdle {
                0
            } else {
                lost_packets
            },
        }
    }
}

/// Aggregate multi-window streaming diagnostics snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateDiagnosticsSnapshot {
    /// Per-window sanitized snapshots.
    pub windows: Vec<WindowDiagnosticsSnapshot>,
    /// Combined bitrate across all windows in bits per second.
    pub total_bitrate_bps: u64,
    /// Sum of frame rates across active windows.
    pub total_fps: f32,
    /// Count of windows currently using hardware encoder acceleration.
    pub hw_accelerated_windows: usize,
    /// Count of windows in `PausedIdle` state.
    pub paused_idle_windows: usize,
    /// Count of windows experiencing `PacketLoss`.
    pub packet_loss_windows: usize,
}

impl AggregateDiagnosticsSnapshot {
    /// Aggregates a list of per-window snapshots into one summary.
    #[must_use]
    pub fn from_windows(windows: Vec<WindowDiagnosticsSnapshot>) -> Self {
        let total_bitrate_bps = windows
            .iter()
            .fold(0u64, |acc, w| acc.saturating_add(w.bitrate_bps));
        let total_fps = windows.iter().map(|w| w.fps).sum();
        let hw_accelerated_windows = windows.iter().filter(|w| w.hw_accelerated).count();
        let paused_idle_windows = windows
            .iter()
            .filter(|w| w.state == WindowStreamState::PausedIdle)
            .count();
        let packet_loss_windows = windows
            .iter()
            .filter(|w| w.state == WindowStreamState::PacketLoss)
            .count();
        Self {
            windows,
            total_bitrate_bps,
            total_fps,
            hw_accelerated_windows,
            paused_idle_windows,
            packet_loss_windows,
        }
    }
}
