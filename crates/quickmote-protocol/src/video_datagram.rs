//! Fixed-header video datagram fragmentation and parsing for QUIC `VideoMedia` datagrams.
//!
//! ## Wire Layout (`VIDEO_DATAGRAM_HEADER_LEN = 48` bytes, big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 1    | `channel` (`VIDEO_DATAGRAM_CHANNEL = 2`) |
//! | 1..9   | 8    | `frame_seq` (`u64`) |
//! | 9..11  | 2    | `frag_idx` (`u16`) |
//! | 11..13 | 2    | `frag_count` (`u16`) |
//! | 13     | 1    | `flags` (`u8`) |
//! | 14..22 | 8    | `capture_start_us` (`u64`) |
//! | 22..30 | 8    | `capture_done_us` (`u64`) |
//! | 30..38 | 8    | `encode_start_us` (`u64`) |
//! | 38..46 | 8    | `encode_done_us` (`u64`) |
//! | 46..48 | 2    | `payload_len` (`u16`) |
//! | 48..   | `payload_len` | Fragment payload slice |

use quickmote_media::{contains_parameter_sets, Codec, EncodedPacket};

use crate::error::ProtocolError;

/// Datagram channel prefix byte assigned to `TrafficClass::VideoMedia`.
pub const VIDEO_DATAGRAM_CHANNEL: u8 = 2;

/// Fixed byte length of a video datagram header including the leading channel prefix byte.
pub const VIDEO_DATAGRAM_HEADER_LEN: usize = 48;

/// Header flag indicating the frame is an IDR keyframe.
pub const FLAG_KEYFRAME: u8 = 0x01;

/// Header flag indicating the frame payload carries inline codec parameter sets (SPS + PPS).
pub const FLAG_HAS_PARAM_SETS: u8 = 0x02;

/// Parsed fixed-size header of a single Quickmote video datagram fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoDatagramHeader {
    /// Monotonically increasing encoded frame sequence number.
    pub frame_seq: u64,
    /// Zero-based fragment index within this frame (`0..frag_count`).
    pub frag_idx: u16,
    /// Total number of fragments comprising this frame (`>= 1`).
    pub frag_count: u16,
    /// Bitmask of frame-level flags (`FLAG_KEYFRAME`, `FLAG_HAS_PARAM_SETS`).
    pub flags: u8,
    /// Monotonic capture-start timestamp in microseconds.
    pub capture_start_us: u64,
    /// Monotonic capture-done timestamp in microseconds.
    pub capture_done_us: u64,
    /// Monotonic encode-start timestamp in microseconds.
    pub encode_start_us: u64,
    /// Monotonic encode-done timestamp in microseconds.
    pub encode_done_us: u64,
    /// Exact byte length of the payload slice following this header.
    pub payload_len: u16,
}

impl VideoDatagramHeader {
    /// Returns `true` when [`FLAG_KEYFRAME`] is set.
    #[must_use]
    pub const fn is_keyframe(&self) -> bool {
        (self.flags & FLAG_KEYFRAME) != 0
    }

    /// Returns `true` when [`FLAG_HAS_PARAM_SETS`] is set.
    #[must_use]
    pub const fn has_param_sets(&self) -> bool {
        (self.flags & FLAG_HAS_PARAM_SETS) != 0
    }
}

