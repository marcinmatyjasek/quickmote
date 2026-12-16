//! QUIC transport kind and stream/datagram priority mapping for Quickmote traffic classes.

/// Underlying QUIC delivery mechanism used for a [`TrafficClass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportKind {
    /// Unreliable, unordered QUIC datagram (RFC 9221) with zero head-of-line blocking.
    Datagram,
    /// Reliable, ordered QUIC stream with per-stream priority scheduling.
    ReliableStream,
}

/// Logical traffic categories defined by the Quickmote QUIC priority model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrafficClass {
    /// High-frequency pointer position updates sent as unreliable datagrams (Highest priority).
    PointerPosition,
    /// Discrete keyboard/click input events sent on a reliable stream (Highest priority).
    InputEvents,
    /// Fragmented video Access Units sent as unreliable datagrams (High priority).
    VideoMedia,
    /// Session handshake, keyframe requests, and ping/pong on a reliable stream (High priority).
    SessionControl,
    /// Clipboard synchronization on a reliable stream (Normal priority).
    Clipboard,
    /// Background bulk file transfer on a reliable stream (Low priority).
    FileTransfer,
}

impl TrafficClass {
    /// Returns whether this traffic class uses unreliable QUIC datagrams or a reliable QUIC stream.
    #[must_use]
    pub const fn transport_kind(self) -> TransportKind {
        match self {
            Self::PointerPosition | Self::VideoMedia => TransportKind::Datagram,
            Self::InputEvents | Self::SessionControl | Self::Clipboard | Self::FileTransfer => {
                TransportKind::ReliableStream
            }
        }
    }

    /// Returns a coarse numeric priority rank where higher values represent higher priority.
    ///
    /// Enforces `PointerPosition == InputEvents > VideoMedia == SessionControl > Clipboard > FileTransfer`.
    #[must_use]
    pub const fn priority_rank(self) -> u8 {
        match self {
            Self::PointerPosition | Self::InputEvents => 40,
            Self::VideoMedia | Self::SessionControl => 30,
            Self::Clipboard => 20,
            Self::FileTransfer => 10,
        }
    }

    /// Returns the Quinn-compatible `i32` stream priority (higher = scheduled earlier) for
    /// reliable stream classes, or `None` for datagram classes.
    #[must_use]
    pub const fn quic_stream_priority(self) -> Option<i32> {
        match self {
            Self::InputEvents => Some(30),
            Self::SessionControl => Some(20),
            Self::Clipboard => Some(10),
            Self::FileTransfer => Some(0),
            Self::PointerPosition | Self::VideoMedia => None,
        }
    }

    /// Returns the 1-byte datagram channel prefix assigned to datagram classes, or `None` for
    /// reliable stream classes.
    #[must_use]
    pub const fn datagram_channel_id(self) -> Option<u8> {
        match self {
            Self::PointerPosition => Some(1),
            Self::VideoMedia => Some(2),
            Self::InputEvents | Self::SessionControl | Self::Clipboard | Self::FileTransfer => None,
        }
    }
}
