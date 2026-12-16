//! Isolated network impairment simulation and automatic bulk file-transfer throttling.
//!
//! Provides:
//! - [`NetworkImpairmentConfig`] and [`ImpairedDatagramShaper`] for testing packet loss (random,
//!   burst, or deterministic per-fragment drops for XOR FEC recovery) completely separately from
//!   reduced bandwidth token-bucket pacing, added propagation delay, and jitter.
//! - [`BulkThrottleConfig`], [`ResponsivenessSample`], [`BulkTransferThrottle`], and
//!   [`stream_throttled_bulk_payload`] for low-priority bulk file transfers that automatically
//!   back off when interactive desktop responsiveness degrades.

use std::time::Duration;

use crate::error::TransportError;

const XORSHIFT_SEED_MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// Configuration for isolated network impairment simulation on outgoing video datagrams.
///
/// Packet loss ([`Self::packet_loss_pct`], [`Self::burst_loss_len`], [`Self::drop_fragment_indices`])
/// and bandwidth shaping ([`Self::bandwidth_limit_kbps`]) operate independently so tests can
/// isolate packet loss from reduced bandwidth.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkImpairmentConfig {
    /// Target random packet loss percentage in `0.0..=100.0`.
    pub packet_loss_pct: f64,
    /// Number of consecutive fragments dropped each time a random loss event triggers (`>= 1`).
    pub burst_loss_len: usize,
    /// Deterministic zero-based fragment indices to drop on every frame (for example `[0]` drops
    /// fragment `0` of every multi-fragment frame to exercise XOR FEC recovery deterministically).
    pub drop_fragment_indices: Vec<usize>,
    /// Optional token-bucket egress bandwidth cap in kilobits per second (`> 0` when `Some`).
    ///
    /// Completely independent of [`Self::packet_loss_pct`].
    pub bandwidth_limit_kbps: Option<u32>,
    /// Base propagation delay added to every transmitted datagram in milliseconds.
    pub added_delay_ms: u64,
    /// Maximum deterministic uniform jitter in milliseconds (`0..=jitter_ms`) added to each send.
    pub jitter_ms: u64,
    /// Deterministic PRNG seed ensuring reproducible packet-loss and jitter sequences.
    pub seed: u64,
}

impl Default for NetworkImpairmentConfig {
    fn default() -> Self {
        Self::clean()
    }
}

impl NetworkImpairmentConfig {
    /// Returns a clean pass-through configuration with zero packet loss, no bandwidth cap, and
    /// zero added delay or jitter.
    #[must_use]
    pub const fn clean() -> Self {
        Self {
            packet_loss_pct: 0.0,
            burst_loss_len: 1,
            drop_fragment_indices: Vec::new(),
            bandwidth_limit_kbps: None,
            added_delay_ms: 0,
            jitter_ms: 0,
            seed: 0,
        }
    }

    /// Returns a configuration that injects random packet loss only, with no bandwidth cap or
    /// added delay.
    #[must_use]
    pub const fn packet_loss_only(loss_pct: f64, seed: u64) -> Self {
        Self {
            packet_loss_pct: loss_pct,
            burst_loss_len: 1,
            drop_fragment_indices: Vec::new(),
            bandwidth_limit_kbps: None,
            added_delay_ms: 0,
            jitter_ms: 0,
            seed,
        }
    }

    /// Returns a configuration that deterministically drops the specified zero-based fragment
    /// indices on every frame with zero random loss and no bandwidth cap.
    #[must_use]
    pub const fn partial_frame_loss(drop_fragment_indices: Vec<usize>) -> Self {
        Self {
            packet_loss_pct: 0.0,
            burst_loss_len: 1,
            drop_fragment_indices,
            bandwidth_limit_kbps: None,
            added_delay_ms: 0,
            jitter_ms: 0,
            seed: 0,
        }
    }

    /// Returns a configuration that caps egress bandwidth to `kbps` kilobits per second with zero
    /// packet loss.
    #[must_use]
    pub const fn bandwidth_limit_only(kbps: u32) -> Self {
        Self {
            packet_loss_pct: 0.0,
            burst_loss_len: 1,
            drop_fragment_indices: Vec::new(),
            bandwidth_limit_kbps: Some(kbps),
            added_delay_ms: 0,
            jitter_ms: 0,
            seed: 0,
        }
    }

