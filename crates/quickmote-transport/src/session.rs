//! Host and client QUIC video streaming sessions over unreliable video datagrams and reliable
//! `SessionControl` streams.

use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use quickmote_media::{EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    classify_datagram_channel_for_version, decode_audio_datagram, encode_audio_datagram,
    encode_window_pointer_datagram, fragment_encoded_packet, fragment_encoded_packet_with_fec,
    fragment_window_packet, fragment_window_packet_with_fec, negotiate_session,
    parse_video_datagram, parse_window_video_datagram, AudioDatagram, ControlMessage,
    DatagramChannel, DropReason, FeatureFlags, FrameReassembler, FrameReassemblerConfig,
    KeyframeRequestReason, NackRequest, NegotiatedSession, NegotiationError, NegotiationOffer,
    ProtocolError, ProtocolVersion, ReassembledFrame, StreamPreamble, TlvField, TrafficClass,
    WindowFrameMeta, WindowPointerDatagram, FLAG_FEC_PARITY, MAX_NACK_FRAGMENTS,
};
use tokio::sync::Semaphore;

use rustls::pki_types::CertificateDer;

use crate::clipboard::{
    accept_clipboard_stream, open_clipboard_stream, ClipboardChannel, ClipboardChannelAcceptor,
};
use crate::error::TransportError;
use crate::impairment::{DatagramDecision, ImpairedDatagramShaper};
use crate::input::{ClientInputSender, HostInputReceiver};
use crate::multiplex::{accept_prefixed_uni_stream, open_prefixed_uni_stream};
use crate::pacing::{nack_grace_us, VideoPacer};
use crate::quic::{
    bind_tuned_udp_socket, build_transport_config_with_timeouts, read_control_message,
    write_control_message, write_control_message_for_version, ControlStreamReader,
    TransportTimeouts, DEFAULT_KEEP_ALIVE_INTERVAL, TAILSCALE_SAFE_DATAGRAM_BYTES,
};
use crate::tailscale::{is_tailscale_ip, validate_socket_addr, NetworkPolicy};
use crate::tls::{
    build_client_crypto_config_with_identity, build_server_crypto_config_with_client_auth,
    CertificateFingerprint, ClientAuthPolicy, EphemeralIdentity, TrustPolicy,
};

const QUICKMOTE_SERVER_NAME: &str = "quickmote.local";
// Short idle gaps between interactions can delay the next input by several frames.
// Quinn only needs to probe when ordinary traffic is not keeping the path active.
const INTERACTIVE_KEEP_ALIVE_INTERVAL: Duration = Duration::from_millis(50);
const REJECTION_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);
const COOPERATIVE_YIELD_FRAGMENTS: usize = 64;
const WAN_PACING_RTT_THRESHOLD: Duration = Duration::from_millis(40);
const WAN_PACING_BURST_FRAGMENTS: usize = 64;
const WAN_PACING_INTERVAL: Duration = Duration::from_millis(1);
const SEND_BUFFER_LOW_WATER_BYTES: usize = 256 * 1024;
const NACK_RETRANSMIT_BURST_FRAGMENTS: usize = 6;
const NACK_RETRANSMIT_CONGESTED_CAP: usize = 4;
const NACK_RETRANSMIT_BURST_INTERVAL: Duration = Duration::from_millis(1);
const MAX_CONCURRENT_NACK_RETRANSMIT_TASKS: usize = 4;
const KEYFRAME_FEC_REINFORCE_RTT_THRESHOLD_MS: u128 = 15;
const RTT_REASSEMBLY_JITTER_MARGIN_US: u64 = 40_000;
const RTT_REASSEMBLY_AGE_CAP_US: u64 = 300_000;
const LEGACY_DESKTOP_WINDOW_ID: u32 = 0;
const APPS_ENVELOPE_WIRE_VERSION: u16 = 1;

/// Default maximum number of `(window_id, frame_seq)` frames retained in [`RetransmitCache`].
pub const DEFAULT_RETRANSMIT_CACHE_CAPACITY: usize = 64;

/// Returns the outbound datagram burst size before inserting a brief 1 ms pacing pause on high-RTT
/// WAN/DERP paths (`rtt >= 40 ms`), or `None` on `< 40 ms` LAN/Direct links.
/// The separate loss and send-buffer policies apply on either path.
#[must_use]
pub const fn wan_pacing_burst_fragments(rtt: Duration) -> Option<usize> {
    if rtt.as_micros() >= WAN_PACING_RTT_THRESHOLD.as_micros() {
        Some(WAN_PACING_BURST_FRAGMENTS)
    } else {
        None
    }
}

/// Returns `true` when the WAN or local send-buffer policy calls for a brief 1 ms
/// pacing pause after transmitting `sent_fragments` of a frame, based on both observed QUIC `rtt`
/// and Quinn's remaining `datagram_send_buffer_space` bytes.
///
/// - On `< 40 ms` Direct/LAN links with healthy send-buffer headroom (`>= 256 KiB`), returns
///   `false`. A separate pacing schedule handles recent burst loss.
/// - On `>= 40 ms` high-RTT WAN/DERP links, or whenever send-buffer headroom drops below
///   `256 KiB`, returns `true` every 64 fragments.
#[must_use]
pub const fn should_pace_video_burst(
    rtt: Duration,
    datagram_send_buffer_space: usize,
    sent_fragments: usize,
) -> bool {
    if sent_fragments == 0 {
        return false;
    }
    if let Some(burst) = wan_pacing_burst_fragments(rtt) {
        sent_fragments.is_multiple_of(burst)
    } else {
        datagram_send_buffer_space < SEND_BUFFER_LOW_WATER_BYTES
            && sent_fragments.is_multiple_of(WAN_PACING_BURST_FRAGMENTS)
    }
}

/// Returns `true` when [`HostVideoSession::send_video_packet_paced`] should reinforce an IDR
/// keyframe by transmitting a second pass of its XOR FEC parity datagrams.
///
/// - Returns `true` for keyframes on Wi-Fi, elevated-RTT (`rtt >= 15 ms`), or lossy
///   (`lost_packets > 0`) links so a multi-packet burst drop hitting a parity datagram does not
///   defeat XOR recovery.
/// - Returns `false` for delta frames and for clean `< 15 ms` LAN links with zero observed packet
///   loss, avoiding unnecessary overhead on lossless LAN paths.
#[must_use]
pub const fn should_reinforce_keyframe_fec(
    is_keyframe: bool,
    rtt: Duration,
    lost_packets: u64,
) -> bool {
    is_keyframe && (rtt.as_millis() >= KEYFRAME_FEC_REINFORCE_RTT_THRESHOLD_MS || lost_packets > 0)
}

/// Snapshot of live QUIC path and congestion metrics for host adaptive bitrate control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostTransportStats {
    /// Current smoothed QUIC round-trip time estimate.
    pub rtt: Duration,
    /// Current QUIC congestion window in bytes (`cwnd`).
    pub cwnd_bytes: u64,
    /// Cumulative QUIC packets transmitted on this connection.
    pub sent_packets: u64,
    /// Cumulative QUIC packets declared lost on this connection.
    pub lost_packets: u64,
    /// Cumulative QUIC congestion events recorded on this connection.
    pub congestion_events: u64,
    /// Current free space remaining in Quinn's outbound datagram queue in bytes.
    pub datagram_send_buffer_space: usize,
}

/// Computes the effective in-flight frame reassembly timeout in microseconds by scaling
/// `base_age_us` upward when observed QUIC `rtt` is high (e.g., over WAN Tailscale links).
#[must_use]
pub fn effective_reassembly_age_us(base_age_us: u64, rtt: Duration) -> u64 {
    let rtt_us = u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX);
    let rtt_budget = rtt_us
        .saturating_mul(2)
        .saturating_add(RTT_REASSEMBLY_JITTER_MARGIN_US)
        .min(RTT_REASSEMBLY_AGE_CAP_US);
    base_age_us.max(rtt_budget)
}

/// Client display and frame-rate preferences advertised in [`ControlMessage::Hello`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClientStreamPreferences {
    /// Preferred video stream width in pixels (`0` if unspecified).
    pub preferred_width: u32,
    /// Preferred video stream height in pixels (`0` if unspecified).
    pub preferred_height: u32,
    /// Preferred video frame rate in frames per second (`0` if unspecified).
    pub preferred_fps: u32,
}

/// Active host video stream parameters advertised in `ControlMessage::Welcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStreamParams {
    /// Active encoded video width in pixels.
    pub width: u32,
    /// Active encoded video height in pixels.
    pub height: u32,
    /// Active target frame rate in frames per second.
    pub fps: u32,
    /// Active host encoder backend kind.
    pub encoder_backend: EncoderBackendKind,
    /// Whether the active host encoder backend is hardware-accelerated.
    pub hardware_accelerated: bool,
}

/// Configuration for binding and serving a [`QuicVideoServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStreamConfig {
    /// Host protocol version range, feature bitmask, codec list, and application version.
    pub offer: NegotiationOffer,
    /// Video stream dimensions, frame rate, and encoder metadata sent on handshake acceptance.
    pub video: VideoStreamParams,
    /// Address policy enforced on the server bind socket address.
    pub network_policy: NetworkPolicy,
}

/// Configuration for connecting a [`ClientVideoSession`] to a Quickmote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConnectConfig {
    /// Client protocol version range, feature bitmask, codec list, and application version.
    pub offer: NegotiationOffer,
    /// Preferred video stream width in pixels.
    pub preferred_width: u32,
    /// Preferred video stream height in pixels.
    pub preferred_height: u32,
    /// Preferred video frame rate in frames per second.
    pub preferred_fps: u32,
    /// Address policy enforced on the target host socket address.
    pub network_policy: NetworkPolicy,
    /// TLS certificate trust policy enforced during the QUIC handshake.
    pub trust_policy: TrustPolicy,
    /// Reassembler bounds for incoming video datagrams.
    pub reassembler: FrameReassemblerConfig,
}

/// Result returned by a host pairing callback when approving a [`ControlMessage::PairRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicPairApproval {
    /// Stable host device identifier returned to the client.
    pub host_device_id: String,
    /// Human-readable host name returned to the client.
    pub host_name: String,
    /// Permission bitmask granted to the newly paired client.
    pub permissions_bits: u32,
}

/// Outcome of an incoming connection handled by [`QuicVideoServer::accept_session_or_pair`].
#[derive(Debug)]
pub enum IncomingPeerConnection {
    /// Normal authorized streaming session ready for video, input, and clipboard traffic.
    Session(HostVideoSession),
    /// One-step mutual-TLS pairing completed and persisted; host should stay listening.
    Paired {
        /// Cryptographically verified SHA-256 certificate fingerprint of the newly paired client.
        peer_fingerprint: CertificateFingerprint,
        /// Human-readable name advertised by the client.
        client_name: String,
    },
}

/// Outcome of an incoming connection handled by
/// [`QuicVideoServer::accept_session_or_pair_with_stream_resolver`], carrying host-prepared
/// session state resolved after authorization and before `Welcome` negotiation.
#[derive(Debug)]
pub enum IncomingPeerConnectionWithState<T> {
    /// Normal authorized streaming session paired with its post-auth resolved capture/encoder state.
    Session {
        /// Negotiated QUIC video session whose `Welcome` reflects the actual capture/encoder params.
        session: HostVideoSession,
        /// Host-defined session state created by the stream resolver.
        state: T,
    },
    /// One-step mutual-TLS pairing completed and persisted; host should stay listening.
    Paired {
        /// Cryptographically verified SHA-256 certificate fingerprint of the newly paired client.
        peer_fingerprint: CertificateFingerprint,
        /// Human-readable name advertised by the client.
        client_name: String,
    },
}

/// Result returned to the client by [`pair_over_quic`] after redeeming a single-use code with a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicPairResult {
    /// Stable device identifier of the paired host.
    pub host_device_id: String,
    /// Human-readable name of the paired host.
    pub host_name: String,
    /// Cryptographically verified SHA-256 TLS certificate fingerprint of the paired host.
    pub host_fingerprint: CertificateFingerprint,
    /// Permission bitmask granted by the host.
    pub permissions_bits: u32,
}

/// Control events processed by [`HostVideoSession::handle_control_once`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostControlEvent {
    /// Client sent a `Ping` and the host automatically replied with a matching `Pong`.
    PingReplied {
        /// Probe identifier echoed back to the client.
        probe_id: u64,
    },
    /// Client requested an immediate IDR keyframe from the host encoder.
    KeyframeRequested {
        /// Reason the client requested a fresh keyframe.
        reason: KeyframeRequestReason,
        /// Last frame sequence successfully reassembled/decoded before recovery, if any.
        last_good_sequence: Option<u64>,
    },
    /// Client requested selective retransmission of missing data fragments for an in-flight frame.
    NackRequested {
        /// Monotonic frame sequence number requested by the client.
        frame_seq: u64,
        /// Zero-based missing data fragment indices requested by the client.
        missing_fragments: Vec<u16>,
        /// Number of requested fragments found in the host retransmit cache and re-sent.
        retransmitted: usize,
    },
    /// Client requested graceful session termination.
    SessionEnded {
        /// Human-readable termination reason.
        reason: String,
    },
    /// Any other control message received from the client.
    Other(ControlMessage),
}

