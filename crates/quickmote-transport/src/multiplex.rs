//! Concurrent server admission control, v1.1+ prefixed unidirectional QUIC stream multiplexing,
//! and adaptive bulk-transfer throttling.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use quickmote_protocol::{
    decode_stream_preamble, encode_stream_preamble, ProtocolError, StreamPreamble, TrafficClass,
    STREAM_PREAMBLE_LEN,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::TransportError;
use crate::impairment::{BulkThrottleConfig, BulkTransferThrottle, ResponsivenessSample};

/// Default maximum number of active concurrent QUIC connections admitted by [`ConcurrencyGate`].
pub const DEFAULT_MAX_CONCURRENT_CONNECTIONS: usize = 32;

/// Default maximum number of concurrent in-flight QUIC handshakes admitted by [`ConcurrencyGate`].
pub const DEFAULT_MAX_PENDING_HANDSHAKES: usize = 16;

/// Default low-water threshold in bytes for Quinn's outbound datagram send buffer before
/// [`AdaptiveBulkThrottle`] backs off and yields.
pub const DEFAULT_ADAPTIVE_SEND_BUFFER_LOW_WATER_BYTES: usize = 256 * 1024;

/// Default cooperative yield delay applied by [`AdaptiveBulkThrottle`] under send-buffer or
/// interactive input-burst pressure.
pub const DEFAULT_ADAPTIVE_PRESSURE_YIELD_DELAY: Duration = Duration::from_millis(5);

const APPS_CONTROL_STREAM_PRIORITY: i32 = 15;

/// Explicit upper bounds governing concurrent QUIC handshakes and active sessions on a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrentServerLimits {
    /// Maximum number of active established connections permitted simultaneously (default: `32`).
    pub max_concurrent_connections: usize,
    /// Maximum number of pending TLS/control handshakes permitted concurrently (default: `16`).
    pub max_pending_handshakes: usize,
}

impl Default for ConcurrentServerLimits {
    fn default() -> Self {
        Self {
            max_concurrent_connections: DEFAULT_MAX_CONCURRENT_CONNECTIONS,
            max_pending_handshakes: DEFAULT_MAX_PENDING_HANDSHAKES,
        }
    }
}

/// RAII permit representing one in-flight handshake slot acquired from [`ConcurrencyGate`].
///
/// Releasing (dropping) this permit immediately restores capacity to the handshake semaphore.
#[derive(Debug)]
pub struct HandshakePermit {
    _permit: OwnedSemaphorePermit,
}

/// RAII permit representing one active connection slot acquired from [`ConcurrencyGate`].
///
/// Releasing (dropping) this permit immediately restores capacity to the connection semaphore.
#[derive(Debug)]
pub struct ConnectionPermit {
    _permit: OwnedSemaphorePermit,
}

/// Non-blocking semaphore-backed admission gate bounding concurrent QUIC handshakes and active
/// connections so `endpoint.accept()` never blocks sequentially on slow peers.
#[derive(Debug, Clone)]
pub struct ConcurrencyGate {
    limits: ConcurrentServerLimits,
    handshakes: Arc<Semaphore>,
    connections: Arc<Semaphore>,
}

impl Default for ConcurrencyGate {
    fn default() -> Self {
        Self::new(ConcurrentServerLimits::default())
    }
}

impl ConcurrencyGate {
    /// Constructs a new [`ConcurrencyGate`] enforcing `limits`.
    #[must_use]
    pub fn new(limits: ConcurrentServerLimits) -> Self {
        Self {
            limits,
            handshakes: Arc::new(Semaphore::new(limits.max_pending_handshakes)),
            connections: Arc::new(Semaphore::new(limits.max_concurrent_connections)),
        }
    }

    /// Returns the configured [`ConcurrentServerLimits`].
    #[must_use]
    pub const fn limits(&self) -> ConcurrentServerLimits {
        self.limits
    }

