//! Negotiated v1.1+ wire framing for Seamless Apps: 4-byte QUIC stream preambles, per-window
//! video/pointer/audio datagrams, and independent multi-window frame reassembly.
//!
//! ## Channel 3 — Window Video Datagram Header (`WINDOW_VIDEO_DATAGRAM_HEADER_LEN = 70` bytes, big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 1    | `channel` (`WINDOW_VIDEO_DATAGRAM_CHANNEL = 3`) |
//! | 1..5   | 4    | `window_id` (`u32`) |
//! | 5..9   | 4    | `generation` (`u32`) |
//! | 9..17  | 8    | `frame_seq` (`u64`) |
//! | 17..19 | 2    | `frag_idx` (`u16`) |
//! | 19..21 | 2    | `frag_count` (`u16`) |
//! | 21     | 1    | `flags` (`u8`) |
//! | 22..24 | 2    | `encoded_w` (`u16`) |
//! | 24..26 | 2    | `encoded_h` (`u16`) |
//! | 26..28 | 2    | `content_w` (`u16`) |
//! | 28..30 | 2    | `content_h` (`u16`) |
//! | 30..32 | 2    | `scale_fp` (`u16`) |
//! | 32..36 | 4    | `geometry_epoch` (`u32`) |
//! | 36..44 | 8    | `capture_start_us` (`u64`) |
//! | 44..52 | 8    | `capture_done_us` (`u64`) |
//! | 52..60 | 8    | `encode_start_us` (`u64`) |
//! | 60..68 | 8    | `encode_done_us` (`u64`) |
//! | 68..70 | 2    | `payload_len` (`u16`) |
//! | 70..   | `payload_len` | Fragment payload slice |
//!
//! ## Channel 4 — Window Pointer Datagram (`WINDOW_POINTER_DATAGRAM_LEN = 38` bytes, big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 1    | `channel` (`WINDOW_POINTER_DATAGRAM_CHANNEL = 4`) |
//! | 1..5   | 4    | `window_id` (`u32`) |
//! | 5..9   | 4    | `generation` (`u32`) |
//! | 9..13  | 4    | `geometry_epoch` (`u32`) |
//! | 13     | 1    | `mode` (`0` = `Absolute`, `1` = `Relative`) |
//! | 14..18 | 4    | `x_or_dx` (`i32`) |
//! | 18..22 | 4    | `y_or_dy` (`i32`) |
//! | 22..30 | 8    | `sequence` (`u64`) |
//! | 30..38 | 8    | `client_ts_us` (`u64`) |
//!
//! ## Channel 5 — Audio Datagram (`AUDIO_DATAGRAM_HEADER_LEN = 24` bytes + payload, big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 1    | `channel` (`AUDIO_DATAGRAM_CHANNEL = 5`) |
//! | 1..5   | 4    | `stream_id` (`u32`) |
//! | 5..9   | 4    | `window_id` (`u32`) |
//! | 9..17  | 8    | `sequence` (`u64`) |
//! | 17..21 | 4    | `sample_rate_hz` (`u32`) |
//! | 21     | 1    | `channels` (`u8`, `1..=MAX_AUDIO_CHANNELS`) |
//! | 22..24 | 2    | `payload_len` (`u16`) |
//! | 24..   | `payload_len` | Audio payload bytes |

use std::collections::BTreeMap;

use quickmote_media::EncodedPacket;

use crate::error::ProtocolError;
use crate::reassembly::{
    DropReason, FrameReassembler, FrameReassemblerConfig, NackRequest, ReassembledFrame,
    ReassemblyOutput,
};
use crate::video_datagram::{
    fec_parity_count, fec_parity_group, packet_has_inline_param_sets, xor_slice_in_place,
    VideoDatagramHeader, FEC_BLOCK_DATA_FRAGMENTS, FLAG_FEC_PARITY, FLAG_HAS_PARAM_SETS,
    FLAG_KEYFRAME,
};

/// Exact byte length of a v1.1+ QUIC stream preamble tag.
pub const STREAM_PREAMBLE_LEN: usize = 4;

/// Datagram channel prefix byte assigned to v1.1+ per-window video media datagrams.
pub const WINDOW_VIDEO_DATAGRAM_CHANNEL: u8 = 3;

/// Fixed byte length of a channel-3 window video datagram header including the channel byte.
pub const WINDOW_VIDEO_DATAGRAM_HEADER_LEN: usize = 70;

/// Datagram channel prefix byte assigned to v1.1+ per-window pointer datagrams.
pub const WINDOW_POINTER_DATAGRAM_CHANNEL: u8 = 4;

/// Exact byte length of a channel-4 window pointer datagram including the channel byte.
pub const WINDOW_POINTER_DATAGRAM_LEN: usize = 38;

/// Datagram channel prefix byte assigned to v1.1+ low-latency application audio datagrams.
pub const AUDIO_DATAGRAM_CHANNEL: u8 = 5;

/// Fixed byte length of a channel-5 audio datagram header including the channel byte.
pub const AUDIO_DATAGRAM_HEADER_LEN: usize = 24;

/// Maximum permitted payload byte length inside a single [`AudioDatagram`].
pub const MAX_AUDIO_PAYLOAD_BYTES: usize = 4096;

/// Maximum permitted audio channel count inside a single [`AudioDatagram`].
pub const MAX_AUDIO_CHANNELS: u8 = 8;

const PREAMBLE_CONTROL: [u8; 4] = *b"QMSC";
const PREAMBLE_INPUT: [u8; 4] = *b"QMIN";
const PREAMBLE_CLIPBOARD: [u8; 4] = *b"QMCP";
const PREAMBLE_APPS_CONTROL: [u8; 4] = *b"QMAP";
const PREAMBLE_CATALOG_LOW_PRIORITY: [u8; 4] = *b"QMCT";
const PREAMBLE_FILE_TRANSFER: [u8; 4] = *b"QMFT";

/// 4-byte QUIC stream preamble identifying the logical stream type in v1.1+ multiplexed sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamPreamble {
    /// Core session control stream (`b"QMSC"`).
    Control,
    /// Reliable discrete input events stream (`b"QMIN"`).
    Input,
    /// Bidirectional clipboard synchronization stream (`b"QMCP"`).
    Clipboard,
    /// Seamless Apps window lifecycle and TLV control stream (`b"QMAP"`).
    AppsControl,
    /// Low-priority application catalog and icon transfer stream (`b"QMCT"`).
    CatalogLowPriority,
    /// Bulk file transfer stream (`b"QMFT"`).
    FileTransfer,
}