impl HostControlEvent {
    /// Returns the cancellation reason when this event represents an explicit client
    /// [`ControlMessage::SessionCancel`] (distinct from [`Self::SessionEnded`]).
    #[must_use]
    pub fn session_cancel_reason(&self) -> Option<&str> {
        match self {
            Self::Other(ControlMessage::SessionCancel { reason }) => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// Events yielded by [`ClientVideoSession::recv_next_frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRecvEvent {
    /// A complete video Access Unit reassembled from one or more QUIC video datagrams.
    Frame {
        /// Reassembled frame payload, flags, and end-to-end timestamps.
        frame: ReassembledFrame,
        /// Number of QUIC datagrams received while waiting for this frame.
        datagrams_received: usize,
        /// Total wire datagram bytes received while waiting for this frame.
        bytes_received: usize,
        /// Any frames dropped by the reassembler while waiting for this frame.
        dropped: Vec<(u64, DropReason)>,
        /// `true` when the client sent an automatic `KeyframeRequest` while waiting for this frame.
        keyframe_requested: bool,
    },
    /// The remote host ended the session cleanly or closed the QUIC connection.
    Ended {
        /// Human-readable termination reason.
        reason: String,
    },
}

/// QUIC host listener accepting Quickmote client video sessions.
pub struct QuicVideoServer {
    endpoint: quinn::Endpoint,
    fingerprint: CertificateFingerprint,
    config: HostStreamConfig,
}

impl fmt::Debug for QuicVideoServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicVideoServer")
            .field("local_addr", &self.endpoint.local_addr().ok())
            .field("fingerprint", &self.fingerprint)
            .field("network_policy", &self.config.network_policy)
            .finish_non_exhaustive()
    }
}

impl QuicVideoServer {
    /// Binds a Quickmote QUIC server endpoint on `addr` after enforcing `config.network_policy`.
    ///
    /// Must be called from within a Tokio runtime context.
    ///
    /// Binds a new QUIC server endpoint on `addr` using [`TransportTimeouts::default`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `addr` violates `config.network_policy`,
    /// [`TransportError::Tls`] if ephemeral identity or TLS configuration fails, or
    /// [`TransportError::Io`] if the UDP socket cannot be bound.
    pub fn bind(addr: SocketAddr, config: HostStreamConfig) -> Result<Self, TransportError> {
        Self::bind_with_timeouts(addr, config, TransportTimeouts::default())
    }

    /// Binds a new QUIC server endpoint on `addr` with explicit [`TransportTimeouts`] using a fresh
    /// ephemeral TLS identity and [`ClientAuthPolicy::Disabled`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `addr` violates `config.network_policy`,
    /// [`TransportError::Tls`] if ephemeral identity or TLS configuration fails, or
    /// [`TransportError::Io`] if the UDP socket cannot be bound.
    pub fn bind_with_timeouts(
        addr: SocketAddr,
        config: HostStreamConfig,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let identity = EphemeralIdentity::generate(QUICKMOTE_SERVER_NAME)?;
        Self::bind_with_identity(addr, config, timeouts, identity, ClientAuthPolicy::Disabled)
    }

    /// Binds a new QUIC server endpoint on `addr` using a caller-supplied TLS `identity` (for
    /// example loaded from persistent storage via [`EphemeralIdentity::from_der`]) and enforcing
    /// `client_auth` during the TLS 1.3 handshake.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `addr` violates `config.network_policy`,
    /// [`TransportError::Tls`] if TLS configuration fails, or [`TransportError::Io`] if the UDP
    /// socket cannot be bound.
    pub fn bind_with_identity(
        addr: SocketAddr,
        config: HostStreamConfig,
        timeouts: TransportTimeouts,
        identity: EphemeralIdentity,
        client_auth: ClientAuthPolicy,
    ) -> Result<Self, TransportError> {
        validate_socket_addr(addr, config.network_policy)?;

        let fingerprint = identity.fingerprint();
        let server_crypto = build_server_crypto_config_with_client_auth(&identity, client_auth)?;
        let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(server_crypto));
        server_config.transport_config(Arc::new(build_transport_config_with_timeouts(timeouts)));

        let udp_socket = bind_tuned_udp_socket(addr)?;
        let endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server_config),
            udp_socket,
            Arc::new(quinn::TokioRuntime),
        )?;

        Ok(Self {
            endpoint,
            fingerprint,
            config,
        })
    }

    /// Returns the actual local socket address bound by this server endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Io`] if the underlying socket address cannot be queried.
    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        self.endpoint.local_addr().map_err(TransportError::from)
    }

    /// Returns the SHA-256 fingerprint of this server's ephemeral TLS certificate.
    #[must_use]
    pub const fn fingerprint(&self) -> CertificateFingerprint {
        self.fingerprint
    }

    /// Accepts the next incoming QUIC connection, performs the `Hello`/`Welcome` protocol
    /// negotiation handshake over the `SessionControl` stream, and returns a live
    /// [`HostVideoSession`].
    ///
    /// When version ranges do not overlap, the server transmits a [`ControlMessage::VersionMismatch`]
    /// frame before closing the handshake and returning [`TransportError::Negotiation`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] if the server endpoint is closed,
    /// [`TransportError::QuicConnection`] or [`TransportError::ControlStream`] on transport
    /// failures, or [`TransportError::Negotiation`] if handshake negotiation fails.
    pub async fn accept_session(&self) -> Result<HostVideoSession, TransportError> {
        self.accept_session_with_authorizer(|_peer_fp, _offer| {
            Ok(FeatureFlags::from_bits(u32::MAX))
        })
        .await
    }

    /// Accepts the next incoming QUIC connection and runs `authorizer` against the peer's
    /// optional mutual-TLS leaf certificate fingerprint and [`NegotiationOffer`] before completing
    /// `Hello`/`Welcome` negotiation.
    ///
    /// Returning `Ok(allowed_features)` intersects `allowed_features` with the host's configured
    /// [`FeatureFlags`] so unauthorized capabilities (such as [`FeatureFlags::INPUT_CONTROL`] or
    /// [`FeatureFlags::CLIPBOARD_TEXT`]) are stripped cleanly before sending `Welcome`. Returning
    /// `Err(reason)` transmits [`ControlMessage::AccessDenied`] to the client, closes the
    /// handshake, and returns [`TransportError::AccessDenied`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::AccessDenied`] when `authorizer` rejects the peer,
    /// [`TransportError::SessionEnded`] if the server endpoint is closed,
    /// [`TransportError::QuicConnection`] or [`TransportError::ControlStream`] on transport
    /// failures, or [`TransportError::Negotiation`] if handshake negotiation fails.
    pub async fn accept_session_with_authorizer<F>(
        &self,
        authorizer: F,
    ) -> Result<HostVideoSession, TransportError>
    where
        F: FnOnce(
            Option<CertificateFingerprint>,
            &NegotiationOffer,
        ) -> Result<FeatureFlags, String>,
    {
        match self
            .accept_session_or_pair(authorizer, |_fp, _remote, _code, _name| {
                Err("in-band pairing is disabled on this host".to_string())
            })
            .await?
        {
            IncomingPeerConnection::Session(session) => Ok(session),
            IncomingPeerConnection::Paired { .. } => Err(TransportError::ControlStream(
                "unexpected pairing outcome when pairing is disabled".to_string(),
            )),
        }
    }

    /// Accepts the next incoming QUIC connection, handling either a normal authorized `Hello`
    /// session or a one-step mutual-TLS [`ControlMessage::PairRequest`] redeeming a single-use
    /// pairing code on the same host port.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::AccessDenied`] when authorization or pairing is rejected,
    /// [`TransportError::SessionEnded`] if the server endpoint is closed,
    /// [`TransportError::QuicConnection`] or [`TransportError::ControlStream`] on transport
    /// failures, or [`TransportError::Negotiation`] if handshake negotiation fails.
    pub async fn accept_session_or_pair<FAuth, FPair>(
        &self,
        authorizer: FAuth,
        pair_handler: FPair,
    ) -> Result<IncomingPeerConnection, TransportError>
    where
        FAuth: FnOnce(
            Option<CertificateFingerprint>,
            &NegotiationOffer,
        ) -> Result<FeatureFlags, String>,
        FPair: FnOnce(
            Option<CertificateFingerprint>,
            SocketAddr,
            &str,
            &str,
        ) -> Result<QuicPairApproval, String>,
    {
        let offer = self.config.offer.clone();
        let video = self.config.video.clone();
        match self
            .accept_session_or_pair_with_stream_resolver(
                authorizer,
                pair_handler,
                |_peer_fp, _client_offer, _client_prefs| async move { Ok((offer, video, ())) },
            )
            .await?
        {
            IncomingPeerConnectionWithState::Session { session, .. } => {
                Ok(IncomingPeerConnection::Session(session))
            }
            IncomingPeerConnectionWithState::Paired {
                peer_fingerprint,
                client_name,
            } => Ok(IncomingPeerConnection::Paired {
                peer_fingerprint,
                client_name,
            }),
        }
    }

    /// Accepts the next incoming QUIC connection, running `authorizer` first and then invoking
    /// `stream_resolver` to start capture/encoding and resolve the **actual** host
    /// [`NegotiationOffer`] and [`VideoStreamParams`] before completing `Hello`/`Welcome`
    /// negotiation.
    ///
    /// This prevents lazy `--serve` hosts from advertising pre-capture guessed dimensions,
    /// codecs, or software encoder fallbacks in `Welcome` while keeping idle GPU usage at zero
    /// until an authorized client connects.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::AccessDenied`] when authorization or pairing is rejected,
    /// [`TransportError::SessionEnded`] if the server endpoint is closed or `stream_resolver`
    /// fails, [`TransportError::QuicConnection`] or [`TransportError::ControlStream`] on
    /// transport failures, or [`TransportError::Negotiation`] if handshake negotiation fails.
    pub async fn accept_session_or_pair_with_stream_resolver<FAuth, FPair, FResolve, Fut, T>(
        &self,
        authorizer: FAuth,
        pair_handler: FPair,
        stream_resolver: FResolve,
    ) -> Result<IncomingPeerConnectionWithState<T>, TransportError>
    where
        FAuth: FnOnce(
            Option<CertificateFingerprint>,
            &NegotiationOffer,
        ) -> Result<FeatureFlags, String>,
        FPair: FnOnce(
            Option<CertificateFingerprint>,
            SocketAddr,
            &str,
            &str,
        ) -> Result<QuicPairApproval, String>,
        FResolve: FnOnce(
            Option<CertificateFingerprint>,
            &NegotiationOffer,
            ClientStreamPreferences,
        ) -> Fut,
        Fut: std::future::Future<Output = Result<(NegotiationOffer, VideoStreamParams, T), String>>,
    {
        let incoming =
            self.endpoint.accept().await.ok_or_else(|| {
                TransportError::SessionEnded("server endpoint closed".to_string())
            })?;

        let connection = incoming
            .await
            .map_err(|err| TransportError::QuicConnection(err.to_string()))?;

        let (mut control_send, mut control_recv) = connection
            .accept_bi()
            .await
            .map_err(|err| TransportError::ControlStream(err.to_string()))?;

        apply_control_stream_priority(&control_send)?;

        let peer_fp = extract_peer_fingerprint(&connection);
        let peer_remote_addr = connection.remote_address();
        let first_msg = read_control_message(&mut control_recv).await?;
        let (client_offer, client_prefs) = match first_msg {
            ControlMessage::Hello {
                offer,
                preferred_width,
                preferred_height,
                preferred_fps,
            } => (
                offer,
                ClientStreamPreferences {
                    preferred_width,
                    preferred_height,
                    preferred_fps,
                },
            ),
            ControlMessage::PairRequest { code, client_name } => {
                match pair_handler(peer_fp, peer_remote_addr, &code, &client_name) {
                    Ok(approval) => {
                        let Some(verified_fp) = peer_fp else {
                            let reason = "client did not present a mutual-TLS device certificate"
                                .to_string();
                            let _ = write_control_message(
                                &mut control_send,
                                &ControlMessage::PairResponse {
                                    accepted: false,
                                    host_device_id: String::new(),
                                    host_name: String::new(),
                                    permissions_bits: 0,
                                    reason: reason.clone(),
                                },
                            )
                            .await;
                            let _ = control_send.finish();
                            let _ =
                                tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed())
                                    .await;
                            return Err(TransportError::AccessDenied(reason));
                        };
                        let _ = write_control_message(
                            &mut control_send,
                            &ControlMessage::PairResponse {
                                accepted: true,
                                host_device_id: approval.host_device_id,
                                host_name: approval.host_name,
                                permissions_bits: approval.permissions_bits,
                                reason: "paired".to_string(),
                            },
                        )
                        .await;
                        let _ = control_send.finish();
                        let _ = tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed())
                            .await;
                        return Ok(IncomingPeerConnectionWithState::Paired {
                            peer_fingerprint: verified_fp,
                            client_name,
                        });
                    }
                    Err(reason) => {
                        let _ = write_control_message(
                            &mut control_send,
                            &ControlMessage::PairResponse {
                                accepted: false,
                                host_device_id: String::new(),
                                host_name: String::new(),
                                permissions_bits: 0,
                                reason: reason.clone(),
                            },
                        )
                        .await;
                        let _ = control_send.finish();
                        let _ = tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed())
                            .await;
                        return Err(TransportError::AccessDenied(reason));
                    }
                }
            }
            other => {
                let err_msg = format!(
                    "expected Hello or PairRequest as first control message, got {other:?}"
                );
                let _ = write_control_message(
                    &mut control_send,
                    &ControlMessage::SessionEnd {
                        reason: err_msg.clone(),
                    },
                )
                .await;
                let _ = control_send.finish();
                let _ = tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed()).await;
                return Err(TransportError::ControlStream(err_msg));
            }
        };

        let allowed_features = match authorizer(peer_fp, &client_offer) {
            Ok(features) => features,
            Err(reason) => {
                let _ = write_control_message(
                    &mut control_send,
                    &ControlMessage::AccessDenied {
                        reason: reason.clone(),
                    },
                )
                .await;
                let _ = control_send.finish();
                let _ = tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed()).await;
                return Err(TransportError::AccessDenied(reason));
            }
        };

        let (resolved_host_offer, resolved_video, resolved_state) =
            match stream_resolver(peer_fp, &client_offer, client_prefs).await {
                Ok(resolved) => resolved,
                Err(reason) => {
                    let _ = write_control_message(
                        &mut control_send,
                        &ControlMessage::SessionEnd {
                            reason: reason.clone(),
                        },
                    )
                    .await;
                    let _ = control_send.finish();
                    let _ =
                        tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed()).await;
                    return Err(TransportError::SessionEnded(reason));
                }
            };

        let mut effective_host_offer = resolved_host_offer;
        effective_host_offer.features =
            effective_host_offer.features.intersection(allowed_features);

        let negotiated = match negotiate_session(&client_offer, &effective_host_offer) {
            Ok(negotiated) => negotiated,
            Err(err) => {
                let rejection_msg = match &err {
                    NegotiationError::ClientNeedsUpdate {
                        client_max,
                        host_min,
                    } => ControlMessage::VersionMismatch {
                        client_needs_update: true,
                        required_min: *host_min,
                        peer_max: *client_max,
                        message: err.to_string(),
                    },
                    NegotiationError::HostNeedsUpdate {
                        client_min,
                        host_max,
                    } => ControlMessage::VersionMismatch {
                        client_needs_update: false,
                        required_min: *client_min,
                        peer_max: *host_max,
                        message: err.to_string(),
                    },
                    NegotiationError::InvalidRange { .. }
                    | NegotiationError::NoCommonCodec { .. } => ControlMessage::SessionEnd {
                        reason: err.to_string(),
                    },
                };

                let _ = write_control_message(&mut control_send, &rejection_msg).await;
                let _ = control_send.finish();
                let _ = tokio::time::timeout(REJECTION_FLUSH_TIMEOUT, connection.closed()).await;
                return Err(TransportError::Negotiation(err));
            }
        };

        let welcome = ControlMessage::Welcome {
            negotiated: negotiated.clone(),
            width: resolved_video.width,
            height: resolved_video.height,
            fps: resolved_video.fps,
            encoder_backend: resolved_video.encoder_backend,
            hardware_accelerated: resolved_video.hardware_accelerated,
        };
        write_control_message(&mut control_send, &welcome).await?;

        let shared = Arc::new(HostControlShared::new());
        let control = HostControlSession {
            connection: connection.clone(),
            control_send,
            control_reader: ControlStreamReader::new(control_recv),
            negotiated_version: negotiated.version,
            shared: Arc::clone(&shared),
        };

        Ok(IncomingPeerConnectionWithState::Session {
            session: HostVideoSession {
                connection,
                control: Some(control),
                negotiated,
                started_at: Instant::now(),
                input_receiver_taken: false,
                video_pacer: Mutex::new(VideoPacer::new(resolved_video.fps)),
                shared,
            },
            state: resolved_state,
        })
    }

    /// Accepts the next raw incoming QUIC connection handle without blocking on the TLS or
    /// control-stream handshake, allowing callers to pair `endpoint.accept()` with
    /// [`crate::ConcurrencyGate`] and spawn handshakes concurrently.
    pub async fn accept_incoming(&self) -> Option<quinn::Incoming> {
        self.endpoint.accept().await
    }

    /// Closes the server endpoint immediately.
    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"server closed");
    }
}