    /// Attempts to acquire a handshake slot without blocking.
    ///
    /// Returns `None` when [`ConcurrentServerLimits::max_pending_handshakes`] slots are currently
    /// held so the accept loop can immediately shed load instead of stalling.
    #[must_use]
    pub fn try_acquire_handshake(&self) -> Option<HandshakePermit> {
        Arc::clone(&self.handshakes)
            .try_acquire_owned()
            .ok()
            .map(|permit| HandshakePermit { _permit: permit })
    }

    /// Attempts to acquire an active connection slot without blocking.
    ///
    /// Returns `None` when [`ConcurrentServerLimits::max_concurrent_connections`] slots are
    /// currently held.
    #[must_use]
    pub fn try_acquire_connection(&self) -> Option<ConnectionPermit> {
        Arc::clone(&self.connections)
            .try_acquire_owned()
            .ok()
            .map(|permit| ConnectionPermit { _permit: permit })
    }

    /// Returns the number of currently available handshake permits.
    #[must_use]
    pub fn available_handshake_permits(&self) -> usize {
        self.handshakes.available_permits()
    }

    /// Returns the number of currently available active-connection permits.
    #[must_use]
    pub fn available_connection_permits(&self) -> usize {
        self.connections.available_permits()
    }

    /// Returns the number of currently active in-flight handshakes.
    #[must_use]
    pub fn active_handshakes(&self) -> usize {
        self.limits
            .max_pending_handshakes
            .saturating_sub(self.handshakes.available_permits())
    }

    /// Returns the number of currently active established connections.
    #[must_use]
    pub fn active_connections(&self) -> usize {
        self.limits
            .max_concurrent_connections
            .saturating_sub(self.connections.available_permits())
    }
}

/// Returns the Quinn QUIC stream priority associated with a v1.1+ [`StreamPreamble`].
///
/// Higher numeric values are scheduled ahead of lower values:
/// `Input (30) > Control (20) > AppsControl (15) > Clipboard (10) > CatalogLowPriority/FileTransfer (0)`.
#[must_use]
pub const fn stream_preamble_priority(preamble: StreamPreamble) -> i32 {
    match preamble {
        StreamPreamble::Input => match TrafficClass::InputEvents.quic_stream_priority() {
            Some(p) => p,
            None => 30,
        },
        StreamPreamble::Control => match TrafficClass::SessionControl.quic_stream_priority() {
            Some(p) => p,
            None => 20,
        },
        StreamPreamble::AppsControl => APPS_CONTROL_STREAM_PRIORITY,
        StreamPreamble::Clipboard => match TrafficClass::Clipboard.quic_stream_priority() {
            Some(p) => p,
            None => 10,
        },
        StreamPreamble::CatalogLowPriority | StreamPreamble::FileTransfer => {
            match TrafficClass::FileTransfer.quic_stream_priority() {
                Some(p) => p,
                None => 0,
            }
        }
    }
}

/// Opens a new unidirectional QUIC stream on `conn`, assigns its priority from `preamble`, and
/// immediately writes the 4-byte [`StreamPreamble`] wire tag.
///
/// Intended for negotiated v1.1+ auxiliary streams (application catalog, icons, file transfers,
/// and dedicated apps control traffic) so they never block the primary real-time control stream.
///
/// # Errors
///
/// Returns [`TransportError::SessionEnded`] or [`TransportError::QuicConnection`] if opening the
/// unidirectional stream fails, or [`TransportError::Io`] if setting stream priority or writing
/// the 4-byte preamble fails.
pub async fn open_prefixed_uni_stream(
    conn: &quinn::Connection,
    preamble: StreamPreamble,
) -> Result<quinn::SendStream, TransportError> {
    let mut send = conn.open_uni().await.map_err(map_uni_connection_error)?;
    send.set_priority(stream_preamble_priority(preamble))
        .map_err(|err| {
            TransportError::Io(format!(
                "failed to set stream priority for {preamble:?}: {err}"
            ))
        })?;
    let tag = encode_stream_preamble(preamble);
    send.write_all(&tag).await.map_err(|err| {
        TransportError::Io(format!(
            "failed to write stream preamble {preamble:?}: {err}"
        ))
    })?;
    Ok(send)
}