impl StreamPreamble {
    /// Returns the 4-byte ASCII wire tag for this stream preamble.
    #[must_use]
    pub const fn as_bytes(self) -> [u8; STREAM_PREAMBLE_LEN] {
        match self {
            Self::Control => PREAMBLE_CONTROL,
            Self::Input => PREAMBLE_INPUT,
            Self::Clipboard => PREAMBLE_CLIPBOARD,
            Self::AppsControl => PREAMBLE_APPS_CONTROL,
            Self::CatalogLowPriority => PREAMBLE_CATALOG_LOW_PRIORITY,
            Self::FileTransfer => PREAMBLE_FILE_TRANSFER,
        }
    }
}

/// Encodes a [`StreamPreamble`] into its fixed 4-byte wire tag.
#[must_use]
pub const fn encode_stream_preamble(preamble: StreamPreamble) -> [u8; STREAM_PREAMBLE_LEN] {
    preamble.as_bytes()
}

/// Decodes and validates a 4-byte QUIC stream preamble.
///
/// # Errors
///
/// Returns [`ProtocolError::TruncatedFrame`] if `bytes` has fewer than 4 bytes,
/// [`ProtocolError::TrailingBytes`] if `bytes` has more than 4 bytes, or
/// [`ProtocolError::InvalidStreamPreamble`] if the 4 bytes do not match a known preamble.
pub fn decode_stream_preamble(bytes: &[u8]) -> Result<StreamPreamble, ProtocolError> {
    if bytes.len() < STREAM_PREAMBLE_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: STREAM_PREAMBLE_LEN,
            actual: bytes.len(),
        });
    }
    if bytes.len() > STREAM_PREAMBLE_LEN {
        return Err(ProtocolError::TrailingBytes {
            count: bytes.len() - STREAM_PREAMBLE_LEN,
        });
    }

    let tag = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match tag {
        PREAMBLE_CONTROL => Ok(StreamPreamble::Control),
        PREAMBLE_INPUT => Ok(StreamPreamble::Input),
        PREAMBLE_CLIPBOARD => Ok(StreamPreamble::Clipboard),
        PREAMBLE_APPS_CONTROL => Ok(StreamPreamble::AppsControl),
        PREAMBLE_CATALOG_LOW_PRIORITY => Ok(StreamPreamble::CatalogLowPriority),
        PREAMBLE_FILE_TRANSFER => Ok(StreamPreamble::FileTransfer),
        other => Err(ProtocolError::InvalidStreamPreamble { bytes: other }),
    }
}

/// Window-specific framing metadata carried in every channel-3 window video datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowFrameMeta {
    /// Stable host-assigned seamless window identifier.
    pub window_id: u32,
    /// Monotonic window capture/encoder generation (incremented on resize/recreate).
    pub generation: u32,
    /// Encoded bitstream surface width in pixels (non-zero, `>= content_w`).
    pub encoded_w: u16,
    /// Encoded bitstream surface height in pixels (non-zero, `>= content_h`).
    pub encoded_h: u16,
    /// Visible cropped content width in pixels (non-zero, `<= encoded_w`).
    pub content_w: u16,
    /// Visible cropped content height in pixels (non-zero, `<= encoded_h`).
    pub content_h: u16,
    /// Fixed-point DPI/content scale factor (e.g. Q8.8: `256` = 1.0x).
    pub scale_fp: u16,
    /// Geometry epoch matching the latest window configure/resize state.
    pub geometry_epoch: u32,
}

impl WindowFrameMeta {
    const fn validate_dimensions(self) -> Result<(), ProtocolError> {
        validate_window_dimensions(
            self.encoded_w,
            self.encoded_h,
            self.content_w,
            self.content_h,
        )
    }
}

const fn validate_window_dimensions(
    encoded_w: u16,
    encoded_h: u16,
    content_w: u16,
    content_h: u16,
) -> Result<(), ProtocolError> {
    if encoded_w == 0
        || encoded_h == 0
        || content_w == 0
        || content_h == 0
        || content_w > encoded_w
        || content_h > encoded_h
    {
        return Err(ProtocolError::InvalidWindowDimensions {
            encoded_w,
            encoded_h,
            content_w,
            content_h,
        });
    }
    Ok(())
}

/// Parsed fixed-size header of a channel-3 per-window video datagram fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowVideoDatagramHeader {
    /// Stable host-assigned seamless window identifier.
    pub window_id: u32,
    /// Monotonic window capture/encoder generation.
    pub generation: u32,
    /// Monotonically increasing encoded frame sequence number within `(window_id, generation)`.
    pub frame_seq: u64,
    /// Zero-based fragment index within this frame (`0..frag_count`), or FEC parity group index
    /// when [`FLAG_FEC_PARITY`] is set.
    pub frag_idx: u16,
    /// Total number of data fragments comprising this frame (`>= 1`).
    pub frag_count: u16,
    /// Bitmask of frame-level flags (`FLAG_KEYFRAME`, `FLAG_HAS_PARAM_SETS`, `FLAG_FEC_PARITY`).
    pub flags: u8,
    /// Encoded bitstream surface width in pixels.
    pub encoded_w: u16,
    /// Encoded bitstream surface height in pixels.
    pub encoded_h: u16,
    /// Visible cropped content width in pixels.
    pub content_w: u16,
    /// Visible cropped content height in pixels.
    pub content_h: u16,
    /// Fixed-point DPI/content scale factor.
    pub scale_fp: u16,
    /// Geometry epoch matching the latest window configure/resize state.
    pub geometry_epoch: u32,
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

impl WindowVideoDatagramHeader {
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

    /// Returns `true` when [`FLAG_FEC_PARITY`] is set.
    #[must_use]
    pub const fn is_fec_parity(&self) -> bool {
        (self.flags & FLAG_FEC_PARITY) != 0
    }

    /// Extracts the [`WindowFrameMeta`] carried in this datagram header.
    #[must_use]
    pub const fn window_meta(&self) -> WindowFrameMeta {
        WindowFrameMeta {
            window_id: self.window_id,
            generation: self.generation,
            encoded_w: self.encoded_w,
            encoded_h: self.encoded_h,
            content_w: self.content_w,
            content_h: self.content_h,
            scale_fp: self.scale_fp,
            geometry_epoch: self.geometry_epoch,
        }
    }

