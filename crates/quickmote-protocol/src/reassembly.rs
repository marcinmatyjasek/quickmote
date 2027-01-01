//! Dependency-aware video datagram reassembly and stale-frame recovery.

use std::collections::{BTreeMap, BTreeSet};

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};

use crate::error::ProtocolError;
use crate::video_datagram::{
    fec_parity_count, fec_parity_group, fec_parity_index_for_data, parse_video_datagram,
    xor_slice_in_place, FecParityGroup, VideoDatagramHeader, FEC_BLOCK_DATA_FRAGMENTS,
    FLAG_FEC_PARITY,
};

const FRAME_FLAGS_MASK: u8 = !FLAG_FEC_PARITY;
const LARGE_FRAME_MIN_FRAGMENTS: usize = FEC_BLOCK_DATA_FRAGMENTS;
const LARGE_FRAME_MAX_ABSOLUTE_AGE_FLOOR_US: u64 = 250_000;
const MIN_FRAME_AGE_US: u64 = 1_000;

const ADAPTIVE_LAN_RTT_THRESHOLD_MS: f64 = 10.0;
const ADAPTIVE_WIFI_RTT_THRESHOLD_MS: f64 = 35.0;
const ADAPTIVE_RTT_INPUT_CAP_MS: f64 = 500.0;

const ADAPTIVE_LAN_MIN_DEADLINE_MS: f64 = 25.0;
const ADAPTIVE_LAN_MAX_DEADLINE_MS: f64 = 40.0;
const ADAPTIVE_WIFI_MIN_DEADLINE_MS: f64 = 60.0;
const ADAPTIVE_WIFI_MAX_DEADLINE_MS: f64 = 90.0;
const ADAPTIVE_WAN_MIN_DEADLINE_MS: f64 = 120.0;
const ADAPTIVE_WAN_MAX_DEADLINE_MS: f64 = 200.0;

const ADAPTIVE_LAN_MAX_INFLIGHT_FRAMES: usize = 6;
const ADAPTIVE_WIFI_MAX_INFLIGHT_FRAMES: usize = 8;
const ADAPTIVE_WAN_MAX_INFLIGHT_FRAMES: usize = 10;
const MAX_NACK_MISSING_PER_FRAME: usize = 32;
const MAX_NACK_ATTEMPTS_PER_FRAGMENT: u8 = 2;
const DEFAULT_NACK_RTT_US: u64 = 25_000;
const MIN_NACK_RETRY_INTERVAL_US: u64 = 15_000;
const MAX_NACK_RETRY_INTERVAL_US: u64 = 120_000;
const MIN_NACK_DEADLINE_MARGIN_US: u64 = 10_000;
const MIN_NEWER_FRAME_TRAILING_IDLE_US: u64 = 12_000;
const MAX_TRACKED_AWAITING_KEYFRAME_DROPS: usize = 128;

/// Reason a video frame or datagram was dropped by [`FrameReassembler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropReason {
    /// Frame did not receive all fragments before expiring or being evicted.
    IncompleteFrame,
    /// Older incomplete or queued frame was superseded by a newer complete IDR keyframe.
    StaleGopJump,
    /// Non-keyframe (P-frame) could not be decoded while waiting for a fresh IDR keyframe.
    AwaitingKeyframe,
    /// Datagram belonged to an already-delivered or already-discarded older frame.
    DuplicateOrLate,
}

/// Complete video Access Unit reassembled from one or more QUIC video datagrams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReassembledFrame {
    /// Monotonically increasing frame sequence number.
    pub sequence: u64,
    /// Whether this frame is an IDR keyframe.
    pub is_keyframe: bool,
    /// Whether the wire header indicated inline parameter sets (SPS + PPS).
    pub has_param_sets: bool,
    /// Capture-start timestamp copied from the wire header (microseconds).
    pub capture_start_us: u64,
    /// Capture-done timestamp copied from the wire header (microseconds).
    pub capture_done_us: u64,
    /// Encode-start timestamp copied from the wire header (microseconds).
    pub encode_start_us: u64,
    /// Encode-done timestamp copied from the wire header (microseconds).
    pub encode_done_us: u64,
    /// Receiver monotonic timestamp when the final completing fragment arrived (microseconds).
    pub received_at_us: u64,
    /// Reassembled encoded frame payload bytes.
    pub payload: Vec<u8>,
}

impl ReassembledFrame {
    /// Converts this reassembled frame into a [`quickmote_media::EncodedPacket`] for decoding or
    /// telemetry reporting.
    #[must_use]
    pub fn into_encoded_packet(self, codec: Codec, backend: EncoderBackendKind) -> EncodedPacket {
        EncodedPacket {
            sequence: self.sequence,
            codec,
            backend,
            is_keyframe: self.is_keyframe,
            capture_start_us: self.capture_start_us,
            capture_done_us: self.capture_done_us,
            encode_start_us: self.encode_start_us,
            encode_done_us: self.encode_done_us,
            payload: self.payload,
        }
    }
}

/// Output produced by [`FrameReassembler::push_datagram`] or [`FrameReassembler::expire_stale`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReassemblyOutput {
    /// Complete frames ready for immediate decoding in ascending decode order.
    pub ready_frames: Vec<ReassembledFrame>,
    /// Dropped frame sequence numbers paired with the reason each frame was dropped.
    pub dropped: Vec<(u64, DropReason)>,
    /// `true` when the caller should send a `KeyframeRequest` over `SessionControl`.
    pub request_keyframe: bool,
}

/// Selective retransmission request naming missing data fragment indices for a video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NackRequest {
    /// Monotonic frame sequence number with missing fragments.
    pub frame_seq: u64,
    /// Zero-based missing data fragment indices in ascending order.
    pub missing_fragments: Vec<u16>,
}