    /// Validates all fields of this impairment configuration.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if `packet_loss_pct` is outside `0.0..=100.0` (or non-finite),
    /// `burst_loss_len == 0`, or `bandwidth_limit_kbps == Some(0)`.
    pub fn validate(&self) -> Result<(), TransportError> {
        if !self.packet_loss_pct.is_finite() || !(0.0..=100.0).contains(&self.packet_loss_pct) {
            return Err(TransportError::Io(format!(
                "invalid packet_loss_pct {}: must be finite and within 0.0..=100.0",
                self.packet_loss_pct
            )));
        }
        if self.burst_loss_len == 0 {
            return Err(TransportError::Io(
                "invalid burst_loss_len 0: must be >= 1".to_string(),
            ));
        }
        if matches!(self.bandwidth_limit_kbps, Some(0)) {
            return Err(TransportError::Io(
                "invalid bandwidth_limit_kbps 0: must be > 0".to_string(),
            ));
        }
        Ok(())
    }

    /// Returns `true` when at least one impairment rule (loss, fragment drop, bandwidth cap,
    /// delay, or jitter) is enabled.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.packet_loss_pct > 0.0
            || !self.drop_fragment_indices.is_empty()
            || self.bandwidth_limit_kbps.is_some()
            || self.added_delay_ms > 0
            || self.jitter_ms > 0
    }
}

/// Cumulative accounting counters recorded by [`ImpairedDatagramShaper`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImpairmentStats {
    /// Total number of datagrams submitted to [`ImpairedDatagramShaper::decide`].
    pub datagrams_submitted: u64,
    /// Number of submitted datagrams permitted to transmit.
    pub datagrams_sent: u64,
    /// Number of submitted datagrams dropped by deterministic or random loss rules.
    pub datagrams_dropped: u64,
    /// Total payload bytes across all submitted datagrams.
    pub bytes_submitted: u64,
    /// Total payload bytes across all transmitted datagrams.
    pub bytes_sent: u64,
    /// Cumulative pacing, propagation delay, and jitter wait time in microseconds.
    pub total_pacing_wait_us: u64,
}

impl ImpairmentStats {
    /// Returns the observed packet-loss percentage across submitted datagrams, or `0.0` when no
    /// datagrams have been submitted.
    #[must_use]
    pub fn effective_loss_pct(&self) -> f64 {
        if self.datagrams_submitted == 0 {
            return 0.0;
        }
        (self.datagrams_dropped as f64 / self.datagrams_submitted as f64) * 100.0
    }
}

/// Per-datagram forwarding decision returned by [`ImpairedDatagramShaper::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramDecision {
    /// Transmit the datagram after sleeping for `wait` (immediate when [`Duration::ZERO`]).
    Send {
        /// Combined bandwidth-pacing, base delay, and jitter wait duration before sending.
        wait: Duration,
    },
    /// Drop the datagram without transmitting it.
    Drop,
}

/// Deterministic datagram loss injector and token-bucket egress bandwidth pacer.
#[derive(Debug, Clone)]
pub struct ImpairedDatagramShaper {
    config: NetworkImpairmentConfig,
    prng_state: u64,
    remaining_burst_drops: usize,
    next_available_us: Option<u64>,
    stats: ImpairmentStats,
}

impl ImpairedDatagramShaper {
    /// Constructs a validated [`ImpairedDatagramShaper`] from `config`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if [`NetworkImpairmentConfig::validate`] fails.
    pub fn new(config: NetworkImpairmentConfig) -> Result<Self, TransportError> {
        config.validate()?;
        let prng_state = init_xorshift_state(config.seed);
        Ok(Self {
            config,
            prng_state,
            remaining_burst_drops: 0,
            next_available_us: None,
            stats: ImpairmentStats::default(),
        })
    }