    /// Projects frame-level fragmentation fields into a [`VideoDatagramHeader`] for reassembly.
    #[must_use]
    pub const fn to_video_header(&self) -> VideoDatagramHeader {
        VideoDatagramHeader {
            frame_seq: self.frame_seq,
            frag_idx: self.frag_idx,
            frag_count: self.frag_count,
            flags: self.flags,
            capture_start_us: self.capture_start_us,
            capture_done_us: self.capture_done_us,
            encode_start_us: self.encode_start_us,
            encode_done_us: self.encode_done_us,
            payload_len: self.payload_len,
        }
    }
}

/// Splits an [`EncodedPacket`] into MTU-bounded channel-3 QUIC window video datagrams.
///
/// Every returned datagram is `<= max_datagram_bytes` bytes and starts with
/// [`WINDOW_VIDEO_DATAGRAM_CHANNEL`] followed by the fixed 70-byte big-endian header and payload.
///
/// # Errors
///
/// Returns [`ProtocolError::InvalidWindowDimensions`] if any dimension is `0` or `content > encoded`,
/// [`ProtocolError::EmptyPayload`] if `packet.payload` is empty,
/// [`ProtocolError::InvalidMaxDatagramSize`] if `max_datagram_bytes <= WINDOW_VIDEO_DATAGRAM_HEADER_LEN`,
/// or [`ProtocolError::TooManyFragments`] if the packet requires more than `u16::MAX` fragments.
pub fn fragment_window_packet(
    meta: &WindowFrameMeta,
    packet: &EncodedPacket,
    max_datagram_bytes: usize,
) -> Result<Vec<Vec<u8>>, ProtocolError> {
    meta.validate_dimensions()?;
    if packet.payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if max_datagram_bytes <= WINDOW_VIDEO_DATAGRAM_HEADER_LEN {
        return Err(ProtocolError::InvalidMaxDatagramSize {
            max_datagram_bytes,
            min_required: WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 1,
        });
    }

    let max_chunk_bytes =
        (max_datagram_bytes - WINDOW_VIDEO_DATAGRAM_HEADER_LEN).min(usize::from(u16::MAX));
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
    if packet_has_inline_param_sets(packet) {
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

        let mut buf = Vec::with_capacity(WINDOW_VIDEO_DATAGRAM_HEADER_LEN + chunk.len());
        write_window_video_header(
            &mut buf,
            meta,
            packet,
            frag_idx,
            frag_count,
            flags,
            payload_len,
        );
        buf.extend_from_slice(chunk);
        datagrams.push(buf);
    }

    Ok(datagrams)
}

/// Splits an [`EncodedPacket`] into MTU-bounded channel-3 window video datagrams with block-wise
/// interleaved XOR FEC parity datagrams for multi-fragment frames.
///
/// # Errors
///
/// Returns [`ProtocolError::InvalidWindowDimensions`] if any dimension is `0` or `content > encoded`,
/// [`ProtocolError::EmptyPayload`] if `packet.payload` is empty,
/// [`ProtocolError::InvalidMaxDatagramSize`] if
/// `max_datagram_bytes <= WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 2`, or
/// [`ProtocolError::TooManyFragments`] if the packet requires more than `u16::MAX` fragments.
pub fn fragment_window_packet_with_fec(
    meta: &WindowFrameMeta,
    packet: &EncodedPacket,
    max_datagram_bytes: usize,
) -> Result<Vec<Vec<u8>>, ProtocolError> {
    meta.validate_dimensions()?;
    if packet.payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if max_datagram_bytes <= WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 2 {
        return Err(ProtocolError::InvalidMaxDatagramSize {
            max_datagram_bytes,
            min_required: WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 3,
        });
    }

    let max_chunk_bytes =
        (max_datagram_bytes - WINDOW_VIDEO_DATAGRAM_HEADER_LEN - 2).min(usize::from(u16::MAX) - 2);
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
    if packet_has_inline_param_sets(packet) {
        flags |= FLAG_HAS_PARAM_SETS;
    }

    let total_parity = fec_parity_count(fragment_count);
    let parity_flags = flags | FLAG_FEC_PARITY;
    let mut datagrams = Vec::with_capacity(fragment_count + total_parity);

    let block_size = if fragment_count < 6 {
        fragment_count.max(1)
    } else {
        FEC_BLOCK_DATA_FRAGMENTS
    };
    let mut next_parity_idx = 0usize;
    let mut xor_scratch = Vec::with_capacity(max_chunk_bytes);

    for block_start in (0..fragment_count).step_by(block_size) {
        let block_end = (block_start + block_size).min(fragment_count);
        for idx in block_start..block_end {
            let start = idx * max_chunk_bytes;
            let end = (start + max_chunk_bytes).min(packet.payload.len());
            let chunk = &packet.payload[start..end];
            let frag_idx = u16::try_from(idx).map_err(|_| ProtocolError::TooManyFragments {
                fragment_count,
                max_fragments: u16::MAX,
            })?;
            let payload_len =
                u16::try_from(chunk.len()).map_err(|_| ProtocolError::PayloadLengthMismatch {
                    declared: usize::from(u16::MAX),
                    actual: chunk.len(),
                })?;

            let mut buf = Vec::with_capacity(WINDOW_VIDEO_DATAGRAM_HEADER_LEN + chunk.len());
            write_window_video_header(
                &mut buf,
                meta,
                packet,
                frag_idx,
                frag_count,
                flags,
                payload_len,
            );
            buf.extend_from_slice(chunk);
            datagrams.push(buf);
        }

        while let Some(group) = fec_parity_group(fragment_count, next_parity_idx) {
            if group.block_start != block_start {
                break;
            }
            let mut max_len = 0usize;
            for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
                let start = idx * max_chunk_bytes;
                let end = (start + max_chunk_bytes).min(packet.payload.len());
                max_len = max_len.max(end - start);
            }

            let mut xor_len = 0u16;
            xor_scratch.clear();
            xor_scratch.resize(max_len, 0u8);
            for idx in (group.block_start + group.lane..group.block_end).step_by(group.stride) {
                let start = idx * max_chunk_bytes;
                let end = (start + max_chunk_bytes).min(packet.payload.len());
                let chunk = &packet.payload[start..end];
                let chunk_len = u16::try_from(chunk.len()).map_err(|_| {
                    ProtocolError::PayloadLengthMismatch {
                        declared: usize::from(u16::MAX),
                        actual: chunk.len(),
                    }
                })?;
                xor_len ^= chunk_len;
                xor_slice_in_place(&mut xor_scratch, chunk);
            }

            let parity_payload_len = 2 + max_len;
            let payload_len = u16::try_from(parity_payload_len).map_err(|_| {
                ProtocolError::PayloadLengthMismatch {
                    declared: usize::from(u16::MAX),
                    actual: parity_payload_len,
                }
            })?;
            let parity_idx =
                u16::try_from(next_parity_idx).map_err(|_| ProtocolError::TooManyFragments {
                    fragment_count,
                    max_fragments: u16::MAX,
                })?;

            let mut buf = Vec::with_capacity(WINDOW_VIDEO_DATAGRAM_HEADER_LEN + parity_payload_len);
            write_window_video_header(
                &mut buf,
                meta,
                packet,
                parity_idx,
                frag_count,
                parity_flags,
                payload_len,
            );
            buf.extend_from_slice(&xor_len.to_be_bytes());
            buf.extend_from_slice(&xor_scratch);
            datagrams.push(buf);
            next_parity_idx += 1;
        }
    }

    Ok(datagrams)
}