/// Configuration bounds for [`FrameReassembler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameReassemblerConfig {
    /// Maximum number of concurrent in-flight frames retained before evicting the oldest frame.
    pub max_inflight_frames: usize,
    /// Maximum age of an undelivered frame in microseconds before it is expired as stale.
    pub max_frame_age_us: u64,
    /// Base cooldown in microseconds between consecutive keyframe recovery requests before
    /// storm-guard backoff applies.
    pub keyframe_request_cooldown_us: u64,
}

impl FrameReassemblerConfig {
    /// Returns a low-latency configuration tuned for interactive desktop streaming, expiring
    /// incomplete frames after `60 ms` and bounding in-flight buffering to `8` frames.
    #[must_use]
    pub const fn low_latency() -> Self {
        Self {
            max_inflight_frames: 8,
            max_frame_age_us: 60_000,
            keyframe_request_cooldown_us: DEFAULT_KEYFRAME_REQUEST_COOLDOWN_US,
        }
    }

    /// Computes a bounded, RTT-adaptive reassembly configuration for the active network path while
    /// keeping stale-frame eviction strict.
    ///
    /// - Direct LAN (`< 10 ms` RTT): tight `25–40 ms` deadline and `6` max in-flight frames.
    /// - Direct Wi-Fi (`10–35 ms` RTT): `60–90 ms` deadline and `8` max in-flight frames.
    /// - Direct WAN (`>= 35 ms` RTT) or DERP relay (`is_relayed = true`): `120–200 ms` deadline
    ///   and `10` max in-flight frames.
    #[must_use]
    pub fn adaptive_for_rtt_ms(rtt_ms: f64, is_relayed: bool) -> Self {
        let clamped_rtt_ms = if rtt_ms.is_nan() || rtt_ms <= 0.0 {
            0.0
        } else {
            rtt_ms.min(ADAPTIVE_RTT_INPUT_CAP_MS)
        };

        let (deadline_ms, max_inflight_frames) = if is_relayed {
            let ms = (clamped_rtt_ms * 2.0 + 100.0)
                .clamp(ADAPTIVE_WAN_MIN_DEADLINE_MS, ADAPTIVE_WAN_MAX_DEADLINE_MS);
            (ms, ADAPTIVE_WAN_MAX_INFLIGHT_FRAMES)
        } else if clamped_rtt_ms < ADAPTIVE_LAN_RTT_THRESHOLD_MS {
            let ms = (ADAPTIVE_LAN_MIN_DEADLINE_MS + clamped_rtt_ms * 1.5)
                .clamp(ADAPTIVE_LAN_MIN_DEADLINE_MS, ADAPTIVE_LAN_MAX_DEADLINE_MS);
            (ms, ADAPTIVE_LAN_MAX_INFLIGHT_FRAMES)
        } else if clamped_rtt_ms < ADAPTIVE_WIFI_RTT_THRESHOLD_MS {
            let ms = (ADAPTIVE_WIFI_MIN_DEADLINE_MS
                + (clamped_rtt_ms - ADAPTIVE_LAN_RTT_THRESHOLD_MS) * 1.2)
                .clamp(ADAPTIVE_WIFI_MIN_DEADLINE_MS, ADAPTIVE_WIFI_MAX_DEADLINE_MS);
            (ms, ADAPTIVE_WIFI_MAX_INFLIGHT_FRAMES)
        } else {
            let ms = (ADAPTIVE_WAN_MIN_DEADLINE_MS
                + (clamped_rtt_ms - ADAPTIVE_WIFI_RTT_THRESHOLD_MS) * 1.25)
                .clamp(ADAPTIVE_WAN_MIN_DEADLINE_MS, ADAPTIVE_WAN_MAX_DEADLINE_MS);
            (ms, ADAPTIVE_WAN_MAX_INFLIGHT_FRAMES)
        };

        let max_frame_age_us = (deadline_ms * 1_000.0).round() as u64;
        Self {
            max_inflight_frames,
            max_frame_age_us,
            keyframe_request_cooldown_us: DEFAULT_KEYFRAME_REQUEST_COOLDOWN_US,
        }
    }
}