    /// Evaluates whether a datagram with zero-based `fragment_idx` and `payload_bytes` submitted
    /// at monotonic timestamp `now_us` should be sent (with an optional pacing/delay wait) or
    /// dropped.
    ///
    /// Deterministic [`NetworkImpairmentConfig::drop_fragment_indices`] rules are evaluated first,
    /// followed by burst/random [`NetworkImpairmentConfig::packet_loss_pct`] rules. When
    /// `packet_loss_pct == 0.0` and `drop_fragment_indices` is empty, datagrams are never dropped.
    pub fn decide(
        &mut self,
        fragment_idx: usize,
        payload_bytes: usize,
        now_us: u64,
    ) -> DatagramDecision {
        let bytes_u64 = u64::try_from(payload_bytes).unwrap_or(u64::MAX);
        self.stats.datagrams_submitted = self.stats.datagrams_submitted.saturating_add(1);
        self.stats.bytes_submitted = self.stats.bytes_submitted.saturating_add(bytes_u64);

        if self.should_drop(fragment_idx) {
            self.stats.datagrams_dropped = self.stats.datagrams_dropped.saturating_add(1);
            return DatagramDecision::Drop;
        }

        let pacing_wait_us = self.compute_bandwidth_wait_us(payload_bytes, now_us);
        let base_delay_us = self.config.added_delay_ms.saturating_mul(1_000);
        let jitter_us = self.sample_jitter_us();
        let total_wait_us = pacing_wait_us
            .saturating_add(base_delay_us)
            .saturating_add(jitter_us);

        self.stats.datagrams_sent = self.stats.datagrams_sent.saturating_add(1);
        self.stats.bytes_sent = self.stats.bytes_sent.saturating_add(bytes_u64);
        self.stats.total_pacing_wait_us = self
            .stats
            .total_pacing_wait_us
            .saturating_add(total_wait_us);

        DatagramDecision::Send {
            wait: Duration::from_micros(total_wait_us),
        }
    }

    /// Returns a snapshot of cumulative impairment statistics.
    #[must_use]
    pub const fn stats(&self) -> ImpairmentStats {
        self.stats
    }

    fn should_drop(&mut self, fragment_idx: usize) -> bool {
        if self.config.drop_fragment_indices.contains(&fragment_idx) {
            return true;
        }
        if self.remaining_burst_drops > 0 {
            self.remaining_burst_drops -= 1;
            return true;
        }
        if self.config.packet_loss_pct <= 0.0 {
            return false;
        }
        if self.config.packet_loss_pct >= 100.0 {
            return true;
        }

        let target_loss = self.config.packet_loss_pct / 100.0;
        let burst = self.config.burst_loss_len as f64;
        // Renewal-process trigger probability so steady-state loss equals `target_loss`.
        let trigger_prob = target_loss / (burst * (1.0 - target_loss) + target_loss);
        if self.next_unit_f64() < trigger_prob {
            self.remaining_burst_drops = self.config.burst_loss_len.saturating_sub(1);
            return true;
        }
        false
    }

    fn compute_bandwidth_wait_us(&mut self, payload_bytes: usize, now_us: u64) -> u64 {
        let Some(kbps) = self.config.bandwidth_limit_kbps else {
            return 0;
        };
        if payload_bytes == 0 {
            return 0;
        }
        let tx_time_us = serialization_time_us(payload_bytes, kbps);
        let start_us = self
            .next_available_us
            .map_or(now_us, |next| next.max(now_us));
        let finish_us = start_us.saturating_add(tx_time_us);
        self.next_available_us = Some(finish_us);
        finish_us.saturating_sub(now_us)
    }

    fn sample_jitter_us(&mut self) -> u64 {
        if self.config.jitter_ms == 0 {
            return 0;
        }
        let max_jitter_us = self.config.jitter_ms.saturating_mul(1_000);
        let span = max_jitter_us.saturating_add(1);
        if span == 0 {
            return self.next_u64();
        }
        self.next_u64() % span
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.prng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.prng_state = x;
        x
    }

    fn next_unit_f64(&mut self) -> f64 {
        // Use the top 53 bits for uniform IEEE-754 f64 coverage in [0.0, 1.0).
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }
}

const fn init_xorshift_state(seed: u64) -> u64 {
    let mixed = seed ^ XORSHIFT_SEED_MIX;
    if mixed == 0 {
        XORSHIFT_SEED_MIX
    } else {
        mixed
    }
}

fn serialization_time_us(bytes: usize, rate_kbps: u32) -> u64 {
    if bytes == 0 || rate_kbps == 0 {
        return 0;
    }
    let bits_ms = u128::try_from(bytes)
        .unwrap_or(u128::MAX)
        .saturating_mul(8_000);
    let us = bits_ms.div_ceil(u128::from(rate_kbps));
    u64::try_from(us).unwrap_or(u64::MAX)
}