/// Parses and validates a single channel-3 per-window video datagram into its
/// [`WindowVideoDatagramHeader`] and borrowed payload slice.
///
/// # Errors
///
/// Returns [`ProtocolError::TruncatedFrame`] if shorter than
/// [`WINDOW_VIDEO_DATAGRAM_HEADER_LEN`] (or shorter than `WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 3`
/// for [`FLAG_FEC_PARITY`] datagrams), [`ProtocolError::InvalidDatagramChannel`] if the channel
/// byte is not [`WINDOW_VIDEO_DATAGRAM_CHANNEL`], [`ProtocolError::InvalidWindowDimensions`] if
/// any dimension is `0` or `content > encoded`, [`ProtocolError::InvalidFragmentIndex`] if
/// fragment indices or counts are invalid, [`ProtocolError::PayloadLengthMismatch`] if
/// `payload_len` does not match the remaining slice length, or [`ProtocolError::EmptyPayload`] if
/// `payload_len == 0`.
pub fn parse_window_video_datagram(
    bytes: &[u8],
) -> Result<(WindowVideoDatagramHeader, &[u8]), ProtocolError> {
    if bytes.is_empty() {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: WINDOW_VIDEO_DATAGRAM_HEADER_LEN,
            actual: 0,
        });
    }
    if bytes[0] != WINDOW_VIDEO_DATAGRAM_CHANNEL {
        return Err(ProtocolError::InvalidDatagramChannel {
            expected: WINDOW_VIDEO_DATAGRAM_CHANNEL,
            actual: bytes[0],
        });
    }
    if bytes.len() < WINDOW_VIDEO_DATAGRAM_HEADER_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: WINDOW_VIDEO_DATAGRAM_HEADER_LEN,
            actual: bytes.len(),
        });
    }

    let window_id = read_u32_be(bytes, 1);
    let generation = read_u32_be(bytes, 5);
    let frame_seq = read_u64_be(bytes, 9);
    let frag_idx = read_u16_be(bytes, 17);
    let frag_count = read_u16_be(bytes, 19);
    let flags = bytes[21];
    let encoded_w = read_u16_be(bytes, 22);
    let encoded_h = read_u16_be(bytes, 24);
    let content_w = read_u16_be(bytes, 26);
    let content_h = read_u16_be(bytes, 28);
    let scale_fp = read_u16_be(bytes, 30);
    let geometry_epoch = read_u32_be(bytes, 32);
    let capture_start_us = read_u64_be(bytes, 36);
    let capture_done_us = read_u64_be(bytes, 44);
    let encode_start_us = read_u64_be(bytes, 52);
    let encode_done_us = read_u64_be(bytes, 60);
    let payload_len = read_u16_be(bytes, 68);

    validate_window_dimensions(encoded_w, encoded_h, content_w, content_h)?;

    let is_fec_parity = (flags & FLAG_FEC_PARITY) != 0;
    if is_fec_parity {
        if fec_parity_group(usize::from(frag_count), usize::from(frag_idx)).is_none() {
            return Err(ProtocolError::InvalidFragmentIndex {
                frag_idx,
                frag_count,
            });
        }
    } else if frag_count == 0 || frag_idx >= frag_count {
        return Err(ProtocolError::InvalidFragmentIndex {
            frag_idx,
            frag_count,
        });
    }

    let remainder = &bytes[WINDOW_VIDEO_DATAGRAM_HEADER_LEN..];
    if usize::from(payload_len) != remainder.len() {
        return Err(ProtocolError::PayloadLengthMismatch {
            declared: usize::from(payload_len),
            actual: remainder.len(),
        });
    }
    if payload_len == 0 {
        return Err(ProtocolError::EmptyPayload);
    }
    if is_fec_parity && payload_len < 3 {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: WINDOW_VIDEO_DATAGRAM_HEADER_LEN + 3,
            actual: bytes.len(),
        });
    }

    let header = WindowVideoDatagramHeader {
        window_id,
        generation,
        frame_seq,
        frag_idx,
        frag_count,
        flags,
        encoded_w,
        encoded_h,
        content_w,
        content_h,
        scale_fp,
        geometry_epoch,
        capture_start_us,
        capture_done_us,
        encode_start_us,
        encode_done_us,
        payload_len,
    };

    Ok((header, remainder))
}