impl Default for FrameReassemblerConfig {
    fn default() -> Self {
        Self {
            max_inflight_frames: 16,
            max_frame_age_us: 250_000,
            keyframe_request_cooldown_us: DEFAULT_KEYFRAME_REQUEST_COOLDOWN_US,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct NackState {
    attempts: u8,
    last_us: u64,
}

impl NackState {
    fn ready_at(self, initial_us: u64, retry_interval_us: u64) -> Option<u64> {
        match self.attempts {
            0 => Some(initial_us),
            MAX_NACK_ATTEMPTS_PER_FRAGMENT.. => None,
            _ => Some(initial_us.max(self.last_us.saturating_add(retry_interval_us))),
        }
    }

    fn record(&mut self, now_us: u64) {
        self.attempts += 1;
        self.last_us = now_us;
    }

    fn likely_recovered(self, now_us: u64, min_delay_us: u64) -> bool {
        self.attempts > 1
            || (self.attempts == 1 && now_us.saturating_sub(self.last_us) >= min_delay_us)
    }
}

#[derive(Debug)]
struct InflightFrame {
    header: VideoDatagramHeader,
    first_seen_us: u64,
    last_seen_us: u64,
    fragments: Vec<Option<Vec<u8>>>,
    received_count: usize,
    fec_parity: Vec<Option<Vec<u8>>>,
    // Indices below data_end are either present or have a first-observed gap time.
    data_end: usize,
    gaps: BTreeMap<usize, u64>,
    frag_nacks: Vec<NackState>,
    used_fec_recovery: bool,
    used_nack_recovery: bool,
}

impl InflightFrame {
    fn new(mut header: VideoDatagramHeader, now_us: u64) -> Self {
        let frag_count = usize::from(header.frag_count);
        header.flags &= FRAME_FLAGS_MASK;
        Self {
            header,
            first_seen_us: now_us,
            last_seen_us: now_us,
            fragments: vec![None; frag_count],
            received_count: 0,
            fec_parity: vec![None; fec_parity_count(frag_count)],
            data_end: 0,
            gaps: BTreeMap::new(),
            frag_nacks: vec![NackState::default(); frag_count],
            used_fec_recovery: false,
            used_nack_recovery: false,
        }
    }

    fn store_data(&mut self, idx: usize, payload: Vec<u8>) {
        if idx < self.data_end {
            self.gaps.remove(&idx);
        } else {
            for missing in self.data_end..idx {
                self.gaps.insert(missing, self.last_seen_us);
            }
            self.data_end = idx + 1;
        }
        self.fragments[idx] = Some(payload);
        self.received_count += 1;
    }

    const fn is_complete(&self) -> bool {
        self.received_count == self.fragments.len()
    }

    fn expiry_at_us(&self, base_age: u64) -> u64 {
        if self.fragments.len() < LARGE_FRAME_MIN_FRAGMENTS {
            self.first_seen_us.saturating_add(base_age)
        } else {
            let idle_deadline = self.last_seen_us.saturating_add(base_age);
            let max_abs_age = base_age
                .saturating_mul(3)
                .max(LARGE_FRAME_MAX_ABSOLUTE_AGE_FLOOR_US);
            let abs_deadline = self.first_seen_us.saturating_add(max_abs_age);
            idle_deadline.min(abs_deadline)
        }
    }

    fn group_can_recover_with_parity(
        &self,
        group: FecParityGroup,
        parity: &[u8],
        pending_data: Option<(usize, usize)>,
    ) -> bool {
        if parity.len() < 3 {
            return false;
        }
        let mut missing_count = 0usize;
        let mut recovered_len = u16::from_be_bytes([parity[0], parity[1]]);

        for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
            if let Some(frag) = self.fragments[idx].as_deref() {
                let Ok(len) = u16::try_from(frag.len()) else {
                    return false;
                };
                recovered_len ^= len;
            } else if let Some((pending_idx, pending_len)) = pending_data {
                if pending_idx == idx {
                    let Ok(len) = u16::try_from(pending_len) else {
                        return false;
                    };
                    recovered_len ^= len;
                } else {
                    missing_count += 1;
                }
            } else {
                missing_count += 1;
            }
        }

        if missing_count != 1 {
            return false;
        }

        let recovered_len = usize::from(recovered_len);
        recovered_len > 0 && recovered_len <= parity.len() - 2
    }

    fn would_complete_with(&self, header: &VideoDatagramHeader, payload: &[u8]) -> bool {
        if header.frag_count != self.header.frag_count {
            return false;
        }
        if (header.flags & FRAME_FLAGS_MASK) != (self.header.flags & FRAME_FLAGS_MASK) {
            return false;
        }
        let frag_count = self.fragments.len();
        if self.is_complete() {
            return true;
        }

        if header.is_fec_parity() {
            if frag_count < 2 || self.received_count + 1 != frag_count || payload.len() < 3 {
                return false;
            }
            let parity_idx = usize::from(header.frag_idx);
            let Some(group) = fec_parity_group(frag_count, parity_idx) else {
                return false;
            };
            if self.fec_parity.get(parity_idx).is_none_or(Option::is_some) {
                return false;
            }
            return self.group_can_recover_with_parity(group, payload, None);
        }

        let idx = usize::from(header.frag_idx);
        if idx >= frag_count || self.fragments[idx].is_some() {
            return false;
        }
        if self.received_count + 1 == frag_count {
            return true;
        }
        if self.received_count + 2 == frag_count && frag_count >= 2 {
            if let Some(parity_idx) = fec_parity_index_for_data(frag_count, idx) {
                if let (Some(group), Some(parity)) = (
                    fec_parity_group(frag_count, parity_idx),
                    self.fec_parity.get(parity_idx).and_then(Option::as_deref),
                ) {
                    return self.group_can_recover_with_parity(
                        group,
                        parity,
                        Some((idx, payload.len())),
                    );
                }
            }
        }
        false
    }

    fn try_recover_fec_group(&mut self, parity_idx: usize) {
        let frag_count = self.fragments.len();
        if frag_count < 2 || self.is_complete() {
            return;
        }
        let Some(group) = fec_parity_group(frag_count, parity_idx) else {
            return;
        };
        let Some(parity) = self.fec_parity.get(parity_idx).and_then(Option::as_deref) else {
            return;
        };
        if parity.len() < 3 {
            return;
        }

        let mut missing_idx = None;
        let mut missing_count = 0usize;
        for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
            if self.fragments[idx].is_none() {
                missing_idx = Some(idx);
                missing_count += 1;
                if missing_count > 1 {
                    return;
                }
            }
        }

        if missing_count != 1 {
            return;
        }
        let Some(missing_idx) = missing_idx else {
            return;
        };

        let mut recovered_len = u16::from_be_bytes([parity[0], parity[1]]);
        let parity_data = &parity[2..];

        for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
            if let Some(frag) = self.fragments[idx].as_deref() {
                let Ok(len) = u16::try_from(frag.len()) else {
                    return;
                };
                recovered_len ^= len;
            }
        }

        let recovered_len = usize::from(recovered_len);
        if recovered_len == 0 || recovered_len > parity_data.len() {
            return;
        }

        let mut recovered = parity_data[..recovered_len].to_vec();
        for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
            if let Some(frag) = self.fragments[idx].as_deref() {
                xor_slice_in_place(&mut recovered, frag);
            }
        }