/// Accepts the next peer-initiated unidirectional QUIC stream on `conn`, reads its 4-byte
/// [`StreamPreamble`] tag, and returns the decoded preamble alongside the remaining stream reader.
///
/// # Errors
///
/// Returns [`TransportError::SessionEnded`] if the connection or stream closed cleanly before the
/// preamble, [`TransportError::Protocol`] if the preamble is truncated or unrecognized,
/// [`TransportError::QuicConnection`] on unexpected connection loss, or [`TransportError::Io`] on
/// stream read failure.
pub async fn accept_prefixed_uni_stream(
    conn: &quinn::Connection,
) -> Result<(StreamPreamble, quinn::RecvStream), TransportError> {
    let mut recv = conn.accept_uni().await.map_err(map_uni_connection_error)?;
    let mut tag = [0u8; STREAM_PREAMBLE_LEN];
    recv.read_exact(&mut tag).await.map_err(|err| match err {
        quinn::ReadExactError::FinishedEarly(0) => {
            TransportError::SessionEnded("prefixed uni stream closed before preamble".to_string())
        }
        quinn::ReadExactError::FinishedEarly(actual) => {
            TransportError::Protocol(ProtocolError::TruncatedFrame {
                expected_at_least: STREAM_PREAMBLE_LEN,
                actual,
            })
        }
        quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(conn_err)) => {
            map_uni_connection_error(conn_err)
        }
        quinn::ReadExactError::ReadError(other) => {
            TransportError::Io(format!("failed to read stream preamble: {other}"))
        }
    })?;

    let preamble = decode_stream_preamble(&tag)?;
    Ok((preamble, recv))
}

/// Configuration for [`AdaptiveBulkThrottle`], combining AIMD responsiveness throttling with
/// QUIC send-buffer headroom and interactive input-burst protection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdaptiveBulkThrottleConfig {
    /// Underlying AIMD [`BulkThrottleConfig`].
    pub base: BulkThrottleConfig,
    /// Minimum free space in Quinn's outbound datagram queue in bytes before bulk transfers back
    /// off and cooperatively yield (default: `256 KiB`).
    pub send_buffer_low_water_bytes: usize,
    /// Extra cooperative pacing delay applied whenever send-buffer headroom is below
    /// `send_buffer_low_water_bytes` or an interactive input burst is active (default: `5 ms`).
    pub pressure_yield_delay: Duration,
}

impl Default for AdaptiveBulkThrottleConfig {
    fn default() -> Self {
        Self {
            base: BulkThrottleConfig::default(),
            send_buffer_low_water_bytes: DEFAULT_ADAPTIVE_SEND_BUFFER_LOW_WATER_BYTES,
            pressure_yield_delay: DEFAULT_ADAPTIVE_PRESSURE_YIELD_DELAY,
        }
    }
}

/// Live transport pressure signals evaluated by [`AdaptiveBulkThrottle::observe`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdaptiveBulkSnapshot {
    /// Current measured QUIC round-trip time.
    pub rtt: Duration,
    /// Current measured interactive input latency in milliseconds.
    pub input_latency_ms: f64,
    /// Current observed packet-loss percentage in `0.0..=100.0`.
    pub packet_loss_pct: f64,
    /// Current free space remaining in Quinn's outbound datagram send buffer in bytes.
    pub datagram_send_buffer_space: usize,
    /// `true` while an interactive pointer/keyboard input burst is active.
    pub interactive_input_burst: bool,
}

/// Adaptive low-priority bulk-transfer rate controller wrapping [`BulkTransferThrottle`].
///
/// Dynamically reduces chunk bitrate and cooperatively yields whenever QUIC RTT spikes,
/// `datagram_send_buffer_space` drops below the configured low-water mark, or an active
/// interactive input burst flag is raised.
#[derive(Debug, Clone)]
pub struct AdaptiveBulkThrottle {
    inner: BulkTransferThrottle,
    config: AdaptiveBulkThrottleConfig,
    interactive_input_burst: Arc<AtomicBool>,
    should_yield: bool,
    pressure_events: u64,
}