fn write_window_video_header(
    buf: &mut Vec<u8>,
    meta: &WindowFrameMeta,
    packet: &EncodedPacket,
    frag_idx: u16,
    frag_count: u16,
    flags: u8,
    payload_len: u16,
) {
    buf.push(WINDOW_VIDEO_DATAGRAM_CHANNEL);
    buf.extend_from_slice(&meta.window_id.to_be_bytes());
    buf.extend_from_slice(&meta.generation.to_be_bytes());
    buf.extend_from_slice(&packet.sequence.to_be_bytes());
    buf.extend_from_slice(&frag_idx.to_be_bytes());
    buf.extend_from_slice(&frag_count.to_be_bytes());
    buf.push(flags);
    buf.extend_from_slice(&meta.encoded_w.to_be_bytes());
    buf.extend_from_slice(&meta.encoded_h.to_be_bytes());
    buf.extend_from_slice(&meta.content_w.to_be_bytes());
    buf.extend_from_slice(&meta.content_h.to_be_bytes());
    buf.extend_from_slice(&meta.scale_fp.to_be_bytes());
    buf.extend_from_slice(&meta.geometry_epoch.to_be_bytes());
    buf.extend_from_slice(&packet.capture_start_us.to_be_bytes());
    buf.extend_from_slice(&packet.capture_done_us.to_be_bytes());
    buf.extend_from_slice(&packet.encode_start_us.to_be_bytes());
    buf.extend_from_slice(&packet.encode_done_us.to_be_bytes());
    buf.extend_from_slice(&payload_len.to_be_bytes());
}

/// Coordinate interpretation mode for [`WindowPointerDatagram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowPointerMode {
    /// Window-local absolute coordinates (`x_or_dx`, `y_or_dy`).
    Absolute,
    /// Relative pointer motion deltas (`x_or_dx`, `y_or_dy`).
    Relative,
}

/// Per-window absolute or relative pointer update transmitted on datagram channel 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPointerDatagram {
    /// Target seamless window identifier.
    pub window_id: u32,
    /// Target window generation.
    pub generation: u32,
    /// Geometry epoch against which coordinates were computed.
    pub geometry_epoch: u32,
    /// Coordinate interpretation mode ([`WindowPointerMode::Absolute`] or
    /// [`WindowPointerMode::Relative`]).
    pub mode: WindowPointerMode,
    /// Horizontal position (when `Absolute`) or delta (when `Relative`).
    pub x_or_dx: i32,
    /// Vertical position (when `Absolute`) or delta (when `Relative`).
    pub y_or_dy: i32,
    /// Monotonically increasing per-window pointer sample sequence number.
    pub sequence: u64,
    /// Client monotonic timestamp in microseconds when the pointer sample was captured.
    pub client_ts_us: u64,
}

/// Encodes a [`WindowPointerDatagram`] into its fixed 38-byte big-endian wire representation.
#[must_use]
pub fn encode_window_pointer_datagram(
    ptr: &WindowPointerDatagram,
) -> [u8; WINDOW_POINTER_DATAGRAM_LEN] {
    let mut buf = [0u8; WINDOW_POINTER_DATAGRAM_LEN];
    buf[0] = WINDOW_POINTER_DATAGRAM_CHANNEL;
    buf[1..5].copy_from_slice(&ptr.window_id.to_be_bytes());
    buf[5..9].copy_from_slice(&ptr.generation.to_be_bytes());
    buf[9..13].copy_from_slice(&ptr.geometry_epoch.to_be_bytes());
    buf[13] = match ptr.mode {
        WindowPointerMode::Absolute => 0,
        WindowPointerMode::Relative => 1,
    };
    buf[14..18].copy_from_slice(&ptr.x_or_dx.to_be_bytes());
    buf[18..22].copy_from_slice(&ptr.y_or_dy.to_be_bytes());
    buf[22..30].copy_from_slice(&ptr.sequence.to_be_bytes());
    buf[30..38].copy_from_slice(&ptr.client_ts_us.to_be_bytes());
    buf
}

/// Decodes and validates a fixed-length channel-4 window pointer datagram.
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `bytes` is empty,
/// [`ProtocolError::InvalidDatagramChannel`] if the channel byte is not
/// [`WINDOW_POINTER_DATAGRAM_CHANNEL`], [`ProtocolError::TruncatedFrame`] if shorter than
/// [`WINDOW_POINTER_DATAGRAM_LEN`], [`ProtocolError::TrailingBytes`] if longer than
/// [`WINDOW_POINTER_DATAGRAM_LEN`], or [`ProtocolError::InvalidTag`] if `mode` is invalid.
pub fn decode_window_pointer_datagram(
    bytes: &[u8],
) -> Result<WindowPointerDatagram, ProtocolError> {
    if bytes.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if bytes[0] != WINDOW_POINTER_DATAGRAM_CHANNEL {
        return Err(ProtocolError::InvalidDatagramChannel {
            expected: WINDOW_POINTER_DATAGRAM_CHANNEL,
            actual: bytes[0],
        });
    }
    if bytes.len() < WINDOW_POINTER_DATAGRAM_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: WINDOW_POINTER_DATAGRAM_LEN,
            actual: bytes.len(),
        });
    }
    if bytes.len() > WINDOW_POINTER_DATAGRAM_LEN {
        return Err(ProtocolError::TrailingBytes {
            count: bytes.len() - WINDOW_POINTER_DATAGRAM_LEN,
        });
    }

    let mode = match bytes[13] {
        0 => WindowPointerMode::Absolute,
        1 => WindowPointerMode::Relative,
        value => {
            return Err(ProtocolError::InvalidTag {
                kind: "window_pointer_mode",
                value,
            });
        }
    };

    Ok(WindowPointerDatagram {
        window_id: read_u32_be(bytes, 1),
        generation: read_u32_be(bytes, 5),
        geometry_epoch: read_u32_be(bytes, 9),
        mode,
        x_or_dx: read_i32_be(bytes, 14),
        y_or_dy: read_i32_be(bytes, 18),
        sequence: read_u64_be(bytes, 22),
        client_ts_us: read_u64_be(bytes, 30),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowPointerState {
    generation: u32,
    last_sequence: u64,
    dropped_out_of_order: u64,
}

/// Stateful per-window ordering filter for channel-4 [`WindowPointerDatagram`] samples.
///
/// Tracks independent monotonic sequences per `window_id` and automatically advances when a newer
/// `generation` arrives while dropping stale generations and out-of-order or duplicate samples.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowPointerOrderFilter {
    windows: BTreeMap<u32, WindowPointerState>,
    total_dropped: u64,
}

impl WindowPointerOrderFilter {
    /// Creates an empty [`WindowPointerOrderFilter`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            windows: BTreeMap::new(),
            total_dropped: 0,
        }
    }

    /// Evaluates `ptr` against the ordering state for `ptr.window_id`.
    ///
    /// Returns `true` for the first sample on a window, for any sample advancing `generation`, or
    /// for a sample with the current `generation` whose `sequence` is strictly greater than the
    /// highest accepted sequence for that window.
    pub fn accept(&mut self, ptr: &WindowPointerDatagram) -> bool {
        match self.windows.get_mut(&ptr.window_id) {
            None => {
                self.windows.insert(
                    ptr.window_id,
                    WindowPointerState {
                        generation: ptr.generation,
                        last_sequence: ptr.sequence,
                        dropped_out_of_order: 0,
                    },
                );
                true
            }
            Some(state) => {
                if ptr.generation > state.generation {
                    state.generation = ptr.generation;
                    state.last_sequence = ptr.sequence;
                    true
                } else if ptr.generation == state.generation && ptr.sequence > state.last_sequence {
                    state.last_sequence = ptr.sequence;
                    true
                } else {
                    state.dropped_out_of_order = state.dropped_out_of_order.saturating_add(1);
                    self.total_dropped = self.total_dropped.saturating_add(1);
                    false
                }
            }
        }
    }

    /// Returns the highest accepted sequence number for `window_id`, if any.
    #[must_use]
    pub fn last_sequence(&self, window_id: u32) -> Option<u64> {
        self.windows.get(&window_id).map(|s| s.last_sequence)
    }

    /// Returns the count of dropped samples for `window_id`.
    #[must_use]
    pub fn dropped_for_window(&self, window_id: u32) -> u64 {
        self.windows
            .get(&window_id)
            .map_or(0, |s| s.dropped_out_of_order)
    }

    /// Returns the total count of dropped out-of-order, duplicate, or stale-generation pointer
    /// samples across all windows.
    #[must_use]
    pub const fn dropped_out_of_order(&self) -> u64 {
        self.total_dropped
    }

    /// Removes ordering state for `window_id`, returning `true` if the window was tracked.
    pub fn remove_window(&mut self, window_id: u32) -> bool {
        self.windows.remove(&window_id).is_some()
    }
}

