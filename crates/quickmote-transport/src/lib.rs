//! Quinn QUIC transport, Tailscale-only address validation, ephemeral TLS identity,
//! remote input channels, and host/client video session streaming for Quickmote.

pub mod clipboard;
pub mod error;
pub mod impairment;
pub mod input;
pub mod multiplex;
mod pacing;
pub mod quic;
pub mod session;
pub mod tailscale;
pub mod tls;

pub use clipboard::{
    write_clipboard_message, ClipboardChannel, ClipboardChannelAcceptor, ClipboardStreamReceiver,
    ClipboardStreamSender,
};
pub use error::TransportError;
pub use impairment::{
    stream_throttled_bulk_payload, BulkThrottleConfig, BulkTransferThrottle, DatagramDecision,
    ImpairedDatagramShaper, ImpairmentStats, NetworkImpairmentConfig, ResponsivenessSample,
};
pub use input::{
    write_input_event, ClientInputSender, ClientPointerSender, HostInputEvent, HostInputReceiver,
    InputStreamReader,
};
pub use multiplex::{
    accept_prefixed_uni_stream, open_prefixed_uni_stream, stream_preamble_priority,
    AdaptiveBulkSnapshot, AdaptiveBulkThrottle, AdaptiveBulkThrottleConfig, ConcurrencyGate,
    ConcurrentServerLimits, ConnectionPermit, HandshakePermit,
    DEFAULT_ADAPTIVE_PRESSURE_YIELD_DELAY, DEFAULT_ADAPTIVE_SEND_BUFFER_LOW_WATER_BYTES,
    DEFAULT_MAX_CONCURRENT_CONNECTIONS, DEFAULT_MAX_PENDING_HANDSHAKES,
};
pub use quic::{
    bind_tuned_udp_socket, build_transport_config, build_transport_config_for_profile,
    build_transport_config_with_timeouts, read_control_message, write_control_message,
    write_control_message_for_version, TransportTimeouts, DEFAULT_KEEP_ALIVE_INTERVAL,
    DEFAULT_MAX_IDLE_TIMEOUT, TAILSCALE_SAFE_DATAGRAM_BYTES, TAILSCALE_SAFE_QUIC_MTU,
};
pub use session::{
    effective_reassembly_age_us, pair_over_quic, wan_pacing_burst_fragments, ClientConnectConfig,
    ClientRecvEvent, ClientStreamPreferences, ClientVideoSession, HostAudioSender,
    HostControlEvent, HostControlSession, HostStreamConfig, HostTransportStats, HostVideoSession,
    IncomingPeerConnection, IncomingPeerConnectionWithState, QuicPairApproval, QuicPairResult,
    QuicVideoServer, RetransmitCache, VideoStreamParams, DEFAULT_RETRANSMIT_CACHE_CAPACITY,
};
pub use tailscale::{
    classify_network_path, detect_path_transition, is_tailscale_ip, validate_socket_addr,
    NetworkPathKind, NetworkPolicy, NetworkProfile, PathTransition,
};
pub use tls::{
    build_client_crypto_config, build_client_crypto_config_with_identity,
    build_server_crypto_config, build_server_crypto_config_with_client_auth,
    CertificateFingerprint, ClientAuthPolicy, EphemeralIdentity, TrustPolicy, QUICKMOTE_ALPN,
};