/// Configuration for [`BulkTransferThrottle`] governing when low-priority bulk file transfers
/// automatically back off to protect interactive desktop responsiveness.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BulkThrottleConfig {
    /// Unthrottled ceiling bitrate for bulk transfers in kilobits per second (default: `50_000`).
    pub max_rate_kbps: u32,
    /// Minimum floor bitrate preserved under sustained congestion in kilobits per second
    /// (default: `256`).
    pub min_rate_kbps: u32,
    /// Round-trip time threshold in milliseconds above which bulk transfers throttle (default:
    /// `25.0`).
    pub rtt_threshold_ms: f64,
    /// Interactive input latency threshold in milliseconds above which bulk transfers throttle
    /// (default: `25.0`).
    pub input_latency_threshold_ms: f64,
    /// Packet-loss percentage threshold above which bulk transfers throttle (default: `0.5`).
    pub loss_threshold_pct: f64,
    /// Multiplicative reduction factor applied on each degraded sample in `(0.0, 1.0)` (default:
    /// `0.5`).
    pub backoff_factor: f64,
    /// Additive bitrate recovery step in kilobits per second applied on each healthy sample
    /// (default: `2_000`).
    pub recovery_step_kbps: u32,
}

impl Default for BulkThrottleConfig {
    fn default() -> Self {
        Self {
            max_rate_kbps: 50_000,
            min_rate_kbps: 256,
            rtt_threshold_ms: 25.0,
            input_latency_threshold_ms: 25.0,
            loss_threshold_pct: 0.5,
            backoff_factor: 0.5,
            recovery_step_kbps: 2_000,
        }
    }
}

impl BulkThrottleConfig {
    /// Validates all thresholds, bounds, and recovery parameters.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if any rate bound, threshold, backoff factor, or recovery
    /// step is outside its valid domain.
    pub fn validate(&self) -> Result<(), TransportError> {
        if self.min_rate_kbps == 0 {
            return Err(TransportError::Io(
                "invalid min_rate_kbps 0: must be > 0".to_string(),
            ));
        }
        if self.max_rate_kbps < self.min_rate_kbps {
            return Err(TransportError::Io(format!(
                "invalid max_rate_kbps {} < min_rate_kbps {}",
                self.max_rate_kbps, self.min_rate_kbps
            )));
        }
        if !self.rtt_threshold_ms.is_finite() || self.rtt_threshold_ms <= 0.0 {
            return Err(TransportError::Io(format!(
                "invalid rtt_threshold_ms {}: must be finite and > 0.0",
                self.rtt_threshold_ms
            )));
        }
        if !self.input_latency_threshold_ms.is_finite() || self.input_latency_threshold_ms <= 0.0 {
            return Err(TransportError::Io(format!(
                "invalid input_latency_threshold_ms {}: must be finite and > 0.0",
                self.input_latency_threshold_ms
            )));
        }
        if !self.loss_threshold_pct.is_finite() || !(0.0..=100.0).contains(&self.loss_threshold_pct)
        {
            return Err(TransportError::Io(format!(
                "invalid loss_threshold_pct {}: must be finite and within 0.0..=100.0",
                self.loss_threshold_pct
            )));
        }
        if !self.backoff_factor.is_finite()
            || self.backoff_factor <= 0.0
            || self.backoff_factor >= 1.0
        {
            return Err(TransportError::Io(format!(
                "invalid backoff_factor {}: must be finite and within (0.0, 1.0)",
                self.backoff_factor
            )));
        }
        if self.recovery_step_kbps == 0 {
            return Err(TransportError::Io(
                "invalid recovery_step_kbps 0: must be > 0".to_string(),
            ));
        }
        Ok(())
    }
}

/// Interactive desktop responsiveness measurements fed into [`BulkTransferThrottle::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResponsivenessSample {
    /// Current measured QUIC round-trip time in milliseconds.
    pub rtt_ms: f64,
    /// Current measured input-to-host latency in milliseconds.
    pub input_latency_ms: f64,
    /// Current observed packet-loss percentage in `0.0..=100.0`.
    pub packet_loss_pct: f64,
}

/// AIMD (multiplicative-decrease / additive-increase) rate controller that automatically
/// throttles low-priority bulk file transfers when interactive desktop responsiveness degrades.
#[derive(Debug, Clone)]
pub struct BulkTransferThrottle {
    config: BulkThrottleConfig,
    current_rate_kbps: u32,
    throttle_events: u64,
}

impl BulkTransferThrottle {
    /// Creates a new [`BulkTransferThrottle`] starting at `config.max_rate_kbps`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if [`BulkThrottleConfig::validate`] fails.
    pub fn new(config: BulkThrottleConfig) -> Result<Self, TransportError> {
        config.validate()?;
        Ok(Self {
            current_rate_kbps: config.max_rate_kbps,
            config,
            throttle_events: 0,
        })
    }

