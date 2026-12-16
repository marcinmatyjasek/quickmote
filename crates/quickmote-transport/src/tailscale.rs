//! Tailscale-only address validation policy and network path classification.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use crate::error::TransportError;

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
