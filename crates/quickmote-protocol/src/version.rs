//! Protocol version negotiation, feature bitmasks, and codec selection.

use std::fmt;

use quickmote_media::Codec;

/// Major and minor wire protocol version identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    /// Breaking protocol major version.
    pub major: u16,
    /// Backwards-compatible protocol minor version.
    pub minor: u16,
}

impl ProtocolVersion {
    /// Wire protocol version `1.0` (desktop streaming baseline).
    pub const V1_0: Self = Self { major: 1, minor: 0 };

    /// Wire protocol version `1.1` (backward-compatible Seamless Apps extensions).
    pub const V1_1: Self = Self { major: 1, minor: 1 };

    /// Current default protocol version implemented by this crate (`1.0`).
    pub const CURRENT: Self = Self::V1_0;

    /// Creates a [`ProtocolVersion`] from `major` and `minor` components.
    #[must_use]
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    /// Returns `true` when this protocol version supports v1.1 Seamless Apps extensions
    /// (`self >= ProtocolVersion::V1_1`).
    #[must_use]
    pub const fn supports_apps(self) -> bool {
        self.major > Self::V1_1.major
            || (self.major == Self::V1_1.major && self.minor >= Self::V1_1.minor)
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Bitmask of optional capabilities negotiated between client and host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FeatureFlags(u32);

impl FeatureFlags {
    /// H.264 / AVC video streaming support.
    pub const VIDEO_H264: Self = Self(1 << 0);
    /// H.265 / HEVC video streaming support.
    pub const VIDEO_HEVC: Self = Self(1 << 1);
    /// AV1 video streaming support.
    pub const VIDEO_AV1: Self = Self(1 << 2);
    /// Out-of-band IDR keyframe request signaling.
    pub const KEYFRAME_REQUEST: Self = Self(1 << 3);
    /// Real-time latency and transport diagnostics telemetry.
    pub const DIAGNOSTICS: Self = Self(1 << 4);
    /// Remote pointer and keyboard input control.
    pub const INPUT_CONTROL: Self = Self(1 << 5);
    /// Bidirectional text clipboard synchronization.
    pub const CLIPBOARD_TEXT: Self = Self(1 << 6);
    /// Bulk file transfer over a dedicated low-priority QUIC stream.
    pub const FILE_TRANSFER: Self = Self(1 << 7);
    /// Single/interleaved XOR Forward Error Correction for multi-fragment video frames.
    pub const VIDEO_FEC: Self = Self(1 << 8);
    /// Native virtual multitouch touchpad passthrough (`NSTouch` -> `/dev/uinput`).
    pub const TOUCHPAD_MULTITOUCH: Self = Self(1 << 9);
    /// Host hides its cursor from the encoded video stream so the client renders a 0 ms local
    /// hardware cursor without double-cursor ghosting.
    pub const CLIENT_CURSOR: Self = Self(1 << 10);
    /// Negotiated v1.1+ Seamless Apps session lifecycle and TLV control envelope support.
    pub const APPS_SESSION: Self = Self(1 << 11);
    /// Negotiated v1.1+ relative pointer delta datagrams for locked-cursor/3D applications.
    pub const RELATIVE_POINTER: Self = Self(1 << 12);
    /// Negotiated v1.1+ low-latency application audio datagram streaming.
    pub const APP_AUDIO: Self = Self(1 << 13);
    /// Negotiated v1.1+ multi-MIME rich clipboard synchronization.
    pub const RICH_CLIPBOARD: Self = Self(1 << 14);
    /// Negotiated v1.1+ multi-window video and pointer multiplexing.
    pub const WINDOW_MULTIPLEX: Self = Self(1 << 15);

    /// Bitmask of all feature flags introduced in protocol version `1.1`.
    const V1_1_ONLY_MASK: u32 = Self::APPS_SESSION.0
        | Self::RELATIVE_POINTER.0
        | Self::APP_AUDIO.0
        | Self::RICH_CLIPBOARD.0
        | Self::WINDOW_MULTIPLEX.0;

    /// Returns an empty feature set with no flags enabled.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Constructs a [`FeatureFlags`] value from raw bit representation.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns the raw `u32` bit representation of this feature set.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` when every bit set in `other` is also set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the union of two feature sets (`self | other`).
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of two feature sets (`self & other`).
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Peer protocol capabilities advertised during the session handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiationOffer {
    /// Minimum protocol version supported by the peer.
    pub min_version: ProtocolVersion,
    /// Maximum protocol version supported by the peer.
    pub max_version: ProtocolVersion,
    /// Optional capabilities supported by the peer.
    pub features: FeatureFlags,
    /// Supported video codecs in preference order.
    pub codecs: Vec<Codec>,
    /// Human-readable application version string (e.g. `"0.1.0"`).
    pub app_version: String,
}

impl NegotiationOffer {
    /// Validates that `min_version <= max_version`.
    ///
    /// # Errors
    ///
    /// Returns [`NegotiationError::InvalidRange`] when `min_version > max_version`.
    pub fn validate(&self, side: &'static str) -> Result<(), NegotiationError> {
        if self.min_version > self.max_version {
            return Err(NegotiationError::InvalidRange {
                side,
                min: self.min_version,
                max: self.max_version,
            });
        }
        Ok(())
    }
}

/// Parameters agreed upon by client and host after version and capability negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedSession {
    /// Highest mutually supported protocol version.
    pub version: ProtocolVersion,
    /// Intersection of client and host feature flags.
    pub active_features: FeatureFlags,
    /// Selected mutually supported video codec.
    pub codec: Codec,
}

/// Errors that prevent establishing a compatible Quickmote session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegotiationError {
    /// A peer advertised a version range where `min > max`.
    InvalidRange {
        /// Peer side label (`"client"` or `"host"`).
        side: &'static str,
        /// Advertised minimum protocol version.
        min: ProtocolVersion,
        /// Advertised maximum protocol version.
        max: ProtocolVersion,
    },
    /// Client's highest supported version is older than the host's minimum required version.
    ClientNeedsUpdate {
        /// Maximum protocol version supported by the client.
        client_max: ProtocolVersion,
        /// Minimum protocol version required by the host.
        host_min: ProtocolVersion,
    },
    /// Host's highest supported version is older than the client's minimum required version.
    HostNeedsUpdate {
        /// Minimum protocol version required by the client.
        client_min: ProtocolVersion,
        /// Maximum protocol version supported by the host.
        host_max: ProtocolVersion,
    },
    /// Client and host do not share any mutually supported video codec.
    NoCommonCodec {
        /// Codecs advertised by the client.
        client_codecs: Vec<Codec>,
        /// Codecs advertised by the host.
        host_codecs: Vec<Codec>,
    },
}

impl fmt::Display for NegotiationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange { side, min, max } => {
                write!(
                    f,
                    "invalid {side} protocol version range: min {min} exceeds max {max}"
                )
            }
            Self::ClientNeedsUpdate {
                client_max,
                host_min,
            } => write!(
                f,
                "protocol version mismatch: client supports up to {client_max}, host requires at least {host_min}; please update the client"
            ),
            Self::HostNeedsUpdate {
                client_min,
                host_max,
            } => write!(
                f,
                "protocol version mismatch: host supports up to {host_max}, client requires at least {client_min}; please update the host"
            ),
            Self::NoCommonCodec {
                client_codecs,
                host_codecs,
            } => write!(
                f,
                "no common video codec between client ({client_codecs:?}) and host ({host_codecs:?})"
            ),
        }
    }
}