impl AdaptiveBulkThrottle {
    /// Creates a new [`AdaptiveBulkThrottle`] from `config`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if `config.base` fails validation.
    pub fn new(config: AdaptiveBulkThrottleConfig) -> Result<Self, TransportError> {
        let inner = BulkTransferThrottle::new(config.base)?;
        Ok(Self {
            inner,
            config,
            interactive_input_burst: Arc::new(AtomicBool::new(false)),
            should_yield: false,
            pressure_events: 0,
        })
    }

    /// Returns a shared reference to the wrapped [`BulkTransferThrottle`].
    #[must_use]
    pub const fn inner(&self) -> &BulkTransferThrottle {
        &self.inner
    }

    /// Returns the active bulk transfer bitrate cap in kilobits per second.
    #[must_use]
    pub const fn current_rate_kbps(&self) -> u32 {
        self.inner.current_rate_kbps()
    }

    /// Returns `true` when the active bulk rate is currently throttled below `max_rate_kbps`.
    #[must_use]
    pub const fn is_throttled(&self) -> bool {
        self.inner.is_throttled()
    }

    /// Returns `true` when the latest observation detected RTT, send-buffer, or input-burst
    /// pressure requiring bulk transfers to yield cooperatively.
    #[must_use]
    pub const fn should_yield(&self) -> bool {
        self.should_yield
    }

    /// Returns the cumulative number of pressure events observed by this controller.
    #[must_use]
    pub const fn pressure_events(&self) -> u64 {
        self.pressure_events
    }

    /// Sets or clears the shared interactive input-burst flag.
    pub fn set_interactive_input_burst(&self, active: bool) {
        self.interactive_input_burst
            .store(active, Ordering::Relaxed);
    }

    /// Returns `true` when the shared interactive input-burst flag is currently set.
    #[must_use]
    pub fn is_interactive_input_burst(&self) -> bool {
        self.interactive_input_burst.load(Ordering::Relaxed)
    }