type RetransmitKey = (u32, u64);
type CachedFragments = Vec<Arc<Bytes>>;

/// Bounded ring buffer of recently transmitted non-FEC data fragment datagrams keyed by
/// `(window_id, frame_seq)` for zero-copy selective NACK retransmission.
///
/// Legacy v1.0 desktop frames use `window_id = 0`, while negotiated v1.1+ multi-window streams
/// use their assigned `window_id`. Each cached fragment is stored as [`Arc<Bytes>`] so lookups
/// under a `Mutex` only clone reference-counted pointers without copying payload bytes.
#[derive(Debug)]
pub struct RetransmitCache {
    capacity: usize,
    frames: VecDeque<(RetransmitKey, CachedFragments)>,
}

impl Default for RetransmitCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RetransmitCache {
    /// Creates a new [`RetransmitCache`] with [`DEFAULT_RETRANSMIT_CACHE_CAPACITY`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RETRANSMIT_CACHE_CAPACITY)
    }

    /// Creates a new [`RetransmitCache`] retaining at most `capacity` `(window_id, frame_seq)`
    /// entries.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            frames: VecDeque::with_capacity(capacity),
        }
    }

    /// Returns the maximum number of `(window_id, frame_seq)` entries retained by this cache.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the number of cached `(window_id, frame_seq)` frame entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` when no frame entries are currently cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Inserts non-FEC data fragment datagrams for `(window_id, frame_seq)` by cloning only
    /// [`Arc<Bytes>`] handles (zero payload byte copies).
    pub fn insert_frame(&mut self, window_id: u32, frame_seq: u64, fragments: &[Arc<Bytes>]) {
        if self.capacity == 0 {
            return;
        }
        let data_fragments: Vec<Arc<Bytes>> = fragments
            .iter()
            .filter(|frag| !is_fec_parity_datagram(frag.as_ref()))
            .map(Arc::clone)
            .collect();
        if data_fragments.is_empty() {
            return;
        }
        let key = (window_id, frame_seq);
        if let Some(existing) = self.frames.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = data_fragments;
            return;
        }
        while self.frames.len() >= self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back((key, data_fragments));
    }

    /// Returns deduplicated cached fragments for `(window_id, frame_seq)` matching
    /// `missing_fragments`, cloning only [`Arc<Bytes>`] handles.
    #[must_use]
    pub fn get_fragments(
        &self,
        window_id: u32,
        frame_seq: u64,
        missing_fragments: &[u16],
    ) -> Vec<Arc<Bytes>> {
        let key = (window_id, frame_seq);
        let Some((_, data_fragments)) = self.frames.iter().rev().find(|(k, _)| *k == key) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::with_capacity(missing_fragments.len());
        missing_fragments
            .iter()
            .filter(|&&frag_idx| seen.insert(frag_idx))
            .filter_map(|&frag_idx| data_fragments.get(usize::from(frag_idx)).map(Arc::clone))
            .collect()
    }
}

struct HostControlShared {
    retransmit_cache: Mutex<RetransmitCache>,
    nack_retransmit_enabled: AtomicBool,
    nack_events: AtomicU64,
    nack_task_permits: Arc<Semaphore>,
}

impl HostControlShared {
    fn new() -> Self {
        Self {
            retransmit_cache: Mutex::new(RetransmitCache::new()),
            nack_retransmit_enabled: AtomicBool::new(true),
            nack_events: AtomicU64::new(0),
            nack_task_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_NACK_RETRANSMIT_TASKS)),
        }
    }
}

/// Dedicated host-side `SessionControl` handler split out of [`HostVideoSession`].
///
/// Running [`HostControlSession::handle_control_once`] on an independent Tokio task allows
/// selective NACK retransmissions, `Ping`/`Pong`, and `KeyframeRequest` events to be serviced
/// immediately without waiting behind paced video datagram transmission.
pub struct HostControlSession {
    connection: quinn::Connection,
    control_send: quinn::SendStream,
    control_reader: ControlStreamReader,
    negotiated_version: ProtocolVersion,
    shared: Arc<HostControlShared>,
}

impl fmt::Debug for HostControlSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostControlSession")
            .field("remote_addr", &self.connection.remote_address())
            .field("negotiated_version", &self.negotiated_version)
            .finish_non_exhaustive()
    }
}

impl HostControlSession {
    /// Returns the negotiated [`ProtocolVersion`] enforced on this control session.
    #[must_use]
    pub const fn negotiated_version(&self) -> ProtocolVersion {
        self.negotiated_version
    }

    /// Returns a shared reference to the underlying Quinn [`quinn::Connection`].
    #[must_use]
    pub const fn connection(&self) -> &quinn::Connection {
        &self.connection
    }

    /// Reads the next [`ControlMessage`] from the client over the reliable `SessionControl` stream.
    ///
    /// Enforces [`Self::negotiated_version`] so v1.1-only messages are rejected on v1.0 sessions.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`], [`TransportError::Protocol`], or
    /// [`TransportError::ControlStream`] if reading fails.
    pub async fn recv_control_message(&mut self) -> Result<ControlMessage, TransportError> {
        self.control_reader
            .read_message_for_version(self.negotiated_version)
            .await
    }

    /// Sends a [`ControlMessage`] to the client over the reliable `SessionControl` stream.
    ///
    /// Enforces [`Self::negotiated_version`] so v1.1-only messages are never emitted to v1.0 peers.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on encoding,
    /// version-guard, or stream write failure.
    pub async fn send_control_message(
        &mut self,
        msg: &ControlMessage,
    ) -> Result<(), TransportError> {
        write_control_message_for_version(&mut self.control_send, msg, self.negotiated_version)
            .await
    }

    /// Sends a v1.1+ [`ControlMessage::AppsEnvelope`] carrying `tlvs` over the reliable
    /// `SessionControl` stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated_version()` does not support Seamless Apps (`< 1.1`), or any framing/stream
    /// write error.
    pub async fn send_apps_envelope(&mut self, tlvs: Vec<TlvField>) -> Result<(), TransportError> {
        require_apps_version(self.negotiated_version, "apps_envelope")?;
        self.send_control_message(&ControlMessage::AppsEnvelope {
            version: APPS_ENVELOPE_WIRE_VERSION,
            tlvs,
        })
        .await
    }

    /// Reads and handles one control message from the client.
    ///
    /// Automatically replies to [`ControlMessage::Ping`] with a matching [`ControlMessage::Pong`],
    /// selectively retransmits cached data fragments for [`ControlMessage::Nack`] and
    /// [`ControlMessage::WindowNack`] without ever sleeping inline on the control task, and
    /// surfaces keyframe requests, session termination, or v1.1+ extension messages as
    /// [`HostControlEvent`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError`] if reading from or replying on the control stream fails.
    pub async fn handle_control_once(&mut self) -> Result<HostControlEvent, TransportError> {
        match self.recv_control_message().await? {
            ControlMessage::Ping {
                probe_id,
                sent_at_us,
            } => {
                self.send_control_message(&ControlMessage::Pong {
                    probe_id,
                    echoed_sent_at_us: sent_at_us,
                })
                .await?;
                Ok(HostControlEvent::PingReplied { probe_id })
            }
            ControlMessage::KeyframeRequest {
                reason,
                last_good_sequence,
            } => Ok(HostControlEvent::KeyframeRequested {
                reason,
                last_good_sequence,
            }),
            ControlMessage::Nack {
                frame_seq,
                missing_fragments,
            } => {
                let retransmitted = self.dispatch_cached_nack(
                    LEGACY_DESKTOP_WINDOW_ID,
                    frame_seq,
                    &missing_fragments,
                );
                Ok(HostControlEvent::NackRequested {
                    frame_seq,
                    missing_fragments,
                    retransmitted,
                })
            }
            ControlMessage::WindowNack {
                window_id,
                frame_seq,
                missing_fragments,
            } => {
                require_apps_version(self.negotiated_version, "window_nack")?;
                let _ = self.dispatch_cached_nack(window_id, frame_seq, &missing_fragments);
                Ok(HostControlEvent::Other(ControlMessage::WindowNack {
                    window_id,
                    frame_seq,
                    missing_fragments,
                }))
            }
            ControlMessage::SessionEnd { reason } => Ok(HostControlEvent::SessionEnded { reason }),
            other => Ok(HostControlEvent::Other(other)),
        }
    }

    fn dispatch_cached_nack(
        &self,
        window_id: u32,
        frame_seq: u64,
        missing_fragments: &[u16],
    ) -> usize {
        self.shared.nack_events.fetch_add(1, Ordering::Relaxed);
        let to_resend = if self.shared.nack_retransmit_enabled.load(Ordering::Relaxed) {
            self.shared
                .retransmit_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_fragments(window_id, frame_seq, missing_fragments)
        } else {
            Vec::new()
        };
        dispatch_nack_retransmit(&self.connection, &self.shared.nack_task_permits, to_resend)
    }

    /// Sends a graceful [`ControlMessage::SessionEnd`] notice and finishes the outbound control
    /// stream without immediately tearing down in-flight video datagrams.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// termination frame fails.
    pub async fn send_session_end(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.send_control_message(&ControlMessage::SessionEnd {
            reason: reason.into(),
        })
        .await?;
        let _ = self.control_send.finish();
        Ok(())
    }

    /// Sends a [`ControlMessage::AccessDenied`] notice and finishes the outbound control stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// rejection frame fails.
    pub async fn send_access_denied(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.send_control_message(&ControlMessage::AccessDenied {
            reason: reason.into(),
        })
        .await?;
        let _ = self.control_send.finish();
        Ok(())
    }

    /// Pushes a live [`ControlMessage::PermissionUpdate`] over the reliable control stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// control frame fails.
    pub async fn send_permission_update(
        &mut self,
        permissions_bits: u32,
    ) -> Result<(), TransportError> {
        self.send_control_message(&ControlMessage::PermissionUpdate { permissions_bits })
            .await
    }
}

/// Active host-side QUIC session streaming fragmented video datagrams to a single connected client.
pub struct HostVideoSession {
    connection: quinn::Connection,
    control: Option<HostControlSession>,
    negotiated: NegotiatedSession,
    started_at: Instant,
    input_receiver_taken: bool,
    video_pacer: Mutex<VideoPacer>,
    shared: Arc<HostControlShared>,
}

impl fmt::Debug for HostVideoSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostVideoSession")
            .field("remote_addr", &self.connection.remote_address())
            .field("negotiated", &self.negotiated)
            .finish_non_exhaustive()
    }
}

