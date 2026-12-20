//! Tailscale-only address validation policy and network path classification.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use quickmote_protocol::FrameReassemblerConfig;

use crate::error::TransportError;

const WIFI_RTT_THRESHOLD_MS: f64 = 10.0;
const WAN_RTT_THRESHOLD_MS: f64 = 35.0;
const WIFI_LOSS_THRESHOLD_PCT: f64 = 0.5;
const WAN_LOSS_THRESHOLD_PCT: f64 = 2.0;

const LAN_MAX_KEYFRAME_BURST_BYTES: usize = 512 * 1024;
const WIFI_MAX_KEYFRAME_BURST_BYTES: usize = 256 * 1024;
const WAN_MAX_KEYFRAME_BURST_BYTES: usize = 160 * 1024;
const DERP_MAX_KEYFRAME_BURST_BYTES: usize = 96 * 1024;

/// Address binding and connection policy enforced by Quickmote QUIC endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkPolicy {
    /// Permit only Tailscale IPv4 CGNAT (RFC 6598 `/10`) and Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`)
    /// addresses; reject loopback, LAN, public, and unspecified addresses.
    TailscaleOnly,
    /// Permit Tailscale addresses and explicit loopback (`127.0.0.1` / `::1`) for local testing
    /// while still rejecting LAN, public, and unspecified addresses.
    TailscaleOrLoopback,
}

impl NetworkPolicy {
    /// Returns the canonical lowercase string identifier for this policy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TailscaleOnly => "tailscale-only",
            Self::TailscaleOrLoopback => "tailscale-or-loopback",
        }
    }
}

impl fmt::Display for NetworkPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classification of the active transport network path for telemetry and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkPathKind {
    /// Peer-to-peer direct WireGuard path over Tailscale without DERP relay.
    TailscaleDirect,
    /// Tailscale path relayed through a DERP server.
    TailscaleRelayed,
    /// Local loopback socket path used for benchmarks and automated tests.
    Loopback,
    /// Path kind could not be determined or does not match Tailscale/loopback.
    Unknown,
}

