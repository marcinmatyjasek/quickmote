//! Wire framing, parsing, and reassembly error types.

use std::fmt;

/// Errors returned while encoding, decoding, fragmenting, or reassembling Quickmote wire units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    /// Input buffer ended before all required bytes were available.
    TruncatedFrame {
        /// Minimum byte count required to parse the field or frame.
        expected_at_least: usize,
        /// Actual byte count available.
        actual: usize,
    },
    /// Buffer contained unconsumed bytes after the end of a parsed frame or payload.
    TrailingBytes {
        /// Number of unexpected trailing bytes.
        count: usize,
    },
    /// Encoded or declared frame payload exceeds the protocol safety bound.
    FrameTooLarge {
        /// Declared or encoded byte length.
        len: usize,
        /// Maximum allowed byte length.
        max_len: usize,
    },
    /// Payload was empty where at least one byte is required.
    EmptyPayload,
    /// Enum discriminant, boolean byte, or message type tag was outside the defined set.
    InvalidTag {
        /// Name of the field or enum being parsed.
        kind: &'static str,
        /// Unrecognized raw wire byte.
        value: u8,
    },
    /// String field did not contain valid UTF-8.
    InvalidUtf8 {
        /// Name of the string field.
        field: &'static str,
    },
    /// Variable-length field exceeded its wire length-prefix capacity.
    FieldTooLarge {
        /// Name of the field.
        field: &'static str,
        /// Actual length of the field.
        len: usize,
        /// Maximum representable length.
        max_len: usize,
    },
    /// Datagram carried an unexpected channel prefix byte.
    InvalidDatagramChannel {
        /// Expected channel identifier.
        expected: u8,
        /// Actual channel identifier observed on the wire.
        actual: u8,
    },
    /// Configured maximum datagram size is too small to carry the fixed header and payload.
    InvalidMaxDatagramSize {
        /// Caller-provided maximum datagram size in bytes.
        max_datagram_bytes: usize,
        /// Minimum valid datagram size in bytes.
        min_required: usize,
    },
    /// Encoded packet requires more fragments than the 16-bit fragment counter can represent.
    TooManyFragments {
        /// Required fragment count.
        fragment_count: usize,
        /// Maximum representable fragment count (`u16::MAX`).
        max_fragments: u16,
    },
    /// Datagram fragment index or count violated `frag_count >= 1` and `frag_idx < frag_count`.
    InvalidFragmentIndex {
        /// Zero-based fragment index from the header.
        frag_idx: u16,
        /// Total fragment count from the header.
        frag_count: u16,
    },
    /// Declared payload length did not match the remaining datagram byte count.
    PayloadLengthMismatch {
        /// Byte count declared in the wire header.
        declared: usize,
        /// Actual remaining byte count in the datagram.
        actual: usize,
    },
    /// Two fragments for the same `frame_seq` disagreed on frame-level header fields.
    InconsistentFragmentMetadata {
        /// Sequence number of the conflicting frame.
        frame_seq: u64,
        /// Description of the mismatch.
        reason: &'static str,
    },
    /// Touchpad contact slot index was outside `0..max_slots`.
    InvalidTouchpadSlot {
        /// Out-of-range slot index.
        slot: u8,
        /// Exclusive upper bound on valid slot indices.
        max_slots: usize,
    },
    /// Touchpad frame contained more than one contact using the same slot index.
    DuplicateTouchpadSlot {
        /// Repeated slot index.
        slot: u8,
    },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedFrame {
                expected_at_least,
                actual,
            } => write!(
                f,
                "truncated protocol frame: expected at least {expected_at_least} bytes, got {actual}"
            ),
            Self::TrailingBytes { count } => {
                write!(f, "protocol frame contains {count} unexpected trailing bytes")
            }
            Self::FrameTooLarge { len, max_len } => {
                write!(
                    f,
                    "protocol frame payload length {len} exceeds maximum {max_len} bytes"
                )
            }
            Self::EmptyPayload => f.write_str("protocol payload must not be empty"),
            Self::InvalidTag { kind, value } => {
                write!(f, "invalid {kind} wire tag: {value}")
            }
            Self::InvalidUtf8 { field } => {
                write!(f, "invalid UTF-8 sequence in control field `{field}`")
            }
            Self::FieldTooLarge {
                field,
                len,
                max_len,
            } => write!(
                f,
                "control field `{field}` length {len} exceeds maximum {max_len}"
            ),
            Self::InvalidDatagramChannel { expected, actual } => write!(
                f,
                "invalid datagram channel: expected {expected}, got {actual}"
            ),
            Self::InvalidMaxDatagramSize {
                max_datagram_bytes,
                min_required,
            } => write!(
                f,
                "max_datagram_bytes ({max_datagram_bytes}) must be at least {min_required}"
            ),
            Self::TooManyFragments {
                fragment_count,
                max_fragments,
            } => write!(
                f,
                "packet requires {fragment_count} fragments, exceeding maximum {max_fragments}"
            ),
            Self::InvalidFragmentIndex {
                frag_idx,
                frag_count,
            } => write!(
                f,
                "invalid fragment index {frag_idx} for fragment count {frag_count}"
            ),
            Self::PayloadLengthMismatch { declared, actual } => write!(
                f,
                "datagram payload length mismatch: header declared {declared} bytes, got {actual}"
            ),
            Self::InconsistentFragmentMetadata { frame_seq, reason } => write!(
                f,
                "inconsistent fragment metadata for frame {frame_seq}: {reason}"
            ),
            Self::InvalidTouchpadSlot { slot, max_slots } => write!(
                f,
                "invalid touchpad slot {slot}: must be less than {max_slots}"
            ),
            Self::DuplicateTouchpadSlot { slot } => {
                write!(f, "duplicate touchpad slot {slot} in the same frame")
            }
        }
    }
}

impl std::error::Error for ProtocolError {}