/// Low-latency application audio packet transmitted on datagram channel 5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDatagram {
    /// Logical audio stream identifier.
    pub stream_id: u32,
    /// Associated seamless window identifier (`0` if session-wide).
    pub window_id: u32,
    /// Monotonically increasing audio packet sequence number.
    pub sequence: u64,
    /// Sample rate in Hz (must be non-zero).
    pub sample_rate_hz: u32,
    /// Audio channel count (`1..=MAX_AUDIO_CHANNELS`).
    pub channels: u8,
    /// Encoded audio payload bytes (non-empty, `<= MAX_AUDIO_PAYLOAD_BYTES`).
    pub payload: Vec<u8>,
}

/// Encodes an [`AudioDatagram`] into its big-endian wire representation with leading channel byte
/// [`AUDIO_DATAGRAM_CHANNEL`].
///
/// # Errors
///
/// Returns [`ProtocolError::InvalidAudioConfig`] if `sample_rate_hz == 0` or `channels` is outside
/// `1..=MAX_AUDIO_CHANNELS`, [`ProtocolError::EmptyPayload`] if `payload` is empty, or
/// [`ProtocolError::FrameTooLarge`] if `payload.len() > MAX_AUDIO_PAYLOAD_BYTES`.
pub fn encode_audio_datagram(audio: &AudioDatagram) -> Result<Vec<u8>, ProtocolError> {
    validate_audio_config(audio.sample_rate_hz, audio.channels)?;
    if audio.payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if audio.payload.len() > MAX_AUDIO_PAYLOAD_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: audio.payload.len(),
            max_len: MAX_AUDIO_PAYLOAD_BYTES,
        });
    }
    let payload_len =
        u16::try_from(audio.payload.len()).map_err(|_| ProtocolError::FrameTooLarge {
            len: audio.payload.len(),
            max_len: MAX_AUDIO_PAYLOAD_BYTES,
        })?;

    let mut buf = Vec::with_capacity(AUDIO_DATAGRAM_HEADER_LEN + audio.payload.len());
    buf.push(AUDIO_DATAGRAM_CHANNEL);
    buf.extend_from_slice(&audio.stream_id.to_be_bytes());
    buf.extend_from_slice(&audio.window_id.to_be_bytes());
    buf.extend_from_slice(&audio.sequence.to_be_bytes());
    buf.extend_from_slice(&audio.sample_rate_hz.to_be_bytes());
    buf.push(audio.channels);
    buf.extend_from_slice(&payload_len.to_be_bytes());
    buf.extend_from_slice(&audio.payload);
    Ok(buf)
}

/// Decodes and validates a channel-5 [`AudioDatagram`].
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `bytes` is empty or `payload_len == 0`,
/// [`ProtocolError::InvalidDatagramChannel`] if the channel byte is not
/// [`AUDIO_DATAGRAM_CHANNEL`], [`ProtocolError::TruncatedFrame`] if shorter than
/// [`AUDIO_DATAGRAM_HEADER_LEN`], [`ProtocolError::InvalidAudioConfig`] if `sample_rate_hz == 0`
/// or `channels` is outside `1..=MAX_AUDIO_CHANNELS`, [`ProtocolError::FrameTooLarge`] if
/// `payload_len > MAX_AUDIO_PAYLOAD_BYTES`, or [`ProtocolError::PayloadLengthMismatch`] if
/// `payload_len` does not match the remaining bytes.
pub fn decode_audio_datagram(bytes: &[u8]) -> Result<AudioDatagram, ProtocolError> {
    if bytes.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if bytes[0] != AUDIO_DATAGRAM_CHANNEL {
        return Err(ProtocolError::InvalidDatagramChannel {
            expected: AUDIO_DATAGRAM_CHANNEL,
            actual: bytes[0],
        });
    }
    if bytes.len() < AUDIO_DATAGRAM_HEADER_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: AUDIO_DATAGRAM_HEADER_LEN,
            actual: bytes.len(),
        });
    }

    let stream_id = read_u32_be(bytes, 1);
    let window_id = read_u32_be(bytes, 5);
    let sequence = read_u64_be(bytes, 9);
    let sample_rate_hz = read_u32_be(bytes, 17);
    let channels = bytes[21];
    let payload_len = usize::from(read_u16_be(bytes, 22));

    validate_audio_config(sample_rate_hz, channels)?;
    if payload_len == 0 {
        return Err(ProtocolError::EmptyPayload);
    }
    if payload_len > MAX_AUDIO_PAYLOAD_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_AUDIO_PAYLOAD_BYTES,
        });
    }

    let remainder = &bytes[AUDIO_DATAGRAM_HEADER_LEN..];
    if remainder.len() != payload_len {
        return Err(ProtocolError::PayloadLengthMismatch {
            declared: payload_len,
            actual: remainder.len(),
        });
    }

    Ok(AudioDatagram {
        stream_id,
        window_id,
        sequence,
        sample_rate_hz,
        channels,
        payload: remainder.to_vec(),
    })
}