impl HostVideoSession {
    /// Enables or disables automatic selective NACK fragment retransmission on this host session.
    ///
    /// Enabled by default (`true`) for all live sessions; impaired-loss benchmarks can disable it
    /// to measure unrecovered packet-loss keyframe fallback behavior in isolation.
    pub fn set_nack_retransmit_enabled(&mut self, enabled: bool) {
        self.shared
            .nack_retransmit_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Takes exclusive ownership of the host-side [`HostControlSession`] so `SessionControl`
    /// messages (including selective NACK retransmissions and `KeyframeRequest`s) can be serviced
    /// concurrently on a dedicated Tokio task without waiting behind video datagram pacing.
    ///
    /// Returns `None` if the control session was already taken.
    pub fn take_control_session(&mut self) -> Option<HostControlSession> {
        self.control.take()
    }

    /// Returns the negotiated protocol version, active feature mask, and video codec.
    #[must_use]
    pub const fn negotiated(&self) -> &NegotiatedSession {
        &self.negotiated
    }

    /// Returns `true` when [`FeatureFlags::INPUT_CONTROL`] was negotiated for this session.
    #[must_use]
    pub const fn input_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::INPUT_CONTROL)
    }

    /// Returns `true` when [`FeatureFlags::CLIENT_CURSOR`] was negotiated (host hides cursor from
    /// video so client renders a 0 ms local cursor).
    #[must_use]
    pub const fn client_cursor_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::CLIENT_CURSOR)
    }

    /// Returns `true` when [`FeatureFlags::CLIPBOARD_TEXT`] was negotiated for this session.
    #[must_use]
    pub const fn clipboard_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::CLIPBOARD_TEXT)
    }

    /// Returns `true` when [`FeatureFlags::VIDEO_FEC`] was negotiated for this session.
    #[must_use]
    pub const fn fec_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::VIDEO_FEC)
    }

    /// Returns `true` when [`FeatureFlags::APP_AUDIO`] was negotiated for this session.
    #[must_use]
    pub const fn app_audio_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::APP_AUDIO)
    }

    /// Returns a lightweight, cloneable [`HostAudioSender`] for transmitting v1.1+ channel-5
    /// [`AudioDatagram`] packets concurrently with video streaming without locking
    /// [`HostVideoSession`].
    #[must_use]
    pub fn audio_sender(&self) -> HostAudioSender {
        HostAudioSender {
            connection: self.connection.clone(),
            version: self.negotiated.version,
        }
    }

    /// Accepts the client-initiated bidirectional QUIC clipboard stream configured at
    /// [`TrafficClass::Clipboard`] stream priority (`10`).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::ClipboardDisabled`] if [`FeatureFlags::CLIPBOARD_TEXT`] was not
    /// negotiated, [`TransportError::SessionEnded`] if the peer closed the connection cleanly, or
    /// [`TransportError::ClipboardStream`] if stream setup fails.
    pub async fn accept_clipboard_channel(&self) -> Result<ClipboardChannel, TransportError> {
        if !self.clipboard_enabled() {
            return Err(TransportError::ClipboardDisabled);
        }
        accept_clipboard_stream(&self.connection).await
    }

    /// Returns a cloneable [`ClipboardChannelAcceptor`] so a background task can accept the
    /// client's bidirectional clipboard stream concurrently with video streaming.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::ClipboardDisabled`] if [`FeatureFlags::CLIPBOARD_TEXT`] was not
    /// negotiated for this session.
    pub fn clipboard_acceptor(&self) -> Result<ClipboardChannelAcceptor, TransportError> {
        if !self.clipboard_enabled() {
            return Err(TransportError::ClipboardDisabled);
        }
        Ok(ClipboardChannelAcceptor::new(self.connection.clone()))
    }

    /// Takes exclusive ownership of the host-side [`HostInputReceiver`] for this session.
    ///
    /// Taking the receiver allows remote input handling to run concurrently with video streaming
    /// and `SessionControl` message processing on a separate Tokio task.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if [`FeatureFlags::INPUT_CONTROL`] was not
    /// negotiated, or [`TransportError::InputStream`] if the input receiver was already taken.
    pub fn take_input_receiver(&mut self) -> Result<HostInputReceiver, TransportError> {
        if !self.input_enabled() {
            return Err(TransportError::InputDisabled);
        }
        if self.input_receiver_taken {
            return Err(TransportError::InputStream(
                "host input receiver was already taken".to_string(),
            ));
        }
        self.input_receiver_taken = true;
        Ok(HostInputReceiver::new(self.connection.clone(), true))
    }

    /// Returns the SHA-256 fingerprint of the client's mutual-TLS leaf certificate, if one was
    /// presented during the TLS 1.3 handshake.
    #[must_use]
    pub fn peer_fingerprint(&self) -> Option<CertificateFingerprint> {
        extract_peer_fingerprint(&self.connection)
    }

    /// Returns a shared reference to the underlying Quinn [`quinn::Connection`].
    #[must_use]
    pub const fn connection(&self) -> &quinn::Connection {
        &self.connection
    }

    /// Reads the next raw unreliable QUIC datagram from the connected client.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] on clean close or [`TransportError::QuicConnection`]
    /// on unexpected connection failure.
    pub async fn recv_datagram(&self) -> Result<Bytes, TransportError> {
        self.connection
            .read_datagram()
            .await
            .map_err(map_connection_error)
    }

    /// Opens a negotiated v1.1+ prefixed unidirectional QUIC stream with priority derived from
    /// `preamble`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when the
    /// negotiated protocol version does not support Seamless Apps (`< 1.1`), or any QUIC stream
    /// error.
    pub async fn open_prefixed_uni_stream(
        &self,
        preamble: StreamPreamble,
    ) -> Result<quinn::SendStream, TransportError> {
        require_apps_version(self.negotiated.version, "prefixed_uni_stream")?;
        open_prefixed_uni_stream(&self.connection, preamble).await
    }

    /// Accepts a negotiated v1.1+ peer-initiated prefixed unidirectional QUIC stream and decodes
    /// its 4-byte [`StreamPreamble`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when the
    /// negotiated protocol version does not support Seamless Apps (`< 1.1`), or any stream/framing
    /// error.
    pub async fn accept_prefixed_uni_stream(
        &self,
    ) -> Result<(StreamPreamble, quinn::RecvStream), TransportError> {
        require_apps_version(self.negotiated.version, "prefixed_uni_stream")?;
        accept_prefixed_uni_stream(&self.connection).await
    }

    /// Returns the remote peer's socket address.
    #[must_use]
    pub fn remote_addr(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Returns Quinn's current smoothed round-trip time estimate for this connection.
    #[must_use]
    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    /// Returns a snapshot of live QUIC path, packet-loss, congestion-window, and send-buffer
    /// metrics for adaptive bitrate control.
    #[must_use]
    pub fn transport_stats(&self) -> HostTransportStats {
        let stats = self.connection.stats();
        HostTransportStats {
            rtt: stats.path.rtt,
            cwnd_bytes: stats.path.cwnd,
            sent_packets: stats.path.sent_packets,
            lost_packets: stats.path.lost_packets,
            congestion_events: stats.path.congestion_events,
            datagram_send_buffer_space: self.connection.datagram_send_buffer_space(),
        }
    }

    /// Accepts the next client-initiated unidirectional QUIC bulk file-transfer stream on this
    /// connection.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] when the client closes the connection cleanly, or
    /// [`TransportError::QuicConnection`] on unexpected transport errors.
    pub async fn accept_bulk_transfer_stream(&self) -> Result<quinn::RecvStream, TransportError> {
        self.connection
            .accept_uni()
            .await
            .map_err(map_connection_error)
    }

    /// Returns the maximum QUIC datagram payload size currently permitted by the peer, or `0` if
    /// datagrams are unavailable.
    #[must_use]
    pub fn max_datagram_size(&self) -> usize {
        self.connection.max_datagram_size().unwrap_or(0)
    }

    /// Fragments `packet` to fit within the connection's active QUIC datagram MTU (clamped to
    /// [`TAILSCALE_SAFE_DATAGRAM_BYTES`]) and transmits each fragment as an unreliable QUIC
    /// datagram.
    ///
    /// Returns the number of datagram fragments transmitted.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Datagram`] if QUIC datagrams are disabled or sending fails, or
    /// [`TransportError::Protocol`] if the packet cannot be fragmented.
    pub fn send_video_packet(&self, packet: &EncodedPacket) -> Result<usize, TransportError> {
        let fragments = fragments_to_arc_bytes(self.fragment_video_packet(packet)?);
        self.cache_retransmit_fragments(LEGACY_DESKTOP_WINDOW_ID, packet.sequence, &fragments);
        let count = fragments.len();
        for fragment in fragments {
            self.connection
                .send_datagram((*fragment).clone())
                .map_err(map_send_datagram_error)?;
        }
        Ok(count)
    }

    /// Fragments a v1.1+ per-window `packet` using `meta` onto channel `3`
    /// ([`quickmote_protocol::WINDOW_VIDEO_DATAGRAM_CHANNEL`]), caches its non-FEC data fragments
    /// in [`RetransmitCache`] under `(meta.window_id, packet.sequence)`, and transmits each
    /// fragment as an unreliable QUIC datagram.
    ///
    /// Returns the number of datagram fragments transmitted.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`),
    /// [`TransportError::Datagram`] if QUIC datagrams are disabled or sending fails, or
    /// [`TransportError::Protocol`] if the window metadata or packet fails fragmentation.
    pub fn send_window_video_packet(
        &mut self,
        meta: WindowFrameMeta,
        packet: &EncodedPacket,
    ) -> Result<usize, TransportError> {
        require_apps_version(self.negotiated.version, "window_video")?;
        let fragments = fragments_to_arc_bytes(self.fragment_window_video_packet(&meta, packet)?);
        self.cache_retransmit_fragments(meta.window_id, packet.sequence, &fragments);
        let count = fragments.len();
        for fragment in fragments {
            self.connection
                .send_datagram((*fragment).clone())
                .map_err(map_send_datagram_error)?;
        }
        Ok(count)
    }

    /// Encodes and transmits a v1.1+ channel-5 [`AudioDatagram`] as an unreliable QUIC datagram.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`),
    /// [`TransportError::Protocol`] if `datagram` fails validation/encoding, or
    /// [`TransportError::Datagram`] / [`TransportError::SessionEnded`] if sending fails.
    pub fn send_audio_datagram(&self, datagram: &AudioDatagram) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "audio_datagram")?;
        let encoded = encode_audio_datagram(datagram)?;
        self.connection
            .send_datagram(encoded.into())
            .map_err(map_send_datagram_error)
    }

    /// Sends a v1.1+ [`ControlMessage::AppsEnvelope`] carrying `tlvs` over the reliable
    /// `SessionControl` stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any control-stream
    /// write error.
    pub async fn send_apps_envelope(&mut self, tlvs: Vec<TlvField>) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "apps_envelope")?;
        self.control_mut()?.send_apps_envelope(tlvs).await
    }

    /// Fragments `packet` to fit within the connection's active QUIC datagram MTU (clamped to
    /// [`TAILSCALE_SAFE_DATAGRAM_BYTES`]) and transmits fragments over unreliable QUIC datagrams.
    ///
    /// Uses Quinn's backpressure-aware `send_datagram_wait` and BBR pacer. On large frames,
    /// yields at least every 64 fragments so control and input tasks can run.
    ///
    /// Spaces opening bursts on paths with at least 4 ms RTT, then probes larger bursts.
    /// After QUIC reports clustered loss, leaves room for repairs even when the local send
    /// queue is empty. Clean paths gradually return to native pacing.
    ///
    /// When [`FeatureFlags::VIDEO_FEC`] is active and [`should_reinforce_keyframe_fec`] returns
    /// `true` (keyframes over `>= 15 ms` RTT or lossy paths), appends a second pass of only the
    /// `FLAG_FEC_PARITY` datagrams after the frame's fragments for wire-compatible burst-loss
    /// resilience.
    ///
    /// Returns the number of datagram fragments transmitted.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::QuicConnection`] / [`TransportError::SessionEnded`] if the QUIC
    /// connection was lost, [`TransportError::Datagram`] if datagrams are unavailable or a single
    /// datagram exceeds MTU, or [`TransportError::Protocol`] if the packet cannot be fragmented.
    pub async fn send_video_packet_paced(
        &self,
        packet: &EncodedPacket,
    ) -> Result<usize, TransportError> {
        let fragments = fragments_to_arc_bytes(self.fragment_video_packet(packet)?);
        self.cache_retransmit_fragments(LEGACY_DESKTOP_WINDOW_ID, packet.sequence, &fragments);
        let stats = self.transport_stats();
        let parity_reinforcements: Vec<Arc<Bytes>> = if self.fec_enabled()
            && should_reinforce_keyframe_fec(packet.is_keyframe, stats.rtt, stats.lost_packets)
        {
            fragments
                .iter()
                .filter(|frag| is_fec_parity_datagram(frag.as_ref()))
                .map(Arc::clone)
                .collect()
        } else {
            Vec::new()
        };
        let total_count = fragments.len() + parity_reinforcements.len();
        let rtt = stats.rtt;
        let nack_count = self.shared.nack_events.load(Ordering::Relaxed);
        let schedule = self
            .video_pacer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_frame(
                Instant::now(),
                stats.lost_packets,
                nack_count,
                total_count,
                rtt,
            );
        for (idx, fragment) in fragments
            .into_iter()
            .chain(parity_reinforcements)
            .enumerate()
        {
            self.connection
                .send_datagram_wait((*fragment).clone())
                .await
                .map_err(map_send_datagram_error)?;
            let sent = idx + 1;
            if sent == total_count {
                break;
            }
            let deadline = schedule.as_ref().and_then(|plan| plan.deadline_after(sent));
            if let Some(deadline) = deadline.filter(|&when| when > Instant::now()) {
                tokio::time::sleep_until(deadline.into()).await;
            } else if sent.is_multiple_of(WAN_PACING_BURST_FRAGMENTS)
                && should_pace_video_burst(rtt, self.connection.datagram_send_buffer_space(), sent)
            {
                tokio::time::sleep(WAN_PACING_INTERVAL).await;
            } else if sent.is_multiple_of(COOPERATIVE_YIELD_FRAGMENTS) {
                tokio::task::yield_now().await;
            }
        }
        Ok(total_count)
    }

    /// Fragments `packet` identically to [`Self::send_video_packet_paced`] (including XOR FEC
    /// parity datagrams when [`FeatureFlags::VIDEO_FEC`] was negotiated) and applies `shaper` to
    /// each fragment before sending.
    ///
    /// Fragments decided as [`DatagramDecision::Drop`] are discarded without transmission;
    /// fragments decided as [`DatagramDecision::Send`] wait for the returned pacing/delay duration
    /// (when non-zero) before calling [`quinn::Connection::send_datagram`].
    ///
    /// Returns the number of datagram fragments actually transmitted.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::QuicConnection`] / [`TransportError::SessionEnded`] if the QUIC
    /// connection was lost, [`TransportError::Datagram`] if datagrams are unavailable or sending
    /// fails, or [`TransportError::Protocol`] if the packet cannot be fragmented.
    pub async fn send_video_packet_impaired(
        &self,
        packet: &EncodedPacket,
        shaper: &mut ImpairedDatagramShaper,
    ) -> Result<usize, TransportError> {
        let fragments = fragments_to_arc_bytes(self.fragment_video_packet(packet)?);
        if self.shared.nack_retransmit_enabled.load(Ordering::Relaxed) {
            self.cache_retransmit_fragments(LEGACY_DESKTOP_WINDOW_ID, packet.sequence, &fragments);
        }
        let mut sent_count = 0usize;
        for (frag_idx, fragment) in fragments.into_iter().enumerate() {
            match shaper.decide(frag_idx, fragment.len(), self.elapsed_us()) {
                DatagramDecision::Drop => {}
                DatagramDecision::Send { wait } => {
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    self.connection
                        .send_datagram((*fragment).clone())
                        .map_err(map_send_datagram_error)?;
                    sent_count += 1;
                }
            }
        }
        Ok(sent_count)
    }

    /// Opens a host-initiated unidirectional QUIC stream for low-priority bulk file transfers and
    /// sets its Quinn stream priority to [`TrafficClass::FileTransfer`]'s priority (strictly lower
    /// than `SessionControl` and `InputEvents`).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] or [`TransportError::QuicConnection`] if opening
    /// the unidirectional stream fails, or [`TransportError::Io`] if setting stream priority
    /// fails.
    pub async fn open_bulk_transfer_stream(&self) -> Result<quinn::SendStream, TransportError> {
        let send = self
            .connection
            .open_uni()
            .await
            .map_err(map_connection_error)?;
        apply_bulk_stream_priority(&send)?;
        Ok(send)
    }

    fn cache_retransmit_fragments(&self, window_id: u32, frame_seq: u64, fragments: &[Arc<Bytes>]) {
        self.shared
            .retransmit_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_frame(window_id, frame_seq, fragments);
    }

    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn fragment_video_packet(
        &self,
        packet: &EncodedPacket,
    ) -> Result<Vec<Vec<u8>>, TransportError> {
        let max_datagram_bytes = self
            .connection
            .max_datagram_size()
            .ok_or_else(|| {
                TransportError::Datagram(
                    "QUIC datagrams are not enabled on this connection".to_string(),
                )
            })?
            .min(TAILSCALE_SAFE_DATAGRAM_BYTES);

        if self.fec_enabled() {
            fragment_encoded_packet_with_fec(packet, max_datagram_bytes)
                .map_err(TransportError::from)
        } else {
            fragment_encoded_packet(packet, max_datagram_bytes).map_err(TransportError::from)
        }
    }

    fn fragment_window_video_packet(
        &self,
        meta: &WindowFrameMeta,
        packet: &EncodedPacket,
    ) -> Result<Vec<Vec<u8>>, TransportError> {
        let max_datagram_bytes = self
            .connection
            .max_datagram_size()
            .ok_or_else(|| {
                TransportError::Datagram(
                    "QUIC datagrams are not enabled on this connection".to_string(),
                )
            })?
            .min(TAILSCALE_SAFE_DATAGRAM_BYTES);

        if self.fec_enabled() {
            fragment_window_packet_with_fec(meta, packet, max_datagram_bytes)
                .map_err(TransportError::from)
        } else {
            fragment_window_packet(meta, packet, max_datagram_bytes).map_err(TransportError::from)
        }
    }

    fn control_mut(&mut self) -> Result<&mut HostControlSession, TransportError> {
        self.control
            .as_mut()
            .ok_or_else(|| TransportError::SessionEnded("control session taken".to_string()))
    }

    /// Reads the next [`ControlMessage`] from the client over the reliable `SessionControl` stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`], [`TransportError::Protocol`], or
    /// [`TransportError::ControlStream`] if reading fails.
    pub async fn recv_control_message(&mut self) -> Result<ControlMessage, TransportError> {
        self.control_mut()?.recv_control_message().await
    }

    /// Sends a [`ControlMessage`] to the client over the reliable `SessionControl` stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on encoding or
    /// stream write failure.
    pub async fn send_control_message(
        &mut self,
        msg: &ControlMessage,
    ) -> Result<(), TransportError> {
        self.control_mut()?.send_control_message(msg).await
    }

    /// Reads and handles one control message from the client.
    ///
    /// Automatically replies to [`ControlMessage::Ping`] with a matching [`ControlMessage::Pong`],
    /// and surfaces keyframe requests, session termination, or other control messages as
    /// [`HostControlEvent`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError`] if reading from or replying on the control stream fails.
    pub async fn handle_control_once(&mut self) -> Result<HostControlEvent, TransportError> {
        self.control_mut()?.handle_control_once().await
    }

    /// Sends a graceful [`ControlMessage::SessionEnd`] notice and finishes the outbound control
    /// stream without immediately tearing down in-flight video datagrams.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// termination frame fails.
    pub async fn send_session_end(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.control_mut()?.send_session_end(reason).await
    }

    /// Sends a [`ControlMessage::AccessDenied`] notice and finishes the outbound control stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// rejection frame fails.
    pub async fn send_access_denied(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.control_mut()?.send_access_denied(reason).await
    }

    /// Pushes a live [`ControlMessage::PermissionUpdate`] over the reliable control stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] if writing the
    /// control frame fails.
    pub async fn send_permission_update(
        &mut self,
        permissions_bits: u32,
    ) -> Result<(), TransportError> {
        self.control_mut()?
            .send_permission_update(permissions_bits)
            .await
    }

    /// Closes the underlying QUIC connection immediately.
    pub fn close(self) {
        self.connection.close(0u32.into(), b"host closed");
    }
}

