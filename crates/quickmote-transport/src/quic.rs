//! Quinn transport configuration and async length-prefixed control stream framing helpers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quickmote_protocol::{
    decode_control_payload, encode_control_message, ControlMessage, ProtocolError,
    MAX_CONTROL_MESSAGE_BYTES,
};

use crate::error::TransportError;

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

const DATAGRAM_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const UDP_SOCKET_BUFFER_CANDIDATES: [usize; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024];
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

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
/// Enables unreliable QUIC datagrams (RFC 9221) with 4 MiB send and receive buffers, pins the
/// QUIC MTU to [`TAILSCALE_SAFE_QUIC_MTU`] with PMTU discovery disabled for Tailscale WireGuard
/// compatibility, selects BBR congestion control for smooth pacing over Wi-Fi jitter, and sets a
/// 5-second keep-alive interval with a 30-second maximum idle timeout.
#[must_use]
pub fn build_transport_config() -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    config.datagram_receive_buffer_size(Some(DATAGRAM_BUFFER_BYTES));
    config.datagram_send_buffer_size(DATAGRAM_BUFFER_BYTES);
    config.initial_mtu(TAILSCALE_SAFE_QUIC_MTU);
    config.mtu_discovery_config(None);
    config.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    config.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
    if let Ok(timeout) = quinn::IdleTimeout::try_from(MAX_IDLE_TIMEOUT) {
        config.max_idle_timeout(Some(timeout));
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

    pub(crate) async fn read_message(&mut self) -> Result<ControlMessage, TransportError> {
        loop {
            if self.buf.len() >= 4 {
                let payload_len =
                    u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                        as usize;
                validate_payload_len(payload_len)?;

                let frame_len = 4 + payload_len;
                if self.buf.len() >= frame_len {
                    let msg = decode_control_payload(&self.buf[4..frame_len])?;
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