/// Splits an [`EncodedPacket`] into MTU-bounded QUIC video datagrams.
///
/// Every returned datagram is `<= max_datagram_bytes` bytes and starts with
/// [`VIDEO_DATAGRAM_CHANNEL`] followed by the fixed 48-byte big-endian header and fragment bytes.
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `packet.payload` is empty,
/// [`ProtocolError::InvalidMaxDatagramSize`] if `max_datagram_bytes <= VIDEO_DATAGRAM_HEADER_LEN`,
/// or [`ProtocolError::TooManyFragments`] if the packet would require more than `u16::MAX`
/// fragments.
pub fn fragment_encoded_packet(
    packet: &EncodedPacket,
    max_datagram_bytes: usize,
) -> Result<Vec<Vec<u8>>, ProtocolError> {
    if packet.payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if max_datagram_bytes <= VIDEO_DATAGRAM_HEADER_LEN {
        return Err(ProtocolError::InvalidMaxDatagramSize {
            max_datagram_bytes,
            min_required: VIDEO_DATAGRAM_HEADER_LEN + 1,
        });
    }

    let max_chunk_bytes =
        (max_datagram_bytes - VIDEO_DATAGRAM_HEADER_LEN).min(usize::from(u16::MAX));
    let fragment_count = packet.payload.len().div_ceil(max_chunk_bytes);
    let frag_count =
        u16::try_from(fragment_count).map_err(|_| ProtocolError::TooManyFragments {
            fragment_count,
            max_fragments: u16::MAX,
        })?;

    let mut flags = 0u8;
    if packet.is_keyframe {
        flags |= FLAG_KEYFRAME;
    }
    if packet.codec == Codec::H264 && contains_parameter_sets(&packet.payload) {
        flags |= FLAG_HAS_PARAM_SETS;
    }

    let mut datagrams = Vec::with_capacity(fragment_count);
    for (idx, chunk) in packet.payload.chunks(max_chunk_bytes).enumerate() {
        let frag_idx = u16::try_from(idx).map_err(|_| ProtocolError::TooManyFragments {
            fragment_count,
            max_fragments: u16::MAX,
        })?;
        let payload_len =
            u16::try_from(chunk.len()).map_err(|_| ProtocolError::PayloadLengthMismatch {
                declared: usize::from(u16::MAX),
                actual: chunk.len(),
            })?;

        let mut buf = Vec::with_capacity(VIDEO_DATAGRAM_HEADER_LEN + chunk.len());
        buf.push(VIDEO_DATAGRAM_CHANNEL);
        buf.extend_from_slice(&packet.sequence.to_be_bytes());
        buf.extend_from_slice(&frag_idx.to_be_bytes());
        buf.extend_from_slice(&frag_count.to_be_bytes());
        buf.push(flags);
        buf.extend_from_slice(&packet.capture_start_us.to_be_bytes());
        buf.extend_from_slice(&packet.capture_done_us.to_be_bytes());
        buf.extend_from_slice(&packet.encode_start_us.to_be_bytes());
        buf.extend_from_slice(&packet.encode_done_us.to_be_bytes());
        buf.extend_from_slice(&payload_len.to_be_bytes());
        buf.extend_from_slice(chunk);
        datagrams.push(buf);
    }

    Ok(datagrams)
}

/// Parses and validates a single Quickmote video datagram into its [`VideoDatagramHeader`] and
/// borrowed payload slice.
///
/// # Errors
///
/// Returns [`ProtocolError::TruncatedFrame`] if the buffer is shorter than
/// [`VIDEO_DATAGRAM_HEADER_LEN`], [`ProtocolError::InvalidDatagramChannel`] if the channel byte is
/// not [`VIDEO_DATAGRAM_CHANNEL`], [`ProtocolError::InvalidFragmentIndex`] if `frag_count == 0` or
/// `frag_idx >= frag_count`, [`ProtocolError::PayloadLengthMismatch`] if `payload_len` does not
/// match the remaining slice length, or [`ProtocolError::EmptyPayload`] if `payload_len == 0`.
pub fn parse_video_datagram(bytes: &[u8]) -> Result<(VideoDatagramHeader, &[u8]), ProtocolError> {
    if bytes.is_empty() {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: VIDEO_DATAGRAM_HEADER_LEN,
            actual: 0,
        });
    }
    if bytes[0] != VIDEO_DATAGRAM_CHANNEL {
        return Err(ProtocolError::InvalidDatagramChannel {
            expected: VIDEO_DATAGRAM_CHANNEL,
            actual: bytes[0],
        });
    }
    if bytes.len() < VIDEO_DATAGRAM_HEADER_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: VIDEO_DATAGRAM_HEADER_LEN,
            actual: bytes.len(),
        });
    }

    let frame_seq = read_u64_be(bytes, 1);
    let frag_idx = read_u16_be(bytes, 9);
    let frag_count = read_u16_be(bytes, 11);
    let flags = bytes[13];
    let capture_start_us = read_u64_be(bytes, 14);
    let capture_done_us = read_u64_be(bytes, 22);
    let encode_start_us = read_u64_be(bytes, 30);
    let encode_done_us = read_u64_be(bytes, 38);
    let payload_len = read_u16_be(bytes, 46);

    if frag_count == 0 || frag_idx >= frag_count {
        return Err(ProtocolError::InvalidFragmentIndex {
            frag_idx,
            frag_count,
        });
    }

    let remainder = &bytes[VIDEO_DATAGRAM_HEADER_LEN..];
    if usize::from(payload_len) != remainder.len() {
        return Err(ProtocolError::PayloadLengthMismatch {
            declared: usize::from(payload_len),
            actual: remainder.len(),
        });
    }
    if payload_len == 0 {
        return Err(ProtocolError::EmptyPayload);
    }

    let header = VideoDatagramHeader {
        frame_seq,
        frag_idx,
        frag_count,
        flags,
        capture_start_us,
        capture_done_us,
        encode_start_us,
        encode_done_us,
        payload_len,
    };

    Ok((header, remainder))
}

fn read_u16_be(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u64_be(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}