/// Lightweight, cloneable host-side sender for v1.1+ channel-5 [`AudioDatagram`] packets.
///
/// Returned by [`HostVideoSession::audio_sender`] so a dedicated audio thread or task can
/// transmit Opus packets concurrently with video datagrams without locking [`HostVideoSession`].
#[derive(Debug, Clone)]
pub struct HostAudioSender {
    connection: quinn::Connection,
    version: ProtocolVersion,
}

impl HostAudioSender {
    /// Encodes and transmits a v1.1+ channel-5 [`AudioDatagram`] as an unreliable QUIC datagram.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// the negotiated protocol version does not support Seamless Apps (`< 1.1`),
    /// [`TransportError::Protocol`] if `datagram` fails validation/encoding, or
    /// [`TransportError::Datagram`] / [`TransportError::SessionEnded`] if sending fails.
    pub fn send_audio_datagram(&self, datagram: &AudioDatagram) -> Result<(), TransportError> {
        require_apps_version(self.version, "audio_datagram")?;
        let encoded = encode_audio_datagram(datagram)?;
        self.connection
            .send_datagram(encoded.into())
            .map_err(map_send_datagram_error)
    }
}

/// Active client-side QUIC session receiving and reassembling video datagrams from a Quickmote host.
///
/// Clients offering input control to a Tailscale peer use a 50 ms idle probe in place of
/// the default 5 s keep-alive. Disabled and non-default keep-alives and the configured
/// disconnect timeout are preserved. The offer precedes host permission negotiation.
pub struct ClientVideoSession {
    endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    control_send: quinn::SendStream,
    control_reader: ControlStreamReader,
    negotiated: NegotiatedSession,
    video_params: VideoStreamParams,
    reassembler: FrameReassembler,
    base_max_frame_age_us: u64,
    ready_frames: VecDeque<ReassembledFrame>,
    pending_apps_envelopes: VecDeque<(u16, Vec<TlvField>)>,
    started_at: Instant,
    pending_end_reason: Option<String>,
    latest_permissions_bits: Option<u32>,
    input_sender_taken: bool,
    nack_requests_sent: u64,
    audio_tx: Option<tokio::sync::mpsc::Sender<AudioDatagram>>,
    initial_sync_retry_interval: Option<Duration>,
    // Absolute deadline survives each received delta while the consumer lacks an IDR.
    consumer_retry: Option<(tokio::time::Instant, Option<u64>)>,
}

impl fmt::Debug for ClientVideoSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientVideoSession")
            .field("remote_addr", &self.connection.remote_address())
            .field("negotiated", &self.negotiated)
            .field("video_params", &self.video_params)
            .finish_non_exhaustive()
    }
}

impl ClientVideoSession {
    /// Connects to a Quickmote QUIC host at `remote`, enforces `config.network_policy` and
    /// `config.trust_policy`, and completes the `Hello`/`Welcome` handshake.
    ///
    /// Must be called from within a Tokio runtime context.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `remote` violates `config.network_policy`,
    /// [`TransportError::Tls`] or [`TransportError::QuicConnect`] if QUIC/TLS connection fails,
    /// [`TransportError::VersionMismatch`] if the host rejects the offered protocol version range,
    /// or [`TransportError::ControlStream`] / [`TransportError::SessionEnded`] on handshake failure.
    pub async fn connect(
        remote: SocketAddr,
        config: ClientConnectConfig,
    ) -> Result<Self, TransportError> {
        Self::connect_with_timeouts(remote, config, TransportTimeouts::default()).await
    }

    /// Connects to a Quickmote QUIC host at `remote` with explicit [`TransportTimeouts`],
    /// enforces `config.network_policy` and `config.trust_policy`, and completes the
    /// `Hello`/`Welcome` handshake without presenting a client certificate.
    ///
    /// Must be called from within a Tokio runtime context.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `remote` violates `config.network_policy`,
    /// [`TransportError::Tls`] or [`TransportError::QuicConnect`] if QUIC/TLS connection fails,
    /// [`TransportError::AccessDenied`] if the host rejects the peer,
    /// [`TransportError::VersionMismatch`] if the host rejects the offered protocol version range,
    /// or [`TransportError::ControlStream`] / [`TransportError::SessionEnded`] on handshake failure.
    pub async fn connect_with_timeouts(
        remote: SocketAddr,
        config: ClientConnectConfig,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        Self::connect_with_identity(remote, config, timeouts, None).await
    }