    /// Returns the active bulk transfer bitrate cap in kilobits per second.
    #[must_use]
    pub const fn current_rate_kbps(&self) -> u32 {
        self.current_rate_kbps
    }

    /// Returns `true` when the active bulk rate is currently reduced below `max_rate_kbps`.
    #[must_use]
    pub const fn is_throttled(&self) -> bool {
        self.current_rate_kbps < self.config.max_rate_kbps
    }

    /// Returns the cumulative number of degraded responsiveness samples that triggered backoff.
    #[must_use]
    pub const fn throttle_events(&self) -> u64 {
        self.throttle_events
    }

    /// Updates the active bulk transfer bitrate from a new [`ResponsivenessSample`] and returns
    /// the updated bitrate in kilobits per second.
    ///
    /// Multiplicatively reduces the rate down to [`BulkThrottleConfig::min_rate_kbps`] whenever
    /// RTT, input latency, or packet loss exceeds its configured threshold, and additively
    /// recovers toward [`BulkThrottleConfig::max_rate_kbps`] when all metrics are healthy.
    pub fn update(&mut self, sample: &ResponsivenessSample) -> u32 {
        let degraded = !(sample.rtt_ms <= self.config.rtt_threshold_ms
            && sample.input_latency_ms <= self.config.input_latency_threshold_ms
            && sample.packet_loss_pct <= self.config.loss_threshold_pct);

        if degraded {
            let scaled = (f64::from(self.current_rate_kbps) * self.config.backoff_factor).floor();
            let mut reduced = if scaled.is_finite() && scaled >= 0.0 {
                scaled as u32
            } else {
                self.config.min_rate_kbps
            };
            if reduced >= self.current_rate_kbps
                && self.current_rate_kbps > self.config.min_rate_kbps
            {
                reduced = self.current_rate_kbps.saturating_sub(1);
            }
            self.current_rate_kbps = reduced.max(self.config.min_rate_kbps);
            self.throttle_events = self.throttle_events.saturating_add(1);
        } else {
            self.current_rate_kbps = self
                .current_rate_kbps
                .saturating_add(self.config.recovery_step_kbps)
                .min(self.config.max_rate_kbps);
        }

        self.current_rate_kbps
    }

    /// Computes the pacing sleep duration required to transmit `chunk_bytes` at the current
    /// throttled bitrate.
    #[must_use]
    pub fn pacing_delay_for_chunk(&self, chunk_bytes: usize) -> Duration {
        Duration::from_micros(serialization_time_us(chunk_bytes, self.current_rate_kbps))
    }
}

/// Streams `total_bytes` of bulk payload data onto a QUIC [`quinn::SendStream`] in `chunk_bytes`
/// slices, pacing between slices using [`BulkTransferThrottle::pacing_delay_for_chunk`].
///
/// Leaves `send` open so callers can stream additional batches or update `throttle` between
/// calls before calling `send.finish()`. Returns the total number of bytes written.
///
/// # Errors
///
/// Returns [`TransportError::Io`] if `chunk_bytes == 0` when `total_bytes > 0`, or if writing to
/// the QUIC stream fails.
pub async fn stream_throttled_bulk_payload(
    send: &mut quinn::SendStream,
    total_bytes: usize,
    chunk_bytes: usize,
    throttle: &mut BulkTransferThrottle,
) -> Result<u64, TransportError> {
    if total_bytes == 0 {
        return Ok(0);
    }
    if chunk_bytes == 0 {
        return Err(TransportError::Io(
            "invalid bulk chunk_bytes 0: must be > 0".to_string(),
        ));
    }

    let mut buf = vec![0u8; chunk_bytes.min(total_bytes)];
    let mut written = 0usize;
    let mut seq = 0u8;

    while written < total_bytes {
        let len = (total_bytes - written).min(buf.len());
        buf[..len].fill(seq.wrapping_add(1));
        seq = seq.wrapping_add(1);

        send.write_all(&buf[..len]).await.map_err(|err| {
            TransportError::Io(format!("failed to write bulk transfer chunk: {err}"))
        })?;
        written += len;

        if written < total_bytes {
            let delay = throttle.pacing_delay_for_chunk(len);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
    }

    Ok(u64::try_from(written).unwrap_or(u64::MAX))
}
