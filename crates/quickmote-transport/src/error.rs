//! Transport, address-policy, TLS, QUIC, and session lifecycle error definitions.

use std::fmt;
use std::net::SocketAddr;

use quickmote_protocol::{NegotiationError, ProtocolError, ProtocolVersion};

use crate::tailscale::NetworkPolicy;

/// Errors returned by Quickmote transport validation, TLS setup, QUIC I/O, and session handling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Target or bind socket address violated the active [`NetworkPolicy`].
    DisallowedAddress {
        /// Socket address that was rejected.
        addr: SocketAddr,
        /// Active network policy that rejected the address.
        policy: NetworkPolicy,
        /// Human-readable explanation of why the address is not allowed.
        reason: String,
    },
    /// TLS certificate generation, verification, or configuration failed.
    Tls(String),
    /// Certificate SHA-256 fingerprint string could not be parsed.
    InvalidFingerprint(String),
    /// Establishing an outbound QUIC connection failed.
    QuicConnect(String),
    /// Accepting or maintaining a QUIC connection failed.
    QuicConnection(String),
    /// Reliable `SessionControl` stream I/O or protocol state error.
    ControlStream(String),
    /// Remote input control was not negotiated for this session.
    InputDisabled,
    /// Reliable `InputEvents` stream I/O or protocol state error.
    InputStream(String),
    /// Bidirectional text clipboard synchronization was not negotiated for this session.
    ClipboardDisabled,
    /// Reliable `Clipboard` stream I/O or protocol state error.
    ClipboardStream(String),
    /// Host rejected the session with an explicit access-denied reason.
    AccessDenied(String),
    /// Sending or receiving an unreliable QUIC datagram failed.
    Datagram(String),
    /// Wire protocol framing, parsing, fragmentation, or reassembly failed.
    Protocol(ProtocolError),
    /// Remote peer rejected the handshake due to an incompatible protocol version range.
    VersionMismatch {
        /// `true` when the client must update; `false` when the host must update.
        client_needs_update: bool,
        /// Minimum protocol version required by the rejecting peer.
        required_min: ProtocolVersion,
        /// Maximum protocol version advertised by the incompatible peer.
        peer_max: ProtocolVersion,
        /// Human-readable explanation suitable for display to the user.
        message: String,
    },
    /// Host-side protocol version or codec negotiation failed.
    Negotiation(NegotiationError),
    /// Session ended cleanly or because the peer closed the control stream/endpoint.
    SessionEnded(String),
    /// Underlying socket or OS I/O error.
    Io(String),
}

impl TransportError {
    /// Returns `true` when this error indicates the underlying QUIC connection or session is
    /// permanently closed/lost rather than a transient per-packet datagram or framing rejection.
    #[must_use]
    pub const fn is_connection_lost(&self) -> bool {
        matches!(
            self,
            Self::QuicConnect(_)
                | Self::QuicConnection(_)
                | Self::ControlStream(_)
                | Self::SessionEnded(_)
        )
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisallowedAddress {
                addr,
                policy,
                reason,
            } => write!(
                f,
                "socket address {addr} is disallowed by network policy `{policy}`: {reason}"
            ),
            Self::Tls(msg) => write!(f, "TLS error: {msg}"),
            Self::InvalidFingerprint(msg) => write!(f, "invalid certificate fingerprint: {msg}"),
            Self::QuicConnect(msg) => write!(f, "QUIC connect failed: {msg}"),
            Self::QuicConnection(msg) => write!(f, "QUIC connection error: {msg}"),
            Self::ControlStream(msg) => write!(f, "control stream error: {msg}"),
            Self::InputDisabled => {
                write!(
                    f,
                    "remote input control was not negotiated for this session"
                )
            }
            Self::InputStream(msg) => write!(f, "input stream error: {msg}"),
            Self::ClipboardDisabled => {
                write!(
                    f,
                    "clipboard synchronization was not negotiated for this session"
                )
            }
            Self::ClipboardStream(msg) => write!(f, "clipboard stream error: {msg}"),
            Self::AccessDenied(reason) => write!(f, "access denied: {reason}"),
            Self::Datagram(msg) => write!(f, "QUIC datagram error: {msg}"),
            Self::Protocol(err) => write!(f, "protocol error: {err}"),
            Self::VersionMismatch { message, .. } => write!(f, "{message}"),
            Self::Negotiation(err) => write!(f, "session negotiation failed: {err}"),
            Self::SessionEnded(reason) => write!(f, "session ended: {reason}"),
            Self::Io(msg) => write!(f, "transport I/O error: {msg}"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(err) => Some(err),
            Self::Negotiation(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ProtocolError> for TransportError {
    fn from(err: ProtocolError) -> Self {
        Self::Protocol(err)
    }
}

impl From<NegotiationError> for TransportError {
    fn from(err: NegotiationError) -> Self {
        Self::Negotiation(err)
    }
}

impl From<std::io::Error> for TransportError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