        self.store_data(missing_idx, recovered);
        self.used_fec_recovery = true;
    }

    fn insert_fragment(
        &mut self,
        header: &VideoDatagramHeader,
        payload: &[u8],
        now_us: u64,
        min_nack_recovery_delay_us: u64,
    ) -> Result<(), ProtocolError> {
        if header.frag_count != self.header.frag_count {
            return Err(ProtocolError::InconsistentFragmentMetadata {
                frame_seq: header.frame_seq,
                reason: "frag_count mismatch across fragments",
            });
        }
        if (header.flags & FRAME_FLAGS_MASK) != (self.header.flags & FRAME_FLAGS_MASK) {
            return Err(ProtocolError::InconsistentFragmentMetadata {
                frame_seq: header.frame_seq,
                reason: "flags mismatch across fragments",
            });
        }
        if header.capture_start_us != self.header.capture_start_us
            || header.capture_done_us != self.header.capture_done_us
            || header.encode_start_us != self.header.encode_start_us
            || header.encode_done_us != self.header.encode_done_us
        {
            return Err(ProtocolError::InconsistentFragmentMetadata {
                frame_seq: header.frame_seq,
                reason: "timestamps mismatch across fragments",
            });
        }

        self.last_seen_us = now_us;
        if header.is_fec_parity() {
            let slot = usize::from(header.frag_idx);
            if !self.is_complete()
                && slot < self.fec_parity.len()
                && self.fec_parity[slot].is_none()
            {
                self.fec_parity[slot] = Some(payload.to_vec());
                self.try_recover_fec_group(slot);
            }
        } else {
            let idx = usize::from(header.frag_idx);
            if self.fragments[idx].is_none() {
                if self.frag_nacks[idx].likely_recovered(now_us, min_nack_recovery_delay_us) {
                    self.used_nack_recovery = true;
                }
                self.store_data(idx, payload.to_vec());
                if let Some(parity_idx) = fec_parity_index_for_data(self.fragments.len(), idx) {
                    self.try_recover_fec_group(parity_idx);
                }
            }
        }
        Ok(())
    }

    fn nack_candidates(
        &self,
        newer_frame_arrived: bool,
        min_gap_age_us: u64,
        retry_interval_us: u64,
    ) -> impl Iterator<Item = (usize, u64)> + '_ {
        let interior = self
            .gaps
            .iter()
            .map(move |(&idx, &since)| (idx, since.saturating_add(min_gap_age_us)));
        let idle = if newer_frame_arrived {
            (min_gap_age_us / 2)
                .max(MIN_NEWER_FRAME_TRAILING_IDLE_US)
                .min(min_gap_age_us)
        } else {
            min_gap_age_us
        };
        let trailing_due = self.last_seen_us.saturating_add(idle);

        // A tail larger than the request limit has never been NACKed: it
        // only shrinks, and all its fragments become eligible together.
        // With interior gaps, one extra candidate still signals overflow.
        let tail_len = self.fragments.len() - self.data_end;
        let tail_len = if tail_len > MAX_NACK_MISSING_PER_FRAME && self.gaps.is_empty() {
            0
        } else {
            tail_len.min(MAX_NACK_MISSING_PER_FRAME + 1)
        };
        let trailing =
            (self.data_end..self.data_end + tail_len).map(move |idx| (idx, trailing_due));
        interior.chain(trailing).filter_map(move |(idx, initial)| {
            self.frag_nacks[idx]
                .ready_at(initial, retry_interval_us)
                .map(|due| (idx, due))
        })
    }

    fn into_reassembled_frame(self, received_at_us: u64) -> ReassembledFrame {
        let total_len: usize = self
            .fragments
            .iter()
            .filter_map(|frag| frag.as_ref().map(Vec::len))
            .sum();
        let mut payload = Vec::with_capacity(total_len);
        for frag in self.fragments.into_iter().flatten() {
            payload.extend_from_slice(&frag);
        }

        ReassembledFrame {
            sequence: self.header.frame_seq,
            is_keyframe: self.header.is_keyframe(),
            has_param_sets: self.header.has_param_sets(),
            capture_start_us: self.header.capture_start_us,
            capture_done_us: self.header.capture_done_us,
            encode_start_us: self.header.encode_start_us,
            encode_done_us: self.header.encode_done_us,
            received_at_us,
            payload,
        }
    }
}

const DEFAULT_KEYFRAME_REQUEST_COOLDOWN_US: u64 = 100_000;
const MAX_KEYFRAME_REQUEST_COOLDOWN_US: u64 = 500_000;
const RECOVERY_STORM_THRESHOLD: u32 = 3;

/// Dependency-aware video frame reassembler for unreliable QUIC datagrams.
///
/// Enforces H.264/inter-frame decode dependencies: starts in `awaiting_keyframe` mode, reassembles
/// out-of-order and duplicate fragments cleanly, jumps directly to newer complete IDR keyframes
/// (`StaleGopJump`), drops dependent P-frames when loss occurs (`AwaitingKeyframe`), and throttles
/// keyframe requests with adaptive storm-guard backoff until clean recovery.
#[derive(Debug)]
pub struct FrameReassembler {
    config: FrameReassemblerConfig,
    inflight: BTreeMap<u64, InflightFrame>,
    awaiting_keyframe: bool,
    last_keyframe_request_us: Option<u64>,
    consecutive_keyframe_requests: u32,
    dependency_drops: u64,
    fec_recovered_frames: u64,
    nack_recovered_frames: u64,
    last_delivered_seq: Option<u64>,
    // Fragment zero of the next expected sequence, before any header has arrived.
    next_frame_nack: NackState,
    discarded_up_to: Option<u64>,
    awaiting_keyframe_dropped_seqs: BTreeSet<u64>,
    earliest_expiry_us: Option<u64>,
    last_rtt_us: u64,
}