const fn validate_audio_config(sample_rate_hz: u32, channels: u8) -> Result<(), ProtocolError> {
    if sample_rate_hz == 0 || channels == 0 || channels > MAX_AUDIO_CHANNELS {
        return Err(ProtocolError::InvalidAudioConfig {
            sample_rate_hz,
            channels,
        });
    }
    Ok(())
}

/// Complete video Access Unit reassembled for a specific seamless window and generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReassembledWindowFrame {
    /// Window metadata carried on the wire header for this frame.
    pub meta: WindowFrameMeta,
    /// Reassembled encoded frame payload and timing metadata.
    pub frame: ReassembledFrame,
}

/// Output produced by [`MultiWindowReassembler`] for a single `(window_id, generation)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowReassemblyOutput {
    /// Target window identifier for this reassembly result.
    pub window_id: u32,
    /// Target window generation for this reassembly result.
    pub generation: u32,
    /// Complete window frames ready for immediate decoding in ascending decode order.
    pub ready_frames: Vec<ReassembledWindowFrame>,
    /// Dropped frame sequence numbers paired with the reason each frame was dropped.
    pub dropped: Vec<(u64, DropReason)>,
    /// `true` when the caller should send a `WindowKeyframeRequest` for this
    /// `(window_id, generation)`.
    pub request_keyframe: bool,
    /// `true` when the pushed datagram belonged to an older generation than the active generation
    /// registered for `window_id` and was dropped.
    pub stale_generation_dropped: bool,
}

/// Selective retransmission request scoped to a single seamless window and generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowNackRequest {
    /// Target seamless window identifier.
    pub window_id: u32,
    /// Active generation of the window.
    pub generation: u32,
    /// Underlying frame sequence and missing fragment indices.
    pub nack: NackRequest,
}

#[derive(Debug)]
struct WindowReassemblyEntry {
    reassembler: FrameReassembler,
    frame_meta: BTreeMap<u64, WindowFrameMeta>,
}

impl WindowReassemblyEntry {
    fn new(config: FrameReassemblerConfig) -> Self {
        Self {
            reassembler: FrameReassembler::new(config),
            frame_meta: BTreeMap::new(),
        }
    }

    fn convert_output(
        &mut self,
        window_id: u32,
        generation: u32,
        fallback_meta: Option<WindowFrameMeta>,
        output: ReassemblyOutput,
    ) -> WindowReassemblyOutput {
        for &(seq, reason) in &output.dropped {
            if reason != DropReason::DuplicateOrLate {
                self.frame_meta.remove(&seq);
            }
        }

        let mut ready_frames = Vec::with_capacity(output.ready_frames.len());
        for frame in output.ready_frames {
            if let Some(meta) = self.frame_meta.remove(&frame.sequence).or(fallback_meta) {
                ready_frames.push(ReassembledWindowFrame { meta, frame });
            }
        }

        if let Some(last_seq) = self.reassembler.last_delivered_sequence() {
            self.frame_meta.retain(|&seq, _| seq > last_seq);
        }

        WindowReassemblyOutput {
            window_id,
            generation,
            ready_frames,
            dropped: output.dropped,
            request_keyframe: output.request_keyframe,
            stale_generation_dropped: false,
        }
    }
}

/// Manages independent [`FrameReassembler`] instances keyed by `(window_id, generation)`.
///
/// Packet loss, expiry, or keyframe recovery on one window never sets `awaiting_keyframe` on any
/// other window. Once a newer generation is registered or observed for `window_id`, datagrams
/// carrying older generations are dropped cleanly.
#[derive(Debug)]
pub struct MultiWindowReassembler {
    default_config: FrameReassemblerConfig,
    active_generations: BTreeMap<u32, u32>,
    windows: BTreeMap<(u32, u32), WindowReassemblyEntry>,
}

impl MultiWindowReassembler {
    /// Creates a new [`MultiWindowReassembler`] using `default_config` for each window instance.
    #[must_use]
    pub const fn new(default_config: FrameReassemblerConfig) -> Self {
        Self {
            default_config,
            active_generations: BTreeMap::new(),
            windows: BTreeMap::new(),
        }
    }

    /// Registers or advances the active `generation` for `window_id`.
    ///
    /// Returns `false` and makes no changes if a strictly newer generation is already active for
    /// `window_id`. When `generation` advances, any older generation's reassembler state for
    /// `window_id` is discarded and a fresh reassembler is initialized in `awaiting_keyframe`
    /// mode.
    pub fn register_window(&mut self, window_id: u32, generation: u32) -> bool {
        if let Some(&current_gen) = self.active_generations.get(&window_id) {
            if generation < current_gen {
                return false;
            }
            if generation == current_gen {
                self.windows
                    .entry((window_id, generation))
                    .or_insert_with(|| WindowReassemblyEntry::new(self.default_config));
                return true;
            }
            self.windows.remove(&(window_id, current_gen));
        }

        self.active_generations.insert(window_id, generation);
        self.windows.insert(
            (window_id, generation),
            WindowReassemblyEntry::new(self.default_config),
        );
        true
    }

    /// Removes all reassembly state for `window_id`, returning `true` if the window existed.
    pub fn remove_window(&mut self, window_id: u32) -> bool {
        let Some(active_gen) = self.active_generations.remove(&window_id) else {
            return false;
        };
        self.windows.remove(&(window_id, active_gen));
        true
    }

    /// Returns all currently active `(window_id, generation)` pairs in ascending order.
    #[must_use]
    pub fn active_windows(&self) -> Vec<(u32, u32)> {
        self.windows.keys().copied().collect()
    }

    /// Returns the currently active generation for `window_id`, if registered.
    #[must_use]
    pub fn active_generation(&self, window_id: u32) -> Option<u32> {
        self.active_generations.get(&window_id).copied()
    }

