//! Quinn transport configuration and async length-prefixed control stream framing helpers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quickmote_protocol::{
    decode_control_payload, decode_control_payload_for_version, encode_control_message,
    encode_control_message_for_version, ControlMessage, ProtocolError, ProtocolVersion,
    MAX_CONTROL_MESSAGE_BYTES,
};

use crate::error::TransportError;
use crate::tailscale::NetworkProfile;

/// Tailscale WireGuard-safe QUIC initial and maximum UDP payload MTU in bytes.
///
/// Tailscale WireGuard tunnels use a 1280-byte MTU; pinning QUIC to 1200 bytes and disabling
/// PMTU discovery prevents outer WireGuard fragmentation and drops on full-sized video datagrams.
pub const TAILSCALE_SAFE_QUIC_MTU: u16 = 1200;

/// Maximum per-datagram fragmentation budget in bytes for video packets sent over Tailscale.
///
/// Leaves headroom below [`TAILSCALE_SAFE_QUIC_MTU`] for QUIC short headers, frame framing, and
/// AEAD authentication tags.
pub const TAILSCALE_SAFE_DATAGRAM_BYTES: usize = 1150;

const DATAGRAM_RECEIVE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const DATAGRAM_SEND_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const DERP_DATAGRAM_SEND_BUFFER_BYTES: usize = 1024 * 1024;
const BBR_INITIAL_WINDOW_BYTES: u64 = 512 * 1024;
const WIFI_BBR_INITIAL_WINDOW_BYTES: u64 = 384 * 1024;
const WAN_BBR_INITIAL_WINDOW_BYTES: u64 = 256 * 1024;
const DERP_BBR_INITIAL_WINDOW_BYTES: u64 = 128 * 1024;
const UDP_SOCKET_BUFFER_CANDIDATES: [usize; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024];

/// Default QUIC keep-alive ping interval keeping NAT and Tailscale paths warm indefinitely.
pub const DEFAULT_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// Default QUIC maximum idle timeout before declaring an unresponsive peer unreachable (`120` s).
///
/// While the peer acknowledges keep-alive pings every [`DEFAULT_KEEP_ALIVE_INTERVAL`], an active
/// session stays open indefinitely even on a completely static desktop. Only sustained packet
/// non-delivery (e.g., a crashed host or lost network) triggers idle expiry.
pub const DEFAULT_MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Configurable QUIC keep-alive and idle-disconnect timeouts for Quickmote sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportTimeouts {
    /// Interval between automatic QUIC `PING` keep-alive frames (`None` disables keep-alives).
    pub keep_alive_interval: Option<Duration>,
    /// Maximum time without any acknowledged packet before closing the connection (`None` disables
    /// QUIC idle timeout completely while keep-alives continue probing peer reachability).
    pub max_idle_timeout: Option<Duration>,
}

impl Default for TransportTimeouts {
    fn default() -> Self {
        Self {
            keep_alive_interval: Some(DEFAULT_KEEP_ALIVE_INTERVAL),
            max_idle_timeout: Some(DEFAULT_MAX_IDLE_TIMEOUT),
        }
    }
}

impl TransportTimeouts {
    /// Builds [`TransportTimeouts`] using [`DEFAULT_KEEP_ALIVE_INTERVAL`] and an explicit idle
    /// timeout in seconds (`0` disables the QUIC idle timeout).
    #[must_use]
    pub const fn with_idle_timeout_secs(idle_timeout_secs: u64) -> Self {
        let max_idle_timeout = if idle_timeout_secs == 0 {
            None
        } else {
            Some(Duration::from_secs(idle_timeout_secs))
        };
        Self {
            keep_alive_interval: Some(DEFAULT_KEEP_ALIVE_INTERVAL),
            max_idle_timeout,
        }
    }
}