    /// Connects to a Quickmote QUIC host at `remote` with explicit [`TransportTimeouts`] and an
    /// optional mutual-TLS `client_identity`, enforces `config.network_policy` and
    /// `config.trust_policy`, and completes the `Hello`/`Welcome` handshake.
    ///
    /// Must be called from within a Tokio runtime context.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::DisallowedAddress`] if `remote` violates `config.network_policy`,
    /// [`TransportError::Tls`] or [`TransportError::QuicConnect`] if QUIC/TLS connection fails,
    /// [`TransportError::AccessDenied`] if the host rejects the peer,
    /// [`TransportError::VersionMismatch`] if the host rejects the offered protocol version range,
    /// or [`TransportError::ControlStream`] / [`TransportError::SessionEnded`] on handshake failure.
    pub async fn connect_with_identity(
        remote: SocketAddr,
        config: ClientConnectConfig,
        timeouts: TransportTimeouts,
        client_identity: Option<&EphemeralIdentity>,
    ) -> Result<Self, TransportError> {
        validate_socket_addr(remote, config.network_policy)?;

        let timeouts = video_client_timeouts(remote.ip(), config.offer.features, timeouts);
        let client_crypto =
            build_client_crypto_config_with_identity(config.trust_policy, client_identity)?;
        let mut client_config = quinn::ClientConfig::new(Arc::new(client_crypto));
        client_config.transport_config(Arc::new(build_transport_config_with_timeouts(timeouts)));

        let bind_addr = client_bind_addr_for(remote);
        let udp_socket = bind_tuned_udp_socket(bind_addr)?;
        let mut endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            udp_socket,
            Arc::new(quinn::TokioRuntime),
        )?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote, QUICKMOTE_SERVER_NAME)
            .map_err(|err| TransportError::QuicConnect(err.to_string()))?;
        let connection = connecting
            .await
            .map_err(|err| TransportError::QuicConnect(err.to_string()))?;

        let (mut control_send, mut control_recv) = connection
            .open_bi()
            .await
            .map_err(|err| TransportError::ControlStream(err.to_string()))?;

        apply_control_stream_priority(&control_send)?;

        let hello = ControlMessage::Hello {
            offer: config.offer,
            preferred_width: config.preferred_width,
            preferred_height: config.preferred_height,
            preferred_fps: config.preferred_fps,
        };
        write_control_message(&mut control_send, &hello).await?;

        match read_control_message(&mut control_recv).await? {
            ControlMessage::Welcome {
                negotiated,
                width,
                height,
                fps,
                encoder_backend,
                hardware_accelerated,
            } => Ok(Self {
                endpoint,
                connection,
                control_send,
                control_reader: ControlStreamReader::new(control_recv),
                negotiated,
                video_params: VideoStreamParams {
                    width,
                    height,
                    fps,
                    encoder_backend,
                    hardware_accelerated,
                },
                reassembler: FrameReassembler::new(config.reassembler),
                base_max_frame_age_us: config.reassembler.max_frame_age_us,
                ready_frames: VecDeque::new(),
                pending_apps_envelopes: VecDeque::new(),
                started_at: Instant::now(),
                pending_end_reason: None,
                latest_permissions_bits: None,
                input_sender_taken: false,
                nack_requests_sent: 0,
                audio_tx: None,
                initial_sync_retry_interval: None,
                consumer_retry: None,
            }),
            ControlMessage::VersionMismatch {
                client_needs_update,
                required_min,
                peer_max,
                message,
            } => {
                connection.close(0u32.into(), b"version mismatch");
                endpoint.close(0u32.into(), b"version mismatch");
                Err(TransportError::VersionMismatch {
                    client_needs_update,
                    required_min,
                    peer_max,
                    message,
                })
            }
            ControlMessage::AccessDenied { reason } => {
                connection.close(0u32.into(), b"access denied");
                endpoint.close(0u32.into(), b"access denied");
                Err(TransportError::AccessDenied(reason))
            }
            ControlMessage::SessionEnd { reason } | ControlMessage::SessionCancel { reason } => {
                connection.close(0u32.into(), b"session rejected");
                endpoint.close(0u32.into(), b"session rejected");
                Err(TransportError::SessionEnded(reason))
            }
            other => {
                connection.close(0u32.into(), b"unexpected handshake reply");
                endpoint.close(0u32.into(), b"unexpected handshake reply");
                Err(TransportError::ControlStream(format!(
                    "expected Welcome or VersionMismatch after Hello, got {other:?}"
                )))
            }
        }
    }

    /// Returns the negotiated protocol version, active feature mask, and video codec.
    #[must_use]
    pub const fn negotiated(&self) -> &NegotiatedSession {
        &self.negotiated
    }

    /// Returns `true` when [`FeatureFlags::INPUT_CONTROL`] was negotiated for this session.
    #[must_use]
    pub const fn input_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::INPUT_CONTROL)
    }

    /// Returns `true` when [`FeatureFlags::CLIENT_CURSOR`] was negotiated (host hides cursor from
    /// video so client renders a 0 ms local cursor).
    #[must_use]
    pub const fn client_cursor_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::CLIENT_CURSOR)
    }

    /// Returns `true` when [`FeatureFlags::CLIPBOARD_TEXT`] was negotiated for this session.
    #[must_use]
    pub const fn clipboard_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::CLIPBOARD_TEXT)
    }

    /// Returns `true` when [`FeatureFlags::VIDEO_FEC`] was negotiated for this session.
    #[must_use]
    pub const fn fec_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::VIDEO_FEC)
    }

    /// Returns `true` when [`FeatureFlags::APP_AUDIO`] was negotiated for this session.
    #[must_use]
    pub const fn app_audio_enabled(&self) -> bool {
        self.negotiated
            .active_features
            .contains(FeatureFlags::APP_AUDIO)
    }

    /// Registers a bounded channel sender to receive decoded v1.1+ channel-5 [`AudioDatagram`]
    /// packets as they arrive inside [`Self::recv_next_frame`].
    pub fn set_audio_sender(&mut self, tx: tokio::sync::mpsc::Sender<AudioDatagram>) {
        self.audio_tx = Some(tx);
    }

    /// Clears any registered audio datagram sender, closing its channel receiver.
    pub fn clear_audio_sender(&mut self) {
        self.audio_tx = None;
    }

    /// Configures an optional periodic `KeyframeRequestReason::InitialSync` retry interval used
    /// inside [`Self::recv_next_frame`] while no video frame has been delivered yet.
    ///
    /// When `Some(interval)` is set (with a non-zero duration), if the first video frame has not
    /// arrived after `interval`, `recv_next_frame` periodically requests a fresh IDR keyframe
    /// without counting as packet loss so a lost initial IDR on a static host window recovers
    /// automatically.
    pub fn set_initial_sync_retry_interval(&mut self, interval: Option<Duration>) {
        self.initial_sync_retry_interval = interval.filter(|d| !d.is_zero());
    }

    /// Returns the cumulative number of selective retransmission [`ControlMessage::Nack`] requests
    /// sent by this client session.
    #[must_use]
    pub const fn nack_requests_sent(&self) -> u64 {
        self.nack_requests_sent
    }

    /// Returns the cumulative number of frames recovered via selective NACK retransmission by this
    /// client session's reassembler.
    #[must_use]
    pub const fn nack_recovered_frames(&self) -> u64 {
        self.reassembler.nack_recovered_frames()
    }

    /// Returns the cumulative number of frames recovered via XOR FEC parity by this client
    /// session's reassembler.
    #[must_use]
    pub const fn fec_recovered_frames(&self) -> u64 {
        self.reassembler.fec_recovered_frames()
    }

    /// Opens a dedicated bidirectional QUIC clipboard stream configured at
    /// [`TrafficClass::Clipboard`] stream priority (`10`).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::ClipboardDisabled`] if [`FeatureFlags::CLIPBOARD_TEXT`] was not
    /// negotiated, or [`TransportError::ClipboardStream`] if opening the stream fails.
    pub async fn open_clipboard_channel(&self) -> Result<ClipboardChannel, TransportError> {
        if !self.clipboard_enabled() {
            return Err(TransportError::ClipboardDisabled);
        }
        open_clipboard_stream(&self.connection).await
    }

    /// Takes exclusive ownership of the client-side [`ClientInputSender`] for this session.
    ///
    /// Taking the sender allows remote input transmission to run concurrently with video frame
    /// reception on a separate Tokio task while preventing duplicate `InputEvents` streams.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if [`FeatureFlags::INPUT_CONTROL`] was not
    /// negotiated, or [`TransportError::InputStream`] if the input sender was already taken.
    pub fn take_input_sender(&mut self) -> Result<ClientInputSender, TransportError> {
        if !self.input_enabled() {
            return Err(TransportError::InputDisabled);
        }
        if self.input_sender_taken {
            return Err(TransportError::InputStream(
                "client input sender was already taken".to_string(),
            ));
        }
        self.input_sender_taken = true;
        Ok(ClientInputSender::new(self.connection.clone(), true))
    }

    /// Returns the most recent live permission bitmask pushed by the host via
    /// [`ControlMessage::PermissionUpdate`], if any.
    #[must_use]
    pub const fn latest_permissions_bits(&self) -> Option<u32> {
        self.latest_permissions_bits
    }

    /// Returns the host's active video stream parameters advertised in `Welcome`.
    #[must_use]
    pub const fn video_params(&self) -> &VideoStreamParams {
        &self.video_params
    }

    /// Returns a shared reference to the underlying Quinn [`quinn::Connection`].
    #[must_use]
    pub const fn connection(&self) -> &quinn::Connection {
        &self.connection
    }

    /// Reads the next raw unreliable QUIC datagram from the connected host.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] on clean close or [`TransportError::QuicConnection`]
    /// on unexpected connection failure.
    pub async fn recv_datagram(&self) -> Result<Bytes, TransportError> {
        self.connection
            .read_datagram()
            .await
            .map_err(map_connection_error)
    }

    /// Reads the next [`ControlMessage`] from the host over the reliable `SessionControl` stream,
    /// enforcing [`Self::negotiated`]'s protocol version.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`], [`TransportError::Protocol`], or
    /// [`TransportError::ControlStream`] if reading fails.
    pub async fn recv_control_message(&mut self) -> Result<ControlMessage, TransportError> {
        self.control_reader
            .read_message_for_version(self.negotiated.version)
            .await
    }

    /// Sends a [`ControlMessage`] to the host over the reliable `SessionControl` stream, enforcing
    /// [`Self::negotiated`]'s protocol version.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on encoding,
    /// version-guard, or stream write failure.
    pub async fn send_control_message(
        &mut self,
        msg: &ControlMessage,
    ) -> Result<(), TransportError> {
        write_control_message_for_version(&mut self.control_send, msg, self.negotiated.version)
            .await
    }

    /// Drains any v1.1+ [`ControlMessage::AppsEnvelope`] payloads buffered while receiving video
    /// frames or waiting for `Pong` replies.
    pub fn drain_apps_envelopes(&mut self) -> Vec<(u16, Vec<TlvField>)> {
        self.pending_apps_envelopes.drain(..).collect()
    }

    /// Sends a v1.1+ [`ControlMessage::AppsEnvelope`] carrying `tlvs` over the reliable
    /// `SessionControl` stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any control-stream
    /// write error.
    pub async fn send_apps_envelope(&mut self, tlvs: Vec<TlvField>) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "apps_envelope")?;
        self.send_control_message(&ControlMessage::AppsEnvelope {
            version: APPS_ENVELOPE_WIRE_VERSION,
            tlvs,
        })
        .await
    }

    /// Encodes and transmits a v1.1+ channel-4 [`WindowPointerDatagram`] as an unreliable QUIC
    /// datagram.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or
    /// [`TransportError::Datagram`] / [`TransportError::SessionEnded`] if sending fails.
    pub fn send_window_pointer(
        &self,
        datagram: &WindowPointerDatagram,
    ) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "window_pointer")?;
        let encoded = encode_window_pointer_datagram(datagram);
        self.connection
            .send_datagram(encoded.to_vec().into())
            .map_err(map_send_datagram_error)
    }

    /// Sends a v1.1+ per-window [`ControlMessage::WindowNack`] to the host over `SessionControl`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any control-stream
    /// write error.
    pub async fn send_window_nack(
        &mut self,
        window_id: u32,
        frame_seq: u64,
        missing_fragments: Vec<u16>,
    ) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "window_nack")?;
        self.send_control_message(&ControlMessage::WindowNack {
            window_id,
            frame_seq,
            missing_fragments,
        })
        .await?;
        self.nack_requests_sent = self.nack_requests_sent.saturating_add(1);
        Ok(())
    }

    /// Sends a v1.1+ per-window [`ControlMessage::WindowKeyframeRequest`] to the host over
    /// `SessionControl`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any control-stream
    /// write error.
    pub async fn send_window_keyframe_request(
        &mut self,
        window_id: u32,
        generation: u32,
        reason: KeyframeRequestReason,
        last_good_sequence: Option<u64>,
    ) -> Result<(), TransportError> {
        require_apps_version(self.negotiated.version, "window_keyframe_request")?;
        self.send_control_message(&ControlMessage::WindowKeyframeRequest {
            window_id,
            generation,
            reason,
            last_good_sequence,
        })
        .await
    }

    /// Opens a negotiated v1.1+ prefixed unidirectional QUIC stream with priority derived from
    /// `preamble`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any QUIC stream
    /// error.
    pub async fn open_prefixed_uni_stream(
        &self,
        preamble: StreamPreamble,
    ) -> Result<quinn::SendStream, TransportError> {
        require_apps_version(self.negotiated.version, "prefixed_uni_stream")?;
        open_prefixed_uni_stream(&self.connection, preamble).await
    }

    /// Accepts a negotiated v1.1+ host-initiated prefixed unidirectional QUIC stream and decodes
    /// its 4-byte [`StreamPreamble`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] with [`ProtocolError::UnsupportedForVersion`] when
    /// `self.negotiated().version` does not support Seamless Apps (`< 1.1`), or any stream/framing
    /// error.
    pub async fn accept_prefixed_uni_stream(
        &self,
    ) -> Result<(StreamPreamble, quinn::RecvStream), TransportError> {
        require_apps_version(self.negotiated.version, "prefixed_uni_stream")?;
        accept_prefixed_uni_stream(&self.connection).await
    }

    /// Returns the connected host's socket address.
    #[must_use]
    pub fn remote_addr(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Returns Quinn's current smoothed round-trip time estimate for this connection.
    #[must_use]
    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    /// Returns a snapshot of live QUIC path, packet-loss, congestion-window, and send-buffer
    /// metrics for adaptive bitrate control.
    #[must_use]
    pub fn transport_stats(&self) -> HostTransportStats {
        let stats = self.connection.stats();
        HostTransportStats {
            rtt: stats.path.rtt,
            cwnd_bytes: stats.path.cwnd,
            sent_packets: stats.path.sent_packets,
            lost_packets: stats.path.lost_packets,
            congestion_events: stats.path.congestion_events,
            datagram_send_buffer_space: self.connection.datagram_send_buffer_space(),
        }
    }

    /// Accepts the next host-initiated unidirectional QUIC bulk file-transfer stream on this
    /// connection.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] when the host closes the connection cleanly, or
    /// [`TransportError::QuicConnection`] on unexpected transport errors.
    pub async fn accept_bulk_transfer_stream(&self) -> Result<quinn::RecvStream, TransportError> {
        self.connection
            .accept_uni()
            .await
            .map_err(map_connection_error)
    }

    /// Requests a new decode chain after a render queue timeout. A throttled or
    /// lost request must not leave the consumer waiting for a full periodic GOP.
    ///
    /// # Errors
    ///
    /// Returns the control stream error if the request cannot be sent.
    pub async fn request_consumer_keyframe(
        &mut self,
        last_good_sequence: Option<u64>,
    ) -> Result<(), TransportError> {
        self.consumer_retry = Some((
            tokio::time::Instant::now() + Duration::from_millis(300),
            last_good_sequence,
        ));
        // Finite streams can already be draining queued frames after SessionEnd.
        // Leave end/error reporting to the receive loop if QUIC closed concurrently.
        if self.pending_end_reason.is_some() {
            return Ok(());
        }
        match self
            .send_keyframe_request(
                KeyframeRequestReason::ClientBackpressure,
                last_good_sequence,
            )
            .await
        {
            Err(TransportError::ControlStream(_)) if self.connection.close_reason().is_some() => {
                Ok(())
            }
            result => result,
        }
    }

    /// True until the consumer has successfully queued a replacement keyframe.
    pub fn awaiting_consumer_keyframe(&self) -> bool {
        self.consumer_retry.is_some()
    }

    /// Stops retries only after enqueue, since recovery frames can also be dropped.
    pub fn consumer_keyframe_queued(&mut self) {
        self.consumer_retry = None;
    }

    /// Sends an out-of-band [`ControlMessage::KeyframeRequest`] to the host over `SessionControl`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on write failure.
    pub async fn send_keyframe_request(
        &mut self,
        reason: KeyframeRequestReason,
        last_good_sequence: Option<u64>,
    ) -> Result<(), TransportError> {
        write_control_message(
            &mut self.control_send,
            &ControlMessage::KeyframeRequest {
                reason,
                last_good_sequence,
            },
        )
        .await
    }

    /// Sends a selective retransmission [`ControlMessage::Nack`] to the host over `SessionControl`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on write failure.
    pub async fn send_nack(
        &mut self,
        frame_seq: u64,
        missing_fragments: Vec<u16>,
    ) -> Result<(), TransportError> {
        write_control_message(
            &mut self.control_send,
            &ControlMessage::Nack {
                frame_seq,
                missing_fragments,
            },
        )
        .await?;
        self.nack_requests_sent = self.nack_requests_sent.saturating_add(1);
        Ok(())
    }

    /// Sends a [`ControlMessage::Ping`] with `probe_id` and waits for the matching
    /// [`ControlMessage::Pong`], returning the measured control-stream round-trip duration.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] if the host terminates the session before replying,
    /// or [`TransportError::ControlStream`] / [`TransportError::Protocol`] on stream errors.
    pub async fn ping_rtt(&mut self, probe_id: u64) -> Result<Duration, TransportError> {
        let start = Instant::now();
        let sent_at_us = self.elapsed_us();
        write_control_message(
            &mut self.control_send,
            &ControlMessage::Ping {
                probe_id,
                sent_at_us,
            },
        )
        .await?;

        loop {
            match self
                .control_reader
                .read_message_for_version(self.negotiated.version)
                .await?
            {
                ControlMessage::Pong {
                    probe_id: reply_probe_id,
                    ..
                } if reply_probe_id == probe_id => return Ok(start.elapsed()),
                ControlMessage::Ping {
                    probe_id: peer_probe_id,
                    sent_at_us: peer_ts,
                } => {
                    write_control_message_for_version(
                        &mut self.control_send,
                        &ControlMessage::Pong {
                            probe_id: peer_probe_id,
                            echoed_sent_at_us: peer_ts,
                        },
                        self.negotiated.version,
                    )
                    .await?;
                }
                ControlMessage::SessionEnd { reason }
                | ControlMessage::SessionCancel { reason } => {
                    return Err(TransportError::SessionEnded(reason));
                }
                ControlMessage::AccessDenied { reason } => {
                    return Err(TransportError::AccessDenied(reason));
                }
                ControlMessage::PermissionUpdate { permissions_bits } => {
                    self.latest_permissions_bits = Some(permissions_bits);
                }
                ControlMessage::AppsEnvelope { version, tlvs } => {
                    self.pending_apps_envelopes.push_back((version, tlvs));
                }
                _ => {}
            }
        }
    }

    /// Receives and reassembles the next complete video frame or detects graceful session end.
    ///
    /// Automatically buffers additional frames when multiple frames become ready together so no
    /// reassembled frame is ever lost, automatically transmits a `KeyframeRequest` whenever
    /// [`FrameReassembler`] signals loss recovery is needed, and multiplexes the control stream
    /// so [`ControlMessage::SessionEnd`] is observed promptly without hanging.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] if a malformed video datagram or control frame arrives,
    /// or [`TransportError::ControlStream`] on unexpected control-stream errors.
    pub async fn recv_next_frame(&mut self) -> Result<ClientRecvEvent, TransportError> {
        if let Some(frame) = self.ready_frames.pop_front() {
            return Ok(ClientRecvEvent::Frame {
                frame,
                datagrams_received: 0,
                bytes_received: 0,
                dropped: Vec::new(),
                keyframe_requested: false,
            });
        }
        if let Some(reason) = self.pending_end_reason.take() {
            return Ok(ClientRecvEvent::Ended { reason });
        }

        let mut datagrams_received = 0usize;
        let mut bytes_received = 0usize;
        let mut dropped: Vec<(u64, DropReason)> = Vec::new();
        let mut keyframe_requested = false;

        let effective_age =
            effective_reassembly_age_us(self.base_max_frame_age_us, self.connection.rtt());
        self.reassembler.set_max_frame_age_us(effective_age);

        // Reuse single pinned expiry and NACK timers across all datagrams of a frame so
        // multi-hundred-fragment ultrawide frames do not allocate and cancel Tokio timers on every
        // fragment.
        let expiry_timer = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(expiry_timer);
        let mut expiry_armed = false;
        let mut armed_deadline_us = 0u64;

        let nack_timer = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(nack_timer);
        let mut nack_armed = false;
        let mut armed_nack_deadline_us = 0u64;

        let initial_sync_interval = self.initial_sync_retry_interval.filter(|_| {
            self.reassembler.last_delivered_sequence().is_none() && self.ready_frames.is_empty()
        });
        // Retry inside the receive loop so a static desktop can recover without
        // cancelling a partial control read or waiting for the next video packet.
        let sync_timer = match self.consumer_retry {
            Some((deadline, _)) => tokio::time::sleep_until(deadline),
            None => tokio::time::sleep(initial_sync_interval.unwrap_or(Duration::from_secs(3600))),
        };
        tokio::pin!(sync_timer);
        let mut sync_armed = initial_sync_interval.is_some() || self.awaiting_consumer_keyframe();

        loop {
            let now_us = self.elapsed_us();
            match self.reassembler.next_expiry_delay_us(now_us) {
                Some(delay_us) => {
                    let target_us = now_us.saturating_add(delay_us.max(1_000));
                    // Re-arm only when unarmed or when a substantially earlier/later deadline is needed.
                    if !expiry_armed
                        || target_us < armed_deadline_us
                        || target_us.saturating_sub(armed_deadline_us) >= 10_000
                    {
                        expiry_timer.as_mut().reset(
                            tokio::time::Instant::now()
                                + Duration::from_micros(delay_us.max(1_000)),
                        );
                        expiry_armed = true;
                        armed_deadline_us = target_us;
                    }
                }
                None => {
                    expiry_armed = false;
                }
            }

            let rtt_us = u64::try_from(self.connection.rtt().as_micros()).unwrap_or(25_000);
            match self.reassembler.next_nack_delay_with_rtt_us(
                now_us,
                nack_grace_us(rtt_us),
                rtt_us,
            ) {
                Some(delay_us) => {
                    let effective_delay_us = delay_us.max(1_000);
                    let target_us = now_us.saturating_add(effective_delay_us);
                    if !nack_armed
                        || target_us < armed_nack_deadline_us
                        || target_us.saturating_sub(armed_nack_deadline_us) >= 2_000
                    {
                        nack_timer.as_mut().reset(
                            tokio::time::Instant::now() + Duration::from_micros(effective_delay_us),
                        );
                        nack_armed = true;
                        armed_nack_deadline_us = target_us;
                    }
                }
                None => {
                    nack_armed = false;
                }
            }

            tokio::select! {
                datagram_res = self.connection.read_datagram() => {
                    match datagram_res {
                        Ok(bytes) => {
                            match classify_datagram_channel_for_version(
                                &bytes,
                                self.negotiated.version,
                            ) {
                                Ok(DatagramChannel::Audio) => {
                                    if let Some(ref tx) = self.audio_tx {
                                        if let Ok(audio) = decode_audio_datagram(&bytes) {
                                            let _ = tx.try_send(audio);
                                        }
                                    }
                                    continue;
                                }
                                Ok(
                                    DatagramChannel::PointerPosition
                                    | DatagramChannel::WindowPointer
                                    | DatagramChannel::WindowVideo,
                                ) => {
                                    continue;
                                }
                                _ => {}
                            }
                            datagrams_received += 1;
                            bytes_received += bytes.len();
                            let recv_now_us = self.elapsed_us();
                            let output = self.reassembler.push_datagram(&bytes, recv_now_us)?;
                            dropped.extend(output.dropped);

                            let rtt_us = u64::try_from(self.connection.rtt().as_micros())
                                .unwrap_or(25_000);
                            let nacks = self.reassembler.collect_nacks_with_rtt(
                                recv_now_us,
                                nack_grace_us(rtt_us),
                                rtt_us,
                            );
                            for NackRequest {
                                frame_seq,
                                missing_fragments,
                            } in nacks
                            {
                                let _ = self.send_nack(frame_seq, missing_fragments).await;
                            }

                            if output.request_keyframe {
                                keyframe_requested = true;
                                let last_good = self.reassembler.last_delivered_sequence();
                                self.send_keyframe_request(
                                    KeyframeRequestReason::PacketLoss,
                                    last_good,
                                )
                                .await?;
                                if let Some(interval) = initial_sync_interval {
                                    let next_delay = interval.max(Duration::from_millis(500));
                                    sync_timer
                                        .as_mut()
                                        .reset(tokio::time::Instant::now() + next_delay);
                                }
                            }

                            if !output.ready_frames.is_empty() {
                                self.ready_frames.extend(output.ready_frames);
                                if let Some(frame) = self.ready_frames.pop_front() {
                                    return Ok(ClientRecvEvent::Frame {
                                        frame,
                                        datagrams_received,
                                        bytes_received,
                                        dropped,
                                        keyframe_requested,
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            let reason = match err {
                                quinn::ConnectionError::ApplicationClosed(close) => {
                                    let text = String::from_utf8_lossy(&close.reason);
                                    if text.is_empty() {
                                        "connection closed by peer".to_string()
                                    } else {
                                        text.into_owned()
                                    }
                                }
                                other => other.to_string(),
                            };
                            if let Some(frame) = self.ready_frames.pop_front() {
                                self.pending_end_reason = Some(reason);
                                return Ok(ClientRecvEvent::Frame {
                                    frame,
                                    datagrams_received,
                                    bytes_received,
                                    dropped,
                                    keyframe_requested,
                                });
                            }
                            return Ok(ClientRecvEvent::Ended { reason });
                        }
                    }
                }

                ctrl_res = self.control_reader.read_message_for_version(self.negotiated.version) => {
                    match ctrl_res {
                        Ok(ControlMessage::SessionEnd { reason }) => {
                            // Drain any already-buffered video datagrams before concluding the
                            // session so finite streams deliver queued trailing frames while the
                            // main select! stays fair against control-stream starvation.
                            while let Ok(Ok(bytes)) = tokio::time::timeout(
                                Duration::ZERO,
                                self.connection.read_datagram(),
                            )
                            .await
                            {
                                match classify_datagram_channel_for_version(
                                    &bytes,
                                    self.negotiated.version,
                                ) {
                                    Ok(DatagramChannel::Audio) => {
                                        if let Some(ref tx) = self.audio_tx {
                                            if let Ok(audio) = decode_audio_datagram(&bytes) {
                                                let _ = tx.try_send(audio);
                                            }
                                        }
                                        continue;
                                    }
                                    Ok(
                                        DatagramChannel::PointerPosition
                                        | DatagramChannel::WindowPointer
                                        | DatagramChannel::WindowVideo,
                                    ) => {
                                        continue;
                                    }
                                    _ => {}
                                }
                                datagrams_received += 1;
                                bytes_received += bytes.len();
                                let recv_now_us = self.elapsed_us();
                                if let Ok(output) =
                                    self.reassembler.push_datagram(&bytes, recv_now_us)
                                {
                                    dropped.extend(output.dropped);
                                    self.ready_frames.extend(output.ready_frames);
                                }
                            }
                            if let Some(frame) = self.ready_frames.pop_front() {
                                self.pending_end_reason = Some(reason);
                                return Ok(ClientRecvEvent::Frame {
                                    frame,
                                    datagrams_received,
                                    bytes_received,
                                    dropped,
                                    keyframe_requested,
                                });
                            }
                            return Ok(ClientRecvEvent::Ended { reason });
                        }
                        Ok(ControlMessage::SessionCancel { reason }) => {
                            if let Some(frame) = self.ready_frames.pop_front() {
                                self.pending_end_reason = Some(reason);
                                return Ok(ClientRecvEvent::Frame {
                                    frame,
                                    datagrams_received,
                                    bytes_received,
                                    dropped,
                                    keyframe_requested,
                                });
                            }
                            return Ok(ClientRecvEvent::Ended { reason });
                        }
                        Ok(ControlMessage::AccessDenied { reason }) => {
                            return Err(TransportError::AccessDenied(reason));
                        }
                        Ok(ControlMessage::PermissionUpdate { permissions_bits }) => {
                            self.latest_permissions_bits = Some(permissions_bits);
                        }
                        Ok(ControlMessage::AppsEnvelope { version, tlvs }) => {
                            self.pending_apps_envelopes.push_back((version, tlvs));
                        }
                        Ok(ControlMessage::Ping {
                            probe_id,
                            sent_at_us,
                        }) => {
                            write_control_message_for_version(
                                &mut self.control_send,
                                &ControlMessage::Pong {
                                    probe_id,
                                    echoed_sent_at_us: sent_at_us,
                                },
                                self.negotiated.version,
                            )
                            .await?;
                        }
                        Ok(_) => {}
                        Err(TransportError::SessionEnded(reason)) => {
                            if let Some(frame) = self.ready_frames.pop_front() {
                                self.pending_end_reason = Some(reason);
                                return Ok(ClientRecvEvent::Frame {
                                    frame,
                                    datagrams_received,
                                    bytes_received,
                                    dropped,
                                    keyframe_requested,
                                });
                            }
                            return Ok(ClientRecvEvent::Ended { reason });
                        }
                        Err(err) => return Err(err),
                    }
                }

                () = &mut nack_timer, if nack_armed => {
                    nack_armed = false;
                    let nack_now_us = self.elapsed_us();
                    let rtt_us = u64::try_from(self.connection.rtt().as_micros()).unwrap_or(25_000);
                    let nacks = self.reassembler.collect_nacks_with_rtt(
                        nack_now_us,
                        nack_grace_us(rtt_us),
                        rtt_us,
                    );
                    for NackRequest {
                        frame_seq,
                        missing_fragments,
                    } in nacks
                    {
                        let _ = self.send_nack(frame_seq, missing_fragments).await;
                    }
                }

                () = &mut expiry_timer, if expiry_armed => {
                    expiry_armed = false;
                    let refreshed_age = effective_reassembly_age_us(
                        self.base_max_frame_age_us,
                        self.connection.rtt(),
                    );
                    self.reassembler.set_max_frame_age_us(refreshed_age);
                    let output = self.reassembler.expire_stale(self.elapsed_us());
                    dropped.extend(output.dropped);
                    if output.request_keyframe {
                        keyframe_requested = true;
                        let last_good = self.reassembler.last_delivered_sequence();
                        self.send_keyframe_request(
                            KeyframeRequestReason::PacketLoss,
                            last_good,
                        )
                        .await?;
                        if let Some(interval) = initial_sync_interval {
                            let next_delay = interval.max(Duration::from_millis(500));
                            sync_timer
                                .as_mut()
                                .reset(tokio::time::Instant::now() + next_delay);
                        }
                    }
                }

                () = &mut sync_timer, if sync_armed => {
                    if let Some((_, last_good)) = self.consumer_retry {
                        self.request_consumer_keyframe(last_good).await?;
                        keyframe_requested = true;
                        if let Some((deadline, _)) = self.consumer_retry {
                            sync_timer.as_mut().reset(deadline);
                        }
                    } else if self.reassembler.last_delivered_sequence().is_some()
                        || !self.ready_frames.is_empty()
                    {
                        sync_armed = false;
                    } else if let Some(interval) = initial_sync_interval {
                        keyframe_requested = true;
                        self.send_keyframe_request(
                            KeyframeRequestReason::InitialSync,
                            None,
                        )
                        .await?;
                        let next_delay = interval.max(Duration::from_millis(500));
                        sync_timer
                            .as_mut()
                            .reset(tokio::time::Instant::now() + next_delay);
                    } else {
                        sync_armed = false;
                    }
                }
            }
        }
    }

    /// Sends a graceful [`ControlMessage::SessionEnd`] notice to the host and finishes the
    /// outbound control stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on write failure.
    pub async fn send_session_end(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        write_control_message(
            &mut self.control_send,
            &ControlMessage::SessionEnd {
                reason: reason.into(),
            },
        )
        .await?;
        let _ = self.control_send.finish();
        Ok(())
    }

    /// Sends an explicit [`ControlMessage::SessionCancel`] notice to the host and finishes the
    /// outbound control stream so the host restores pre-session state immediately instead of
    /// waiting for a reconnect grace window.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ControlStream`] on write failure.
    pub async fn send_session_cancel(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<(), TransportError> {
        write_control_message(
            &mut self.control_send,
            &ControlMessage::SessionCancel {
                reason: reason.into(),
            },
        )
        .await?;
        let _ = self.control_send.finish();
        Ok(())
    }

    /// Closes the underlying QUIC connection and client endpoint immediately.
    pub fn close(self) {
        self.connection.close(0u32.into(), b"client closed");
        self.endpoint.close(0u32.into(), b"client closed");
    }

    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

const fn require_apps_version(
    negotiated: ProtocolVersion,
    feature: &'static str,
) -> Result<(), TransportError> {
    if negotiated.supports_apps() {
        Ok(())
    } else {
        Err(TransportError::Protocol(
            ProtocolError::UnsupportedForVersion {
                feature,
                negotiated,
                required: ProtocolVersion::V1_1,
            },
        ))
    }
}

fn fragments_to_arc_bytes(fragments: Vec<Vec<u8>>) -> Vec<Arc<Bytes>> {
    fragments
        .into_iter()
        .map(|frag| Arc::new(Bytes::from(frag)))
        .collect()
}

fn dispatch_nack_retransmit(
    connection: &quinn::Connection,
    task_permits: &Arc<Semaphore>,
    to_resend: Vec<Arc<Bytes>>,
) -> usize {
    let mut retransmitted = 0usize;
    let mut iter = to_resend.into_iter();
    let mut aborted_by_pressure = false;

    while retransmitted < NACK_RETRANSMIT_BURST_FRAGMENTS {
        let free_space = connection.datagram_send_buffer_space();
        let buffer_tight = free_space < SEND_BUFFER_LOW_WATER_BYTES;
        if buffer_tight && retransmitted >= NACK_RETRANSMIT_CONGESTED_CAP {
            aborted_by_pressure = true;
            break;
        }
        let Some(bytes) = iter.next() else {
            break;
        };
        if free_space < bytes.len() {
            aborted_by_pressure = true;
            break;
        }
        if connection.send_datagram((*bytes).clone()).is_err() {
            aborted_by_pressure = true;
            break;
        }
        retransmitted += 1;
        if buffer_tight && retransmitted >= NACK_RETRANSMIT_CONGESTED_CAP {
            aborted_by_pressure = true;
            break;
        }
    }

    if !aborted_by_pressure {
        let remaining: Vec<Arc<Bytes>> = iter.take(MAX_NACK_FRAGMENTS).collect();
        if !remaining.is_empty() {
            if let Ok(permit) = Arc::clone(task_permits).try_acquire_owned() {
                let conn = connection.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let mut sent_in_task = 0usize;
                    let total = remaining.len();
                    for (idx, bytes) in remaining.into_iter().enumerate() {
                        if idx == 0 || idx.is_multiple_of(NACK_RETRANSMIT_BURST_FRAGMENTS) {
                            tokio::time::sleep(NACK_RETRANSMIT_BURST_INTERVAL).await;
                        }
                        let free_space = conn.datagram_send_buffer_space();
                        if free_space < bytes.len() {
                            break;
                        }
                        let buffer_tight = free_space < SEND_BUFFER_LOW_WATER_BYTES;
                        if buffer_tight && sent_in_task >= NACK_RETRANSMIT_CONGESTED_CAP {
                            break;
                        }
                        if conn.send_datagram((*bytes).clone()).is_err() {
                            break;
                        }
                        sent_in_task += 1;
                        if sent_in_task >= total
                            || (buffer_tight && sent_in_task >= NACK_RETRANSMIT_CONGESTED_CAP)
                        {
                            break;
                        }
                        if buffer_tight {
                            tokio::time::sleep(NACK_RETRANSMIT_BURST_INTERVAL).await;
                        }
                    }
                });
            }
        }
    }

    retransmitted
}

fn is_fec_parity_datagram(bytes: &[u8]) -> bool {
    parse_video_datagram(bytes).is_ok_and(|(header, _)| (header.flags & FLAG_FEC_PARITY) != 0)
        || parse_window_video_datagram(bytes).is_ok_and(|(header, _)| header.is_fec_parity())
}

fn extract_peer_fingerprint(connection: &quinn::Connection) -> Option<CertificateFingerprint> {
    let identity = connection.peer_identity()?;
    let certs = identity.downcast_ref::<Vec<CertificateDer<'static>>>()?;
    let leaf = certs.first()?;
    if leaf.as_ref().is_empty() {
        return None;
    }
    Some(CertificateFingerprint::from_der(leaf.as_ref()))
}

fn map_send_datagram_error(err: quinn::SendDatagramError) -> TransportError {
    match err {
        quinn::SendDatagramError::ConnectionLost(quinn::ConnectionError::ApplicationClosed(
            close,
        )) => {
            let text = String::from_utf8_lossy(&close.reason);
            if text.is_empty() {
                TransportError::SessionEnded("connection closed by peer".to_string())
            } else {
                TransportError::SessionEnded(text.into_owned())
            }
        }
        quinn::SendDatagramError::ConnectionLost(quinn::ConnectionError::LocallyClosed) => {
            TransportError::SessionEnded("connection closed locally".to_string())
        }
        quinn::SendDatagramError::ConnectionLost(other) => {
            TransportError::QuicConnection(other.to_string())
        }
        other => TransportError::Datagram(other.to_string()),
    }
}

fn apply_control_stream_priority(send: &quinn::SendStream) -> Result<(), TransportError> {
    if let Some(priority) = TrafficClass::SessionControl.quic_stream_priority() {
        send.set_priority(priority).map_err(|err| {
            TransportError::ControlStream(format!("failed to set SessionControl priority: {err}"))
        })?;
    }
    Ok(())
}

fn apply_bulk_stream_priority(send: &quinn::SendStream) -> Result<(), TransportError> {
    if let Some(priority) = TrafficClass::FileTransfer.quic_stream_priority() {
        send.set_priority(priority).map_err(|err| {
            TransportError::Io(format!("failed to set FileTransfer stream priority: {err}"))
        })?;
    }
    Ok(())
}

fn map_connection_error(err: quinn::ConnectionError) -> TransportError {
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
        other => TransportError::QuicConnection(other.to_string()),
    }
}

/// Performs a one-step mutual-TLS pairing handshake with a Quickmote host over QUIC by redeeming a
/// single-use pairing code (`code`) while presenting the client's device certificate (`client_identity`).
///
/// On success, returns the host's cryptographically verified TLS 1.3 leaf certificate fingerprint,
/// device ID, name, and granted permissions so both sides immediately trust each other across restarts.
///
/// # Errors
///
/// Returns [`TransportError::DisallowedAddress`] if `remote` violates `network_policy`,
/// [`TransportError::AccessDenied`] if the host rejects the pairing code, or
/// [`TransportError::QuicConnect`] / [`TransportError::ControlStream`] on transport failure.
pub async fn pair_over_quic(
    remote: SocketAddr,
    network_policy: NetworkPolicy,
    trust_policy: TrustPolicy,
    timeouts: TransportTimeouts,
    client_identity: &EphemeralIdentity,
    code: &str,
    client_name: &str,
) -> Result<QuicPairResult, TransportError> {
    validate_socket_addr(remote, network_policy)?;

    let client_crypto =
        build_client_crypto_config_with_identity(trust_policy, Some(client_identity))?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(client_crypto));
    client_config.transport_config(Arc::new(build_transport_config_with_timeouts(timeouts)));

    let bind_addr = client_bind_addr_for(remote);
    let udp_socket = bind_tuned_udp_socket(bind_addr)?;
    let mut endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        None,
        udp_socket,
        Arc::new(quinn::TokioRuntime),
    )?;
    endpoint.set_default_client_config(client_config);

    let connecting = endpoint
        .connect(remote, QUICKMOTE_SERVER_NAME)
        .map_err(|err| TransportError::QuicConnect(err.to_string()))?;
    let connection = connecting
        .await
        .map_err(|err| TransportError::QuicConnect(err.to_string()))?;

    let host_fingerprint = extract_peer_fingerprint(&connection).ok_or_else(|| {
        TransportError::Tls("host did not present a verifiable TLS leaf certificate".to_string())
    })?;

    let (mut control_send, mut control_recv) = connection
        .open_bi()
        .await
        .map_err(|err| TransportError::ControlStream(err.to_string()))?;
    apply_control_stream_priority(&control_send)?;

    write_control_message(
        &mut control_send,
        &ControlMessage::PairRequest {
            code: code.to_string(),
            client_name: client_name.to_string(),
        },
    )
    .await?;

    let response = read_control_message(&mut control_recv).await?;
    let _ = control_send.finish();
    connection.close(0u32.into(), b"pair done");
    endpoint.close(0u32.into(), b"pair done");

    match response {
        ControlMessage::PairResponse {
            accepted: true,
            host_device_id,
            host_name,
            permissions_bits,
            ..
        } => Ok(QuicPairResult {
            host_device_id,
            host_name,
            host_fingerprint,
            permissions_bits,
        }),
        ControlMessage::PairResponse {
            accepted: false,
            reason,
            ..
        }
        | ControlMessage::AccessDenied { reason } => Err(TransportError::AccessDenied(reason)),
        other => Err(TransportError::ControlStream(format!(
            "expected PairResponse from host, got {other:?}"
        ))),
    }
}

fn video_client_timeouts(
    peer: IpAddr,
    features: FeatureFlags,
    mut timeouts: TransportTimeouts,
) -> TransportTimeouts {
    if features.contains(FeatureFlags::INPUT_CONTROL)
        && is_tailscale_ip(peer)
        && timeouts.keep_alive_interval == Some(DEFAULT_KEEP_ALIVE_INTERVAL)
    {
        timeouts.keep_alive_interval = Some(INTERACTIVE_KEEP_ALIVE_INTERVAL);
    }
    timeouts
}

const fn client_bind_addr_for(remote: SocketAddr) -> SocketAddr {
    match remote.ip() {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
            } else {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)
            } else {
                SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_interactive_tailscale_clients_shorten_default_idle_pings() {
        let peer = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
        let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let view = FeatureFlags::VIDEO_HEVC;
        let input = view.union(FeatureFlags::INPUT_CONTROL);
        let defaults = TransportTimeouts::with_idle_timeout_secs(8);
        let interactive = video_client_timeouts(peer, input, defaults);
        assert_eq!(
            interactive.keep_alive_interval,
            Some(Duration::from_millis(50))
        );
        assert_eq!(interactive.max_idle_timeout, defaults.max_idle_timeout);
        assert_eq!(video_client_timeouts(peer, view, defaults), defaults);
        assert_eq!(video_client_timeouts(local, input, defaults), defaults);
        for keep_alive_interval in [None, Some(Duration::from_secs(2))] {
            let custom = TransportTimeouts {
                keep_alive_interval,
                ..defaults
            };
            assert_eq!(video_client_timeouts(peer, input, custom), custom);
        }
    }
}