    /// Returns a clone of the shared atomic interactive input-burst flag so an input task can
    /// raise or clear burst pressure without locking the bulk transfer task.
    #[must_use]
    pub fn input_burst_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.interactive_input_burst)
    }

    /// Evaluates `snapshot` (combining it with the shared interactive input-burst flag), updates
    /// the wrapped [`BulkTransferThrottle`], and returns the updated bitrate cap in kilobits per
    /// second.
    pub fn observe(&mut self, snapshot: &AdaptiveBulkSnapshot) -> u32 {
        let low_buffer =
            snapshot.datagram_send_buffer_space < self.config.send_buffer_low_water_bytes;
        let input_burst = snapshot.interactive_input_burst || self.is_interactive_input_burst();
        let rtt_ms = snapshot.rtt.as_secs_f64() * 1_000.0;
        let rtt_spike = !rtt_ms.is_finite() || rtt_ms > self.config.base.rtt_threshold_ms;
        let input_latency_high = !snapshot.input_latency_ms.is_finite()
            || snapshot.input_latency_ms > self.config.base.input_latency_threshold_ms;
        let loss_high = !snapshot.packet_loss_pct.is_finite()
            || snapshot.packet_loss_pct > self.config.base.loss_threshold_pct;

        let effective_rtt_ms = if low_buffer {
            if rtt_ms.is_finite() {
                rtt_ms.max(self.config.base.rtt_threshold_ms + 1.0)
            } else {
                self.config.base.rtt_threshold_ms + 1.0
            }
        } else {
            rtt_ms
        };
        let effective_input_latency_ms = if input_burst {
            if snapshot.input_latency_ms.is_finite() {
                snapshot
                    .input_latency_ms
                    .max(self.config.base.input_latency_threshold_ms + 1.0)
            } else {
                self.config.base.input_latency_threshold_ms + 1.0
            }
        } else {
            snapshot.input_latency_ms
        };

        let sample = ResponsivenessSample {
            rtt_ms: effective_rtt_ms,
            input_latency_ms: effective_input_latency_ms,
            packet_loss_pct: snapshot.packet_loss_pct,
        };
        let updated_rate = self.inner.update(&sample);

        let pressured = low_buffer || input_burst || rtt_spike || input_latency_high || loss_high;
        self.should_yield = pressured;
        if pressured {
            self.pressure_events = self.pressure_events.saturating_add(1);
        }
        updated_rate
    }

    /// Samples live `rtt` and `datagram_send_buffer_space` from `conn`, evaluates pressure
    /// alongside the shared input-burst flag, and returns the updated bitrate cap in kilobits per
    /// second.
    pub fn observe_connection(
        &mut self,
        conn: &quinn::Connection,
        input_latency_ms: f64,
        packet_loss_pct: f64,
    ) -> u32 {
        let snapshot = AdaptiveBulkSnapshot {
            rtt: conn.rtt(),
            input_latency_ms,
            packet_loss_pct,
            datagram_send_buffer_space: conn.datagram_send_buffer_space(),
            interactive_input_burst: self.is_interactive_input_burst(),
        };
        self.observe(&snapshot)
    }

    /// Computes the pacing delay for transmitting `chunk_bytes`, adding
    /// [`AdaptiveBulkThrottleConfig::pressure_yield_delay`] whenever pressure is active.
    #[must_use]
    pub fn pacing_delay_for_chunk(&self, chunk_bytes: usize) -> Duration {
        let base_delay = self.inner.pacing_delay_for_chunk(chunk_bytes);
        if self.should_yield || self.is_interactive_input_burst() {
            base_delay.saturating_add(self.config.pressure_yield_delay)
        } else {
            base_delay
        }
    }

    /// Cooperatively yields and sleeps for [`Self::pacing_delay_for_chunk`] between bulk chunks.
    pub async fn pace_chunk(&self, chunk_bytes: usize) {
        let delay = self.pacing_delay_for_chunk(chunk_bytes);
        if self.should_yield || self.is_interactive_input_burst() {
            tokio::task::yield_now().await;
        }
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    /// Streams `payload` onto `send` in `chunk_bytes` slices, continuously sampling `conn` and
    /// dynamically backing off or yielding whenever RTT, send-buffer headroom, or interactive
    /// input-burst pressure rises.
    ///
    /// Returns the total number of bytes written.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if `chunk_bytes == 0` when `payload` is non-empty, or if
    /// writing to `send` fails.
    pub async fn stream_payload(
        &mut self,
        conn: &quinn::Connection,
        send: &mut quinn::SendStream,
        payload: &[u8],
        chunk_bytes: usize,
    ) -> Result<u64, TransportError> {
        if payload.is_empty() {
            return Ok(0);
        }
        if chunk_bytes == 0 {
            return Err(TransportError::Io(
                "invalid adaptive bulk chunk_bytes 0: must be > 0".to_string(),
            ));
        }

        let mut written = 0usize;
        for chunk in payload.chunks(chunk_bytes) {
            self.observe_connection(conn, 0.0, 0.0);
            send.write_all(chunk).await.map_err(|err| {
                TransportError::Io(format!("failed to write adaptive bulk chunk: {err}"))
            })?;
            written += chunk.len();
            if written < payload.len() {
                self.pace_chunk(chunk.len()).await;
            }
        }
        Ok(u64::try_from(written).unwrap_or(u64::MAX))
    }
}

fn map_uni_connection_error(err: quinn::ConnectionError) -> TransportError {
    match err {
        quinn::ConnectionError::ApplicationClosed(close) => {
            let text = String::from_utf8_lossy(&close.reason);
            if text.is_empty() {
                TransportError::SessionEnded("connection closed by peer".to_string())
            } else {
                TransportError::SessionEnded(text.into_owned())
            }
        }
        quinn::ConnectionError::LocallyClosed => {
            TransportError::SessionEnded("connection closed locally".to_string())
        }
        quinn::ConnectionError::TimedOut => {
            TransportError::SessionEnded("connection timed out".to_string())
        }
        other => TransportError::QuicConnection(other.to_string()),
    }
}