impl FrameReassembler {
    /// Creates a new [`FrameReassembler`] starting in `awaiting_keyframe` mode.
    #[must_use]
    pub fn new(mut config: FrameReassemblerConfig) -> Self {
        if config.max_inflight_frames == 0 {
            config.max_inflight_frames = 1;
        }
        Self {
            config,
            inflight: BTreeMap::new(),
            awaiting_keyframe: true,
            last_keyframe_request_us: None,
            consecutive_keyframe_requests: 0,
            dependency_drops: 0,
            fec_recovered_frames: 0,
            nack_recovered_frames: 0,
            last_delivered_seq: None,
            next_frame_nack: NackState::default(),
            discarded_up_to: None,
            awaiting_keyframe_dropped_seqs: BTreeSet::new(),
            earliest_expiry_us: None,
            last_rtt_us: DEFAULT_NACK_RTT_US,
        }
    }

    /// Returns `true` when the reassembler is waiting for an IDR keyframe before delivering
    /// dependent P-frames.
    #[must_use]
    pub const fn is_awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    /// Returns the cumulative count of frames dropped due to inter-frame decode dependencies
    /// ([`DropReason::AwaitingKeyframe`] or [`DropReason::StaleGopJump`]).
    #[must_use]
    pub const fn dependency_drops(&self) -> u64 {
        self.dependency_drops
    }

    /// Returns the cumulative count of completed frames that relied on XOR FEC parity to recover
    /// one or more missing data fragments.
    #[must_use]
    pub const fn fec_recovered_frames(&self) -> u64 {
        self.fec_recovered_frames
    }

    /// Returns the cumulative count of completed frames that recovered one or more missing data
    /// fragments via selective retransmission (NACK).
    #[must_use]
    pub const fn nack_recovered_frames(&self) -> u64 {
        self.nack_recovered_frames
    }

    /// Returns `true` when `3` or more consecutive keyframe recovery requests have been emitted
    /// without a clean frame delivery, indicating an active IDR recovery storm.
    #[must_use]
    pub const fn is_in_recovery_storm(&self) -> bool {
        self.consecutive_keyframe_requests >= RECOVERY_STORM_THRESHOLD
    }

    /// Returns the sequence number of the most recently delivered frame, if any.
    #[must_use]
    pub const fn last_delivered_sequence(&self) -> Option<u64> {
        self.last_delivered_seq
    }