impl NetworkPathKind {
    /// Returns the canonical lowercase string identifier for this network path kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TailscaleDirect => "tailscale-direct",
            Self::TailscaleRelayed => "tailscale-relayed",
            Self::Loopback => "loopback",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for NetworkPathKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` when `ip` falls inside Tailscale's IPv4 CGNAT `/10` range (first octet `100`,
/// second octet `64..=127`) or Tailscale's IPv6 ULA `/48` prefix (`fd7a:115c:a1e0::/48`).
#[must_use]
pub const fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
        }
    }
}

/// Validates that `addr` satisfies `policy` before binding or dialing a QUIC socket.
///
/// Unspecified addresses (`0.0.0.0`, `::`), private LAN addresses, and public addresses are always
/// rejected under both policies so Quickmote never accidentally exposes a listener on LAN/WAN.
///
/// # Errors
///
/// Returns [`TransportError::DisallowedAddress`] when `addr` is not permitted by `policy`.
pub fn validate_socket_addr(addr: SocketAddr, policy: NetworkPolicy) -> Result<(), TransportError> {
    let ip = addr.ip();
    if ip.is_unspecified() {
        return Err(TransportError::DisallowedAddress {
            addr,
            policy,
            reason: "unspecified bind/target addresses are forbidden; bind or dial an explicit Tailscale IP".to_string(),
        });
    }

    if is_tailscale_ip(ip) {
        return Ok(());
    }

    match policy {
        NetworkPolicy::TailscaleOnly => Err(TransportError::DisallowedAddress {
            addr,
            policy,
            reason: "address is outside Tailscale IPv4 CGNAT and IPv6 ULA ranges".to_string(),
        }),
        NetworkPolicy::TailscaleOrLoopback => {
            if ip.is_loopback() {
                Ok(())
            } else {
                Err(TransportError::DisallowedAddress {
                    addr,
                    policy,
                    reason: "address must be a Tailscale IP or explicit loopback address"
                        .to_string(),
                })
            }
        }
    }
}

/// Classifies the network path for `remote` given an optional Tailscale direct-path probe result.
#[must_use]
pub const fn classify_network_path(
    remote: SocketAddr,
    tailscale_direct: Option<bool>,
) -> NetworkPathKind {
    let ip = remote.ip();
    if ip.is_loopback() {
        return NetworkPathKind::Loopback;
    }
    if is_tailscale_ip(ip) {
        return match tailscale_direct {
            Some(true) => NetworkPathKind::TailscaleDirect,
            Some(false) => NetworkPathKind::TailscaleRelayed,
            None => NetworkPathKind::Unknown,
        };
    }
    NetworkPathKind::Unknown
}

/// Network quality and path profile used to tune QUIC pacing, FEC redundancy, keyframe burst
/// bounds, and adaptive frame reassembly deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkProfile {
    /// Low-latency, low-loss local or loopback path (`< 10 ms` RTT and `< 0.5%` loss).
    Lan,
    /// Moderate-latency or jitter-prone wireless/direct path (`10–35 ms` RTT or `0.5–2.0%` loss).
    Wifi,
    /// High-latency or lossy direct wide-area path (`>= 35 ms` RTT or `>= 2.0%` loss).
    Wan,
    /// Tailscale DERP-relayed path subject to relay queueing and higher jitter.
    DerpRelay,
}

impl NetworkProfile {
    /// Classifies the active network profile from the transport path kind, smoothed RTT in
    /// milliseconds, and observed packet loss percentage (`0.0..=100.0`).
    #[must_use]
    pub fn classify(path: NetworkPathKind, rtt_ms: f64, loss_pct: f64) -> Self {
        if path == NetworkPathKind::TailscaleRelayed {
            return Self::DerpRelay;
        }

        let rtt = if rtt_ms.is_nan() || rtt_ms < 0.0 {
            0.0
        } else {
            rtt_ms
        };
        let loss = if loss_pct.is_nan() || loss_pct < 0.0 {
            0.0
        } else {
            loss_pct
        };

        if rtt >= WAN_RTT_THRESHOLD_MS || loss >= WAN_LOSS_THRESHOLD_PCT {
            Self::Wan
        } else if rtt >= WIFI_RTT_THRESHOLD_MS || loss >= WIFI_LOSS_THRESHOLD_PCT {
            Self::Wifi
        } else {
            Self::Lan
        }
    }

    /// Returns the canonical lowercase string identifier for this network profile.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Wifi => "wifi",
            Self::Wan => "wan",
            Self::DerpRelay => "derp-relay",
        }
    }

    /// Returns the target FEC parity redundancy percentage (`0..=100`) for IDR keyframes.
    ///
    /// Applies minimal overhead on clean LAN paths and progressively stronger protection on
    /// Wi-Fi, WAN, and DERP relay links where losing a single keyframe fragment stalls recovery.
    #[must_use]
    pub const fn keyframe_fec_redundancy_pct(&self) -> u8 {
        match self {
            Self::Lan => 5,
            Self::Wifi => 20,
            Self::Wan => 30,
            Self::DerpRelay => 40,
        }
    }

    /// Returns the target FEC parity redundancy percentage (`0..=100`) for delta (P) frames.
    #[must_use]
    pub const fn delta_fec_redundancy_pct(&self) -> u8 {
        match self {
            Self::Lan => 0,
            Self::Wifi => 10,
            Self::Wan => 15,
            Self::DerpRelay => 20,
        }
    }

    /// Returns the maximum allowed IDR keyframe burst size in bytes for this profile to prevent
    /// sudden keyframe size spikes from overflowing router or DERP relay queues.
    #[must_use]
    pub const fn max_keyframe_burst_bytes(&self) -> usize {
        match self {
            Self::Lan => LAN_MAX_KEYFRAME_BURST_BYTES,
            Self::Wifi => WIFI_MAX_KEYFRAME_BURST_BYTES,
            Self::Wan => WAN_MAX_KEYFRAME_BURST_BYTES,
            Self::DerpRelay => DERP_MAX_KEYFRAME_BURST_BYTES,
        }
    }

    /// Returns an adaptive [`FrameReassemblerConfig`] tuned for this profile and observed `rtt_ms`.
    #[must_use]
    pub fn reassembly_config(&self, rtt_ms: f64) -> FrameReassemblerConfig {
        let sanitized_rtt = if rtt_ms.is_nan() || rtt_ms < 0.0 {
            0.0
        } else {
            rtt_ms
        };
        match self {
            Self::Lan => FrameReassemblerConfig::adaptive_for_rtt_ms(sanitized_rtt, false),
            Self::Wifi => FrameReassemblerConfig::adaptive_for_rtt_ms(
                sanitized_rtt.max(WIFI_RTT_THRESHOLD_MS),
                false,
            ),
            Self::Wan => FrameReassemblerConfig::adaptive_for_rtt_ms(
                sanitized_rtt.max(WAN_RTT_THRESHOLD_MS),
                false,
            ),
            Self::DerpRelay => FrameReassemblerConfig::adaptive_for_rtt_ms(sanitized_rtt, true),
        }
    }
}

impl fmt::Display for NetworkProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detected transition between direct and DERP-relayed Tailscale paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathTransition {
    /// Active path did not change between direct and relayed transport modes.
    Unchanged,
    /// Active path degraded from a direct or unknown path onto a Tailscale DERP relay.
    DegradedToRelay,
    /// Active path upgraded from a Tailscale DERP relay back onto a direct peer-to-peer path.
    UpgradedToDirect,
}

impl PathTransition {
    /// Returns the canonical lowercase string identifier for this path transition.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::DegradedToRelay => "degraded-to-relay",
            Self::UpgradedToDirect => "upgraded-to-direct",
        }
    }
}

impl fmt::Display for PathTransition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detects whether a network path update transitioned between direct peer-to-peer transport and a
/// Tailscale DERP relay.
#[must_use]
pub const fn detect_path_transition(
    previous: NetworkPathKind,
    current: NetworkPathKind,
) -> PathTransition {
    match (previous, current) {
        (
            NetworkPathKind::TailscaleDirect | NetworkPathKind::Loopback | NetworkPathKind::Unknown,
            NetworkPathKind::TailscaleRelayed,
        ) => PathTransition::DegradedToRelay,
        (
            NetworkPathKind::TailscaleRelayed,
            NetworkPathKind::TailscaleDirect | NetworkPathKind::Loopback,
        ) => PathTransition::UpgradedToDirect,
        _ => PathTransition::Unchanged,
    }
}