/// Creates and binds a non-blocking UDP socket on `addr` with best-effort OS-level send and
/// receive socket buffer sizing.
///
/// Attempts to configure 4 MiB buffers first, gracefully falling back to 2 MiB and 1 MiB if OS
/// sysctl limits cap UDP socket buffer sizes below 4 MiB.
///
/// # Errors
///
/// Returns [`TransportError::Io`] if socket creation, binding, or non-blocking configuration fails.
pub fn bind_tuned_udp_socket(addr: SocketAddr) -> Result<std::net::UdpSocket, TransportError> {
    let domain = socket2::Domain::for_address(addr);
    let socket = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    for &size in &UDP_SOCKET_BUFFER_CANDIDATES {
        if socket.set_recv_buffer_size(size).is_ok() {
            break;
        }
    }
    for &size in &UDP_SOCKET_BUFFER_CANDIDATES {
        if socket.set_send_buffer_size(size).is_ok() {
            break;
        }
    }
    socket.bind(&socket2::SockAddr::from(addr))?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

/// Builds the default Quickmote [`quinn::TransportConfig`].
///
/// Uses [`TransportTimeouts::default`] (5-second keep-alive interval with a 120-second maximum
/// idle timeout). See [`build_transport_config_with_timeouts`] to customize timeouts.
#[must_use]
pub fn build_transport_config() -> quinn::TransportConfig {
    build_transport_config_with_timeouts(TransportTimeouts::default())
}

/// Builds a Quickmote [`quinn::TransportConfig`] with explicit keep-alive and idle timeouts.
///
/// Enables unreliable QUIC datagrams (RFC 9221) with 4 MiB receive and 2 MiB send buffers, pins
/// the QUIC MTU to [`TAILSCALE_SAFE_QUIC_MTU`] with PMTU discovery disabled for Tailscale
/// WireGuard compatibility, selects BBR congestion control for smooth pacing over Wi-Fi jitter,
/// and applies the supplied [`TransportTimeouts`].
#[must_use]
pub fn build_transport_config_with_timeouts(timeouts: TransportTimeouts) -> quinn::TransportConfig {
    build_transport_config_for_profile(NetworkProfile::Lan, timeouts)
}

/// Builds a profile-tuned Quickmote [`quinn::TransportConfig`] for the given [`NetworkProfile`]
/// and [`TransportTimeouts`].
///
/// Always pins QUIC MTU to [`TAILSCALE_SAFE_QUIC_MTU`] with PMTU discovery disabled and enables
/// BBR congestion control, while scaling the BBR initial congestion window and outbound datagram
/// send buffer conservatively on Wi-Fi, WAN, and DERP relay paths to prevent burst queue bloat.
#[must_use]
pub fn build_transport_config_for_profile(
    profile: NetworkProfile,
    timeouts: TransportTimeouts,
) -> quinn::TransportConfig {
    let (initial_window, send_buf_bytes) = match profile {
        NetworkProfile::Lan => (BBR_INITIAL_WINDOW_BYTES, DATAGRAM_SEND_BUFFER_BYTES),
        NetworkProfile::Wifi => (WIFI_BBR_INITIAL_WINDOW_BYTES, DATAGRAM_SEND_BUFFER_BYTES),
        NetworkProfile::Wan => (WAN_BBR_INITIAL_WINDOW_BYTES, DATAGRAM_SEND_BUFFER_BYTES),
        NetworkProfile::DerpRelay => (
            DERP_BBR_INITIAL_WINDOW_BYTES,
            DERP_DATAGRAM_SEND_BUFFER_BYTES,
        ),
    };

    let mut config = quinn::TransportConfig::default();
    config.datagram_receive_buffer_size(Some(DATAGRAM_RECEIVE_BUFFER_BYTES));
    config.datagram_send_buffer_size(send_buf_bytes);
    config.initial_mtu(TAILSCALE_SAFE_QUIC_MTU);
    config.mtu_discovery_config(None);
    let mut bbr = quinn::congestion::BbrConfig::default();
    bbr.initial_window(initial_window);
    config.congestion_controller_factory(Arc::new(bbr));
    config.keep_alive_interval(timeouts.keep_alive_interval);
    match timeouts.max_idle_timeout {
        Some(duration) => {
            if let Ok(timeout) = quinn::IdleTimeout::try_from(duration) {
                config.max_idle_timeout(Some(timeout));
            }
        }
        None => {
            config.max_idle_timeout(None);
        }
    }
    config
}

/// Encodes and writes a single length-prefixed [`ControlMessage`] onto a Quinn [`quinn::SendStream`].
///
/// # Errors
///
/// Returns [`TransportError::Protocol`] if the message cannot be wire-encoded, or
/// [`TransportError::ControlStream`] if writing to the QUIC stream fails.
pub async fn write_control_message(
    send: &mut quinn::SendStream,
    msg: &ControlMessage,
) -> Result<(), TransportError> {
    let encoded = encode_control_message(msg)?;
    send.write_all(&encoded).await.map_err(|err| {
        TransportError::ControlStream(format!("failed to write control frame: {err}"))
    })
}

/// Encodes and writes a single length-prefixed [`ControlMessage`] onto a Quinn [`quinn::SendStream`]
/// only when `msg` is permitted under the negotiated [`ProtocolVersion`].
///
/// Prevents v1.1+ endpoints from accidentally emitting v1.1-only control frames to v1.0 peers.
///
/// # Errors
///
/// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] if
/// `version < msg.min_version()` or if wire encoding fails, or [`TransportError::ControlStream`]
/// if writing to the QUIC stream fails.
pub async fn write_control_message_for_version(
    send: &mut quinn::SendStream,
    msg: &ControlMessage,
    version: ProtocolVersion,
) -> Result<(), TransportError> {
    let encoded = encode_control_message_for_version(msg, version)?;
    send.write_all(&encoded).await.map_err(|err| {
        TransportError::ControlStream(format!("failed to write control frame: {err}"))
    })
}

/// Reads and decodes a single length-prefixed [`ControlMessage`] from a Quinn [`quinn::RecvStream`].
///
/// Validates the 4-byte big-endian payload length prefix before allocating, rejecting zero-length
/// payloads and payloads exceeding [`MAX_CONTROL_MESSAGE_BYTES`].
///
/// # Errors
///
/// Returns [`TransportError::SessionEnded`] when the peer cleanly closes the stream at a frame
/// boundary, [`TransportError::Protocol`] when the length prefix or payload violates wire bounds,
/// or [`TransportError::ControlStream`] on stream reset or truncation.
pub async fn read_control_message(
    recv: &mut quinn::RecvStream,
) -> Result<ControlMessage, TransportError> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(|err| map_read_exact_error(err, true))?;

    let payload_len = u32::from_be_bytes(len_buf) as usize;
    validate_payload_len(payload_len)?;

    let mut payload = vec![0u8; payload_len];
    recv.read_exact(&mut payload)
        .await
        .map_err(|err| map_read_exact_error(err, false))?;

    decode_control_payload(&payload).map_err(TransportError::from)
}