    /// Returns whether the active reassembler for `window_id` is awaiting a keyframe.
    #[must_use]
    pub fn is_awaiting_keyframe(&self, window_id: u32) -> Option<bool> {
        let gen = *self.active_generations.get(&window_id)?;
        self.windows
            .get(&(window_id, gen))
            .map(|entry| entry.reassembler.is_awaiting_keyframe())
    }

    /// Returns the most recently delivered frame sequence for the active generation of
    /// `window_id`.
    #[must_use]
    pub fn last_delivered_sequence(&self, window_id: u32) -> Option<u64> {
        let gen = *self.active_generations.get(&window_id)?;
        self.windows
            .get(&(window_id, gen))
            .and_then(|entry| entry.reassembler.last_delivered_sequence())
    }

    /// Returns a read-only reference to the active [`FrameReassembler`] for `window_id`.
    #[must_use]
    pub fn window_reassembler(&self, window_id: u32) -> Option<&FrameReassembler> {
        let gen = *self.active_generations.get(&window_id)?;
        self.windows
            .get(&(window_id, gen))
            .map(|entry| &entry.reassembler)
    }

    /// Dynamically updates `max_frame_age_us` for all current and future window reassemblers.
    pub fn set_max_frame_age_us(&mut self, max_frame_age_us: u64) {
        self.default_config.max_frame_age_us = max_frame_age_us.max(1_000);
        for entry in self.windows.values_mut() {
            entry.reassembler.set_max_frame_age_us(max_frame_age_us);
        }
    }

    /// Returns the minimum expiry delay across all active windows at `now_us`.
    #[must_use]
    pub fn next_expiry_delay_us(&self, now_us: u64) -> Option<u64> {
        self.windows
            .values()
            .filter_map(|entry| entry.reassembler.next_expiry_delay_us(now_us))
            .min()
    }

    /// Feeds one raw channel-3 window video datagram received at monotonic timestamp `now_us`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if the datagram fails wire parsing or if two fragments for the
    /// same `(window_id, generation, frame_seq)` disagree on frame or window metadata.
    pub fn push_datagram(
        &mut self,
        bytes: &[u8],
        now_us: u64,
    ) -> Result<WindowReassemblyOutput, ProtocolError> {
        let (header, slice) = parse_window_video_datagram(bytes)?;
        let window_id = header.window_id;
        let generation = header.generation;

        if let Some(&active_gen) = self.active_generations.get(&window_id) {
            if generation < active_gen {
                return Ok(WindowReassemblyOutput {
                    window_id,
                    generation,
                    ready_frames: Vec::new(),
                    dropped: if header.is_fec_parity() {
                        Vec::new()
                    } else {
                        vec![(header.frame_seq, DropReason::DuplicateOrLate)]
                    },
                    request_keyframe: false,
                    stale_generation_dropped: true,
                });
            }
            if generation > active_gen {
                self.windows.remove(&(window_id, active_gen));
                self.active_generations.insert(window_id, generation);
            }
        } else {
            self.active_generations.insert(window_id, generation);
        }

        let default_config = self.default_config;
        let entry = self
            .windows
            .entry((window_id, generation))
            .or_insert_with(|| WindowReassemblyEntry::new(default_config));

        let meta = header.window_meta();
        if let Some(&existing_meta) = entry.frame_meta.get(&header.frame_seq) {
            if existing_meta != meta {
                return Err(ProtocolError::InconsistentFragmentMetadata {
                    frame_seq: header.frame_seq,
                    reason: "window frame metadata mismatch across fragments",
                });
            }
        }

        let video_header = header.to_video_header();
        let output = entry
            .reassembler
            .push_parsed_datagram(video_header, slice, now_us)?;

        let frame_still_inflight = output
            .ready_frames
            .iter()
            .all(|f| f.sequence != header.frame_seq)
            && output.dropped.iter().all(|&(s, _)| s != header.frame_seq);
        if frame_still_inflight
            && (!header.is_fec_parity() || entry.frame_meta.contains_key(&header.frame_seq))
        {
            entry.frame_meta.entry(header.frame_seq).or_insert(meta);
        }

        Ok(entry.convert_output(window_id, generation, Some(meta), output))
    }

    /// Expires stale in-flight frames across all active windows independently.
    ///
    /// Returns outputs only for windows that dropped frames or requested a keyframe.
    pub fn expire_stale(&mut self, now_us: u64) -> Vec<WindowReassemblyOutput> {
        let mut results = Vec::new();
        for (&(window_id, generation), entry) in &mut self.windows {
            let output = entry.reassembler.expire_stale(now_us);
            if !output.dropped.is_empty()
                || output.request_keyframe
                || !output.ready_frames.is_empty()
            {
                results.push(entry.convert_output(window_id, generation, None, output));
            }
        }
        results
    }

    /// Expires stale in-flight frames for a single `window_id`.
    pub fn expire_window(&mut self, window_id: u32, now_us: u64) -> Option<WindowReassemblyOutput> {
        let generation = *self.active_generations.get(&window_id)?;
        let entry = self.windows.get_mut(&(window_id, generation))?;
        let output = entry.reassembler.expire_stale(now_us);
        Some(entry.convert_output(window_id, generation, None, output))
    }

    /// Collects per-window NACK requests across all active windows using default RTT estimation.
    pub fn collect_nacks(&mut self, now_us: u64, min_gap_age_us: u64) -> Vec<WindowNackRequest> {
        let mut requests = Vec::new();
        for (&(window_id, generation), entry) in &mut self.windows {
            for nack in entry.reassembler.collect_nacks(now_us, min_gap_age_us) {
                requests.push(WindowNackRequest {
                    window_id,
                    generation,
                    nack,
                });
            }
        }
        requests
    }

    /// Collects per-window NACK requests across all active windows using the observed `rtt_us`.
    pub fn collect_nacks_with_rtt(
        &mut self,
        now_us: u64,
        min_gap_age_us: u64,
        rtt_us: u64,
    ) -> Vec<WindowNackRequest> {
        let mut requests = Vec::new();
        for (&(window_id, generation), entry) in &mut self.windows {
            for nack in entry
                .reassembler
                .collect_nacks_with_rtt(now_us, min_gap_age_us, rtt_us)
            {
                requests.push(WindowNackRequest {
                    window_id,
                    generation,
                    nack,
                });
            }
        }
        requests
    }
}

fn read_u16_be(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_i32_be(bytes: &[u8], offset: usize) -> i32 {
    i32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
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