    /// Returns `true` when at least one incomplete or queued frame is currently held in flight.
    #[must_use]
    pub fn has_inflight(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// Returns the currently configured maximum frame age in microseconds.
    #[must_use]
    pub const fn max_frame_age_us(&self) -> u64 {
        self.config.max_frame_age_us
    }

    /// Dynamically updates the maximum in-flight frame age (e.g., scaled to observed QUIC RTT).
    pub fn set_max_frame_age_us(&mut self, max_frame_age_us: u64) {
        let clamped = max_frame_age_us.max(MIN_FRAME_AGE_US);
        if self.config.max_frame_age_us != clamped {
            self.config.max_frame_age_us = clamped;
            self.refresh_earliest_expiry();
        }
    }

    fn refresh_earliest_expiry(&mut self) {
        self.earliest_expiry_us = self
            .inflight
            .values()
            .map(|frame| self.frame_expiry_at_us(frame))
            .min();
    }

    /// Returns the remaining delay in microseconds until the earliest in-flight frame expires at
    /// `now_us`, `Some(0)` if at least one frame is already overdue, or `None` when no frames are
    /// in flight.
    #[must_use]
    pub fn next_expiry_delay_us(&self, now_us: u64) -> Option<u64> {
        Some(self.earliest_expiry_us?.saturating_sub(now_us))
    }

    /// Feeds one raw video datagram received at monotonic timestamp `now_us`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if the datagram fails wire parsing or conflicts with metadata
    /// previously received for the same `frame_seq`.
    pub fn push_datagram(
        &mut self,
        bytes: &[u8],
        now_us: u64,
    ) -> Result<ReassemblyOutput, ProtocolError> {
        let (header, slice) = parse_video_datagram(bytes)?;
        self.push_parsed_datagram(header, slice, now_us)
    }

    pub(crate) fn push_parsed_datagram(
        &mut self,
        header: VideoDatagramHeader,
        slice: &[u8],
        now_us: u64,
    ) -> Result<ReassemblyOutput, ProtocolError> {
        let mut output = ReassemblyOutput::default();

        if self.is_late_or_discarded(header.frame_seq, header.is_keyframe()) {
            if !header.is_fec_parity() {
                output
                    .dropped
                    .push((header.frame_seq, DropReason::DuplicateOrLate));
            }
            return Ok(output);
        }

        // If this datagram immediately completes a non-stale IDR keyframe, let the GOP jump
        // drop older frames as `StaleGopJump` instead of expiring them with a spurious keyframe
        // request.
        let completes_fresh_keyframe = header.is_keyframe()
            && ((!header.is_fec_parity() && header.frag_count == 1)
                || self.inflight.get(&header.frame_seq).is_some_and(|frame| {
                    frame.would_complete_with(&header, slice) && !self.is_expired(frame, now_us)
                }));

        if !completes_fresh_keyframe
            && self
                .earliest_expiry_us
                .is_some_and(|earliest| now_us >= earliest)
        {
            self.expire_stale_into(now_us, &mut output);
            if self.is_late_or_discarded(header.frame_seq, header.is_keyframe()) {
                if !header.is_fec_parity() {
                    output
                        .dropped
                        .push((header.frame_seq, DropReason::DuplicateOrLate));
                }
                return Ok(output);
            }
        }

        let mut expiry_dirty = false;
        let min_nack_recovery_delay_us = if self.last_rtt_us >= MIN_NACK_RETRY_INTERVAL_US {
            self.last_rtt_us / 2
        } else {
            0
        };
        let frame = if let Some(existing) = self.inflight.get_mut(&header.frame_seq) {
            expiry_dirty = existing.fragments.len() >= LARGE_FRAME_MIN_FRAGMENTS;
            existing
        } else {
            if self.awaiting_keyframe
                && !header.is_keyframe()
                && !self.has_inflight_keyframe_before(header.frame_seq)
            {
                if header.is_fec_parity() {
                    return Ok(output);
                }
                self.record_awaiting_keyframe_drop(header.frame_seq);
                self.record_drop(&mut output, header.frame_seq, DropReason::AwaitingKeyframe);
                if self.should_request_keyframe(now_us) {
                    self.record_keyframe_request(now_us, &mut output);
                }
                return Ok(output);
            }

            let mut frame = InflightFrame::new(header, now_us);
            if self.last_delivered_seq.and_then(|seq| seq.checked_add(1)) == Some(header.frame_seq)
            {
                frame.frag_nacks[0] = std::mem::take(&mut self.next_frame_nack);
            }
            let frame_expiry = self.frame_expiry_at_us(&frame);
            self.earliest_expiry_us = Some(
                self.earliest_expiry_us
                    .map_or(frame_expiry, |prev| prev.min(frame_expiry)),
            );
            self.inflight.entry(header.frame_seq).or_insert(frame)
        };

        let was_complete = frame.is_complete();
        frame.insert_fragment(&header, slice, now_us, min_nack_recovery_delay_us)?;
        if !was_complete && frame.is_complete() {
            if frame.used_fec_recovery {
                self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
            }
            if frame.used_nack_recovery {
                self.nack_recovered_frames = self.nack_recovered_frames.saturating_add(1);
            }
        }

        if frame.is_complete() && header.is_keyframe() {
            self.deliver_keyframe_jump(header.frame_seq, now_us, &mut output);
            self.drain_consecutive_ready(now_us, &mut output);
            self.refresh_earliest_expiry();
            return Ok(output);
        }

        let prev_len = self.inflight.len();
        if !self.awaiting_keyframe {
            self.drain_consecutive_ready(now_us, &mut output);
        }

        self.enforce_inflight_limit(now_us, &mut output);
        if expiry_dirty || self.inflight.len() != prev_len {
            self.refresh_earliest_expiry();
        }
        Ok(output)
    }

    /// Expires any in-flight frames whose age has reached `max_frame_age_us` at `now_us`,
    /// dropping dependent P-frames and requesting a fresh keyframe when loss occurs.
    pub fn expire_stale(&mut self, now_us: u64) -> ReassemblyOutput {
        let mut output = ReassemblyOutput::default();
        self.expire_stale_into(now_us, &mut output);
        output
    }

    // A small delta can fit in one datagram with no parity. Only probe a single
    // hole blocking the decode chain, never guess a fragment count or walk a
    // sequence range. Fragment zero supplies the header for normal reassembly.
    fn missing_frame_nack(
        &self,
        now_us: u64,
        min_gap_age_us: u64,
        retry_interval_us: u64,
        deadline_margin_us: u64,
    ) -> Option<(u64, u64)> {
        if self.awaiting_keyframe {
            return None;
        }
        let seq = self.last_delivered_seq?.checked_add(1)?;
        let (&first_seq, first) = self.inflight.first_key_value()?;
        if first_seq != seq.checked_add(1)? || first.header.is_keyframe() {
            return None;
        }
        let due = self
            .next_frame_nack
            .ready_at(
                first.first_seen_us.saturating_add(min_gap_age_us),
                retry_interval_us,
            )?
            .max(now_us);
        (self.earliest_expiry_us?.saturating_sub(due) >= deadline_margin_us)
            .then_some((seq, due - now_us))
    }

    /// Scans in-flight incomplete frames in sequence order and emits [`NackRequest`]s for eligible
    /// missing data fragments using a default `25 ms` RTT estimate.
    ///
    /// Delegates to [`Self::collect_nacks_with_rtt`] with `rtt_us = 25_000`.
    pub fn collect_nacks(&mut self, now_us: u64, min_gap_age_us: u64) -> Vec<NackRequest> {
        self.collect_nacks_with_rtt(now_us, min_gap_age_us, DEFAULT_NACK_RTT_US)
    }

    /// Scans in-flight incomplete frames in sequence order and emits per-fragment [`NackRequest`]s
    /// with up to 2 RTT-paced attempts (`1.25 * RTT`, clamped to `15..=120 ms`) per missing data
    /// fragment.
    ///
    /// - A single wholly missing frame before the first buffered delta is probed for fragment
    ///   zero after the same reordering grace period. A cache miss still expires normally.
    /// - Interior gaps (`idx < highest_received_idx`) are tracked per fragment from the first time
    ///   a higher-index fragment arrives and become eligible once that individual gap has persisted
    ///   for at least `min_gap_age_us`, preventing spurious NACKs during packet reordering on large
    ///   frames.
    /// - Trailing missing fragments (`idx > highest_received_idx`) become eligible once the frame
    ///   has been idle for at least `min_gap_age_us`, or `min_gap_age_us / 2` (floored at `12 ms`
    ///   and never exceeding `min_gap_age_us`) when a newer frame is already in flight.
    ///
    /// Frames whose remaining expiry budget is smaller than `rtt_us.max(10_000)` are skipped
    /// because a retransmission would not arrive in time. Frames with more than 32 qualifying
    /// missing data fragments are skipped so reassembly expiry/IDR recovery handles heavy burst
    /// loss without flooding NACK requests.
    pub fn collect_nacks_with_rtt(
        &mut self,
        now_us: u64,
        min_gap_age_us: u64,
        rtt_us: u64,
    ) -> Vec<NackRequest> {
        self.last_rtt_us = rtt_us;
        let highest_inflight_seq = self.inflight.keys().next_back().copied().unwrap_or(0);
        let retry_interval_us = rtt_us
            .saturating_add(rtt_us / 4)
            .clamp(MIN_NACK_RETRY_INTERVAL_US, MAX_NACK_RETRY_INTERVAL_US);
        let deadline_margin_us = rtt_us.max(MIN_NACK_DEADLINE_MARGIN_US);
        let base_age = self.config.max_frame_age_us;
        let mut requests = Vec::new();

        if let Some((frame_seq, 0)) = self.missing_frame_nack(
            now_us,
            min_gap_age_us,
            retry_interval_us,
            deadline_margin_us,
        ) {
            self.next_frame_nack.record(now_us);
            requests.push(NackRequest {
                frame_seq,
                missing_fragments: vec![0],
            });
        }

        for frame in self.inflight.values_mut() {
            if frame.is_complete() {
                continue;
            }
            let expiry_us = frame.expiry_at_us(base_age);
            if expiry_us.saturating_sub(now_us) < deadline_margin_us {
                continue;
            }

            let newer_frame_arrived = highest_inflight_seq > frame.header.frame_seq;
            let missing_fragments: Vec<u16> = frame
                .nack_candidates(newer_frame_arrived, min_gap_age_us, retry_interval_us)
                .filter(|&(_, due)| due <= now_us)
                .map(|(idx, _)| idx as u16)
                .take(MAX_NACK_MISSING_PER_FRAME + 1)
                .collect();

            if (1..=MAX_NACK_MISSING_PER_FRAME).contains(&missing_fragments.len()) {
                for &frag_idx in &missing_fragments {
                    let idx = usize::from(frag_idx);
                    frame.frag_nacks[idx].record(now_us);
                }
                requests.push(NackRequest {
                    frame_seq: frame.header.frame_seq,
                    missing_fragments,
                });
            }
        }

        requests
    }

    /// Returns the minimum remaining delay in microseconds until any incomplete in-flight frame
    /// becomes eligible for [`Self::collect_nacks`], `Some(0)` if at least one frame is already
    /// eligible, or `None` when no frame has remaining NACK eligibility before expiry.
    ///
    /// Delegates to [`Self::next_nack_delay_with_rtt_us`] with `rtt_us = 25_000`.
    #[must_use]
    pub fn next_nack_delay_us(&self, now_us: u64, min_gap_age_us: u64) -> Option<u64> {
        self.next_nack_delay_with_rtt_us(now_us, min_gap_age_us, DEFAULT_NACK_RTT_US)
    }

    /// Returns the minimum remaining delay in microseconds until any incomplete in-flight frame
    /// becomes eligible for [`Self::collect_nacks_with_rtt`], accounting for both initial
    /// (attempt-0) gaps and RTT-paced retry (attempt-1) delays, `Some(0)` if at least one frame
    /// is already eligible, or `None` when all missing fragments have exhausted their NACK
    /// attempts or the remaining expiry budget is insufficient.
    #[must_use]
    pub fn next_nack_delay_with_rtt_us(
        &self,
        now_us: u64,
        min_gap_age_us: u64,
        rtt_us: u64,
    ) -> Option<u64> {
        let highest_inflight_seq = self.inflight.keys().next_back().copied().unwrap_or(0);
        let retry_interval_us = rtt_us
            .saturating_add(rtt_us / 4)
            .clamp(MIN_NACK_RETRY_INTERVAL_US, MAX_NACK_RETRY_INTERVAL_US);
        let deadline_margin_us = rtt_us.max(MIN_NACK_DEADLINE_MARGIN_US);
        let mut min_delay = self
            .missing_frame_nack(
                now_us,
                min_gap_age_us,
                retry_interval_us,
                deadline_margin_us,
            )
            .map(|(_, delay)| delay);

        for frame in self.inflight.values() {
            if frame.is_complete() {
                continue;
            }
            let expiry_us = self.frame_expiry_at_us(frame);
            if expiry_us.saturating_sub(now_us) < deadline_margin_us {
                continue;
            }

            let newer_frame_arrived = highest_inflight_seq > frame.header.frame_seq;
            let mut target_us = u64::MAX;
            let mut eligible_at_target = 0;
            for (_, due) in
                frame.nack_candidates(newer_frame_arrived, min_gap_age_us, retry_interval_us)
            {
                let ready = due.max(now_us);
                if ready < target_us {
                    target_us = ready;
                    eligible_at_target = 1;
                } else if ready == target_us {
                    eligible_at_target += 1;
                }
            }
            if expiry_us.saturating_sub(target_us) < deadline_margin_us {
                continue;
            }

            if (1..=MAX_NACK_MISSING_PER_FRAME).contains(&eligible_at_target) {
                let delay = target_us.saturating_sub(now_us);
                if delay == 0 {
                    return Some(0);
                }
                min_delay = Some(min_delay.map_or(delay, |prev| prev.min(delay)));
            }
        }

        min_delay
    }

    fn frame_expiry_at_us(&self, frame: &InflightFrame) -> u64 {
        frame.expiry_at_us(self.config.max_frame_age_us)
    }

    fn is_expired(&self, frame: &InflightFrame, now_us: u64) -> bool {
        now_us >= self.frame_expiry_at_us(frame)
    }

    fn is_late_or_discarded(&self, seq: u64, is_keyframe: bool) -> bool {
        self.last_delivered_seq.is_some_and(|last| seq <= last)
            || self.discarded_up_to.is_some_and(|floor| seq <= floor)
            || (!is_keyframe && self.awaiting_keyframe_dropped_seqs.contains(&seq))
    }

    fn has_inflight_keyframe_before(&self, seq: u64) -> bool {
        self.inflight
            .range(..seq)
            .any(|(_, frame)| frame.header.is_keyframe())
    }

    const fn effective_keyframe_cooldown_us(&self) -> u64 {
        let base = self.config.keyframe_request_cooldown_us;
        let multiplier = match self.consecutive_keyframe_requests {
            0..=2 => 1,
            3 => 2,
            _ => 4,
        };
        let scaled = base.saturating_mul(multiplier);
        if scaled > MAX_KEYFRAME_REQUEST_COOLDOWN_US {
            MAX_KEYFRAME_REQUEST_COOLDOWN_US
        } else {
            scaled
        }
    }

    const fn should_request_keyframe(&self, now_us: u64) -> bool {
        match self.last_keyframe_request_us {
            None => true,
            Some(prev) => now_us.saturating_sub(prev) >= self.effective_keyframe_cooldown_us(),
        }
    }

    fn record_keyframe_request(&mut self, now_us: u64, output: &mut ReassemblyOutput) {
        self.last_keyframe_request_us = Some(now_us);
        self.consecutive_keyframe_requests = self.consecutive_keyframe_requests.saturating_add(1);
        output.request_keyframe = true;
    }

    fn record_drop(&mut self, output: &mut ReassemblyOutput, seq: u64, reason: DropReason) {
        if matches!(
            reason,
            DropReason::AwaitingKeyframe | DropReason::StaleGopJump
        ) {
            self.dependency_drops = self.dependency_drops.saturating_add(1);
        }
        output.dropped.push((seq, reason));
    }

    fn record_discarded(&mut self, seq: u64) {
        self.discarded_up_to = Some(self.discarded_up_to.map_or(seq, |prev| prev.max(seq)));
    }

    fn record_awaiting_keyframe_drop(&mut self, seq: u64) {
        self.awaiting_keyframe_dropped_seqs.insert(seq);
        while self.awaiting_keyframe_dropped_seqs.len() > MAX_TRACKED_AWAITING_KEYFRAME_DROPS {
            let _ = self.awaiting_keyframe_dropped_seqs.pop_first();
        }
    }

    fn deliver_keyframe_jump(
        &mut self,
        keyframe_seq: u64,
        now_us: u64,
        output: &mut ReassemblyOutput,
    ) {
        let stale_seqs: Vec<u64> = self
            .inflight
            .range(..keyframe_seq)
            .map(|(&seq, _)| seq)
            .collect();
        for seq in stale_seqs {
            self.inflight.remove(&seq);
            self.record_drop(output, seq, DropReason::StaleGopJump);
        }

        if let Some(frame) = self.inflight.remove(&keyframe_seq) {
            self.awaiting_keyframe = false;
            self.awaiting_keyframe_dropped_seqs.clear();
            self.last_keyframe_request_us = None;
            self.consecutive_keyframe_requests = 0;
            self.next_frame_nack = NackState::default();
            self.last_delivered_seq = Some(keyframe_seq);
            output
                .ready_frames
                .push(frame.into_reassembled_frame(now_us));
        }
    }

    fn drain_consecutive_ready(&mut self, now_us: u64, output: &mut ReassemblyOutput) {
        while let Some(last) = self.last_delivered_seq {
            let Some(next_seq) = last.checked_add(1) else {
                break;
            };
            let ready = self
                .inflight
                .get(&next_seq)
                .is_some_and(InflightFrame::is_complete);
            if !ready {
                break;
            }
            if let Some(frame) = self.inflight.remove(&next_seq) {
                let delivered_at = frame.last_seen_us.max(now_us);
                self.consecutive_keyframe_requests = 0;
                self.last_delivered_seq = Some(next_seq);
                output
                    .ready_frames
                    .push(frame.into_reassembled_frame(delivered_at));
            }
        }
    }

    fn purge_leading_dependent_p_frames(&mut self, output: &mut ReassemblyOutput) {
        let to_drop: Vec<u64> = self
            .inflight
            .iter()
            .take_while(|(_, frame)| !frame.header.is_keyframe())
            .map(|(&seq, _)| seq)
            .collect();
        for seq in to_drop {
            self.inflight.remove(&seq);
            self.record_drop(output, seq, DropReason::AwaitingKeyframe);
        }
    }

    fn enforce_inflight_limit(&mut self, now_us: u64, output: &mut ReassemblyOutput) {
        while self.inflight.len() > self.config.max_inflight_frames {
            let Some((oldest_seq, oldest_frame)) = self.inflight.pop_first() else {
                break;
            };
            let reason = if oldest_frame.is_complete() {
                DropReason::AwaitingKeyframe
            } else {
                DropReason::IncompleteFrame
            };
            self.record_drop(output, oldest_seq, reason);
            self.record_discarded(oldest_seq);
            self.awaiting_keyframe = true;
            if self.should_request_keyframe(now_us) {
                self.record_keyframe_request(now_us, output);
            }
            self.purge_leading_dependent_p_frames(output);
        }
    }

    fn expire_stale_into(&mut self, now_us: u64, output: &mut ReassemblyOutput) {
        let has_any_expired = self
            .inflight
            .values()
            .any(|frame| self.is_expired(frame, now_us));
        if !has_any_expired {
            return;
        }

        let mut to_remove: Vec<(u64, DropReason, bool)> = Vec::new();
        let mut chain_broken = false;

        for (&seq, frame) in &self.inflight {
            if self.is_expired(frame, now_us) {
                let reason = if frame.is_complete() {
                    DropReason::AwaitingKeyframe
                } else {
                    DropReason::IncompleteFrame
                };
                to_remove.push((seq, reason, true));
                chain_broken = true;
            } else if frame.header.is_keyframe() {
                chain_broken = false;
            } else if chain_broken {
                to_remove.push((seq, DropReason::AwaitingKeyframe, false));
            }
        }

        if to_remove.is_empty() {
            return;
        }

        for (seq, reason, was_expired) in to_remove {
            self.inflight.remove(&seq);
            self.record_drop(output, seq, reason);
            if was_expired {
                self.record_discarded(seq);
            }
        }

        self.awaiting_keyframe = true;
        if self.should_request_keyframe(now_us) {
            self.record_keyframe_request(now_us, output);
        }
        self.refresh_earliest_expiry();
    }
}