/// Cancel-safe buffered reader for length-prefixed [`ControlMessage`] frames over a QUIC
/// [`quinn::RecvStream`], safe to poll inside `tokio::select!`.
pub(crate) struct ControlStreamReader {
    recv: quinn::RecvStream,
    buf: Vec<u8>,
}

impl ControlStreamReader {
    pub(crate) const fn new(recv: quinn::RecvStream) -> Self {
        Self {
            recv,
            buf: Vec::new(),
        }
    }

    pub(crate) async fn read_message_for_version(
        &mut self,
        version: ProtocolVersion,
    ) -> Result<ControlMessage, TransportError> {
        loop {
            if self.buf.len() >= 4 {
                let payload_len =
                    u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                        as usize;
                validate_payload_len(payload_len)?;

                let frame_len = 4 + payload_len;
                if self.buf.len() >= frame_len {
                    let msg = decode_control_payload_for_version(&self.buf[4..frame_len], version)?;
                    self.buf.drain(..frame_len);
                    return Ok(msg);
                }
            }

            let mut chunk = [0u8; 4096];
            match self.recv.read(&mut chunk).await {
                Ok(Some(0)) => {}
                Ok(Some(n)) => self.buf.extend_from_slice(&chunk[..n]),
                Ok(None) => {
                    if self.buf.is_empty() {
                        return Err(TransportError::SessionEnded(
                            "control stream closed by peer".to_string(),
                        ));
                    }
                    return Err(TransportError::ControlStream(format!(
                        "control stream closed mid-frame with {} trailing byte(s)",
                        self.buf.len()
                    )));
                }
                Err(err) => return Err(map_read_error(err)),
            }
        }
    }
}

const fn validate_payload_len(payload_len: usize) -> Result<(), TransportError> {
    if payload_len == 0 {
        return Err(TransportError::Protocol(ProtocolError::EmptyPayload));
    }
    if payload_len > MAX_CONTROL_MESSAGE_BYTES {
        return Err(TransportError::Protocol(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_CONTROL_MESSAGE_BYTES,
        }));
    }
    Ok(())
}

fn map_read_exact_error(err: quinn::ReadExactError, at_frame_boundary: bool) -> TransportError {
    match err {
        quinn::ReadExactError::FinishedEarly(0) if at_frame_boundary => {
            TransportError::SessionEnded("control stream closed by peer".to_string())
        }
        quinn::ReadExactError::FinishedEarly(read_bytes) => TransportError::ControlStream(format!(
            "control stream closed unexpectedly after {read_bytes} byte(s)"
        )),
        quinn::ReadExactError::ReadError(read_err) => map_read_error(read_err),
    }
}

fn map_read_error(err: quinn::ReadError) -> TransportError {
    match err {
        quinn::ReadError::ConnectionLost(quinn::ConnectionError::ApplicationClosed(close)) => {
            let reason = String::from_utf8_lossy(&close.reason);
            if reason.is_empty() {
                TransportError::SessionEnded("connection closed by peer".to_string())
            } else {
                TransportError::SessionEnded(reason.into_owned())
            }
        }
        quinn::ReadError::ConnectionLost(quinn::ConnectionError::LocallyClosed) => {
            TransportError::SessionEnded("connection closed locally".to_string())
        }
        other => TransportError::ControlStream(format!("failed to read control stream: {other}")),
    }
}