impl std::error::Error for NegotiationError {}

/// Negotiates a shared [`NegotiatedSession`] from client and host offers.
///
/// Selects the highest overlapping [`ProtocolVersion`], intersects [`FeatureFlags`] so features
/// unavailable on either side are disabled cleanly, and chooses the first mutually supported
/// [`Codec`] in host preference order.
///
/// # Errors
///
/// Returns [`NegotiationError::InvalidRange`] if either offer has `min_version > max_version`,
/// [`NegotiationError::ClientNeedsUpdate`] or [`NegotiationError::HostNeedsUpdate`] when version
/// ranges do not overlap, or [`NegotiationError::NoCommonCodec`] when no codec is shared.
pub fn negotiate_session(
    client: &NegotiationOffer,
    host: &NegotiationOffer,
) -> Result<NegotiatedSession, NegotiationError> {
    client.validate("client")?;
    host.validate("host")?;

    if client.max_version < host.min_version {
        return Err(NegotiationError::ClientNeedsUpdate {
            client_max: client.max_version,
            host_min: host.min_version,
        });
    }
    if host.max_version < client.min_version {
        return Err(NegotiationError::HostNeedsUpdate {
            client_min: client.min_version,
            host_max: host.max_version,
        });
    }

    let version = client.max_version.min(host.max_version);
    let mut active_features = client.features.intersection(host.features);
    if !version.supports_apps() {
        active_features =
            FeatureFlags::from_bits(active_features.bits() & !FeatureFlags::V1_1_ONLY_MASK);
    }
    let codec = host
        .codecs
        .iter()
        .copied()
        .find(|codec| client.codecs.contains(codec))
        .ok_or_else(|| NegotiationError::NoCommonCodec {
            client_codecs: client.codecs.clone(),
            host_codecs: host.codecs.clone(),
        })?;

    Ok(NegotiatedSession {
        version,
        active_features,
        codec,
    })
}
