//! Deterministic big-endian length-prefixed framing for the reliable Session Control stream.

use quickmote_media::{Codec, EncoderBackendKind};

use crate::error::ProtocolError;
use crate::version::{FeatureFlags, NegotiatedSession, NegotiationOffer, ProtocolVersion};

/// Maximum permitted byte length of a single control message payload (excluding the 4-byte length prefix).
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 64 * 1024;

/// Maximum number of missing fragment indices carried in a single [`ControlMessage::Nack`] or
/// [`ControlMessage::WindowNack`].
pub const MAX_NACK_FRAGMENTS: usize = 64;

/// TLV flag bit indicating that a receiver must understand the TLV tag and reject the envelope if
/// the tag is unrecognized.
pub const TLV_FLAG_CRITICAL: u8 = 0x01;

/// Maximum number of [`TlvField`] entries permitted inside a single
/// [`ControlMessage::AppsEnvelope`].
pub const MAX_APPS_ENVELOPE_TLVS: usize = 64;

const TAG_HELLO: u8 = 1;
const TAG_WELCOME: u8 = 2;
const TAG_VERSION_MISMATCH: u8 = 3;
const TAG_KEYFRAME_REQUEST: u8 = 4;
const TAG_PING: u8 = 5;
const TAG_PONG: u8 = 6;
const TAG_SESSION_END: u8 = 7;
const TAG_SESSION_CANCEL: u8 = 8;
const TAG_ACCESS_DENIED: u8 = 9;
const TAG_PERMISSION_UPDATE: u8 = 10;
const TAG_PAIR_REQUEST: u8 = 11;
const TAG_PAIR_RESPONSE: u8 = 12;
const TAG_NACK: u8 = 13;
const TAG_APPS_ENVELOPE: u8 = 14;
const TAG_WINDOW_NACK: u8 = 15;
const TAG_WINDOW_KEYFRAME_REQUEST: u8 = 16;

/// Versioned type-length-value extension field carried inside [`ControlMessage::AppsEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlvField {
    /// Application-layer TLV type tag.
    pub tag: u16,
    /// TLV attribute bitmask (bit 0 = [`TLV_FLAG_CRITICAL`]).
    pub flags: u8,
    /// Opaque TLV payload bytes (at most `u16::MAX` bytes).
    pub value: Vec<u8>,
}

impl TlvField {
    /// Returns `true` when [`TLV_FLAG_CRITICAL`] is set on this TLV field.
    #[must_use]
    pub const fn is_critical(&self) -> bool {
        (self.flags & TLV_FLAG_CRITICAL) != 0
    }
}

/// Filters an [`ControlMessage::AppsEnvelope`] TLV slice against a caller-supplied predicate of
/// recognized TLV tags.
///
/// Recognized TLVs are retained in wire order. Unrecognized TLVs without [`TLV_FLAG_CRITICAL`]
/// are silently skipped for forward compatibility. Unrecognized TLVs with [`TLV_FLAG_CRITICAL`]
/// set fail with [`ProtocolError::UnknownCriticalTlv`].
///
/// # Errors
///
/// Returns [`ProtocolError::UnknownCriticalTlv`] if any TLV fails `is_known_tag` while
/// [`TlvField::is_critical`] is `true`.
pub fn filter_envelope_tlvs(
    tlvs: &[TlvField],
    is_known_tag: impl Fn(u16) -> bool,
) -> Result<Vec<&TlvField>, ProtocolError> {
    let mut recognized = Vec::with_capacity(tlvs.len());
    for tlv in tlvs {
        if is_known_tag(tlv.tag) {
            recognized.push(tlv);
        } else if tlv.is_critical() {
            return Err(ProtocolError::UnknownCriticalTlv { tag: tlv.tag });
        }
    }
    Ok(recognized)
}

/// Reason a receiver is requesting an immediate IDR keyframe from the host encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyframeRequestReason {
    /// Receiver just joined or started decoding and needs an initial IDR sync point.
    InitialSync,
    /// Receiver detected lost or incomplete video datagrams and requires a fresh GOP.
    PacketLoss,
    /// Receiver decoder reported a decode failure and needs a clean IDR restart.
    DecoderError,
    /// Operator or diagnostic tool manually triggered a keyframe refresh.
    Manual,
    /// Client decode/render queue fell behind and skipped stale frames; needs a fresh IDR
    /// sync point without signalling network packet loss to the host ABR controller.
    ClientBackpressure,
}

/// Messages exchanged over the reliable `SessionControl` QUIC stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    /// Client handshake offer advertising version range, features, codecs, and display preferences.
    Hello {
        /// Client protocol version range, feature mask, codec list, and app version.
        offer: NegotiationOffer,
        /// Preferred stream width in pixels.
        preferred_width: u32,
        /// Preferred stream height in pixels.
        preferred_height: u32,
        /// Preferred frame rate in frames per second.
        preferred_fps: u32,
    },
    /// Host handshake response confirming negotiated parameters and active video stream settings.
    Welcome {
        /// Negotiated protocol version, feature mask, and video codec.
        negotiated: NegotiatedSession,
        /// Active encoded video width in pixels.
        width: u32,
        /// Active encoded video height in pixels.
        height: u32,
        /// Active target frame rate in frames per second.
        fps: u32,
        /// Encoder backend selected by the host.
        encoder_backend: EncoderBackendKind,
        /// Whether the selected encoder backend is hardware-accelerated.
        hardware_accelerated: bool,
    },
    /// Handshake rejection explaining which side must update its application version.
    VersionMismatch {
        /// `true` when the client must update; `false` when the host must update.
        client_needs_update: bool,
        /// Minimum protocol version required by the rejecting side.
        required_min: ProtocolVersion,
        /// Maximum protocol version advertised by the incompatible peer.
        peer_max: ProtocolVersion,
        /// Human-readable explanation suitable for display to the user.
        message: String,
    },
    /// Request from client to host for an immediate IDR keyframe.
    KeyframeRequest {
        /// Cause of the keyframe request.
        reason: KeyframeRequestReason,
        /// Last frame sequence successfully reassembled/decoded before recovery, if any.
        last_good_sequence: Option<u64>,
    },
    /// Control-stream RTT probe sent by either peer.
    Ping {
        /// Unique probe identifier echoed back in [`ControlMessage::Pong`].
        probe_id: u64,
        /// Sender monotonic timestamp in microseconds when the probe was emitted.
        sent_at_us: u64,
    },
    /// Reply to [`ControlMessage::Ping`] echoing its probe identifier and sender timestamp.
    Pong {
        /// Probe identifier copied from the originating [`ControlMessage::Ping`].
        probe_id: u64,
        /// Original `sent_at_us` copied from the originating [`ControlMessage::Ping`].
        echoed_sent_at_us: u64,
    },
    /// Graceful session termination notice.
    SessionEnd {
        /// Human-readable shutdown reason.
        reason: String,
    },
    /// Explicit user-initiated session cancellation so the host restores pre-session state
    /// immediately rather than waiting for the reconnect grace window.
    SessionCancel {
        /// Human-readable cancellation reason.
        reason: String,
    },
    /// Host rejection of an untrusted, revoked, busy, or non-view-permitted peer.
    AccessDenied {
        /// Human-readable explanation suitable for display to the user.
        reason: String,
    },
    /// Host push notification carrying live permission changes or revocation updates.
    PermissionUpdate {
        /// Updated active permission bitmask.
        permissions_bits: u32,
    },
    /// Client one-step pairing request over mutual-TLS QUIC presenting a single-use pairing code.
    PairRequest {
        /// Single-use pairing code displayed by the host (e.g. `"ABCD-2345"`).
        code: String,
        /// Human-readable client device name to record in the host trust store.
        client_name: String,
    },
    /// Host reply to [`ControlMessage::PairRequest`] confirming pairing and granted permissions.
    PairResponse {
        /// `true` when the pairing code was redeemed and the client was trusted.
        accepted: bool,
        /// Host's stable device identifier.
        host_device_id: String,
        /// Host's human-readable device name.
        host_name: String,
        /// Granted permission bitmask for this newly paired client.
        permissions_bits: u32,
        /// Human-readable status or rejection reason.
        reason: String,
    },
    /// Selective retransmission request from client to host naming specific missing data
    /// fragment indices for an in-flight video frame before its reassembly deadline expires.
    Nack {
        /// Monotonic frame sequence number with missing fragments.
        frame_seq: u64,
        /// Zero-based missing data fragment indices (non-empty, at most [`MAX_NACK_FRAGMENTS`]).
        missing_fragments: Vec<u16>,
    },
    /// Negotiated v1.1+ versioned envelope carrying forward-compatible TLV extension fields.
    AppsEnvelope {
        /// Envelope schema version number.
        version: u16,
        /// Ordered list of TLV fields (at most [`MAX_APPS_ENVELOPE_TLVS`]).
        tlvs: Vec<TlvField>,
    },
    /// Negotiated v1.1+ per-window selective retransmission request.
    WindowNack {
        /// Target seamless window identifier.
        window_id: u32,
        /// Monotonic frame sequence number with missing fragments.
        frame_seq: u64,
        /// Zero-based missing data fragment indices (non-empty, at most [`MAX_NACK_FRAGMENTS`]).
        missing_fragments: Vec<u16>,
    },
    /// Negotiated v1.1+ per-window IDR keyframe recovery request.
    WindowKeyframeRequest {
        /// Target seamless window identifier.
        window_id: u32,
        /// Target window capture/encoder generation.
        generation: u32,
        /// Cause of the keyframe request.
        reason: KeyframeRequestReason,
        /// Last frame sequence successfully reassembled/decoded before recovery, if any.
        last_good_sequence: Option<u64>,
    },
}

impl ControlMessage {
    /// Returns the minimum [`ProtocolVersion`] required to transmit or receive this message.
    #[must_use]
    pub const fn min_version(&self) -> ProtocolVersion {
        match self {
            Self::AppsEnvelope { .. }
            | Self::WindowNack { .. }
            | Self::WindowKeyframeRequest { .. } => ProtocolVersion::V1_1,
            _ => ProtocolVersion::V1_0,
        }
    }
}

/// Encodes a [`ControlMessage`] only if it is permitted on the negotiated `version`.
///
/// Prevents v1.1+ endpoints from accidentally emitting v1.1-only control messages to v1.0 peers.
///
/// # Errors
///
/// Returns [`ProtocolError::UnsupportedForVersion`] when `version < msg.min_version()`, or any
/// wire encoding error returned by [`encode_control_message`].
pub fn encode_control_message_for_version(
    msg: &ControlMessage,
    version: ProtocolVersion,
) -> Result<Vec<u8>, ProtocolError> {
    let required = msg.min_version();
    if version < required {
        return Err(ProtocolError::UnsupportedForVersion {
            feature: "control_message",
            negotiated: version,
            required,
        });
    }
    encode_control_message(msg)
}

/// Encodes a [`ControlMessage`] into a deterministic big-endian length-prefixed wire frame.
///
/// The returned buffer begins with a 4-byte unsigned big-endian payload length followed by the
/// 1-byte message tag and big-endian payload fields.
///
/// # Errors
///
/// Returns [`ProtocolError::FieldTooLarge`] if a string or codec list exceeds 16-bit length
/// bounds, or [`ProtocolError::FrameTooLarge`] if the encoded payload exceeds
/// [`MAX_CONTROL_MESSAGE_BYTES`].
pub fn encode_control_message(msg: &ControlMessage) -> Result<Vec<u8>, ProtocolError> {
    let mut payload = Vec::with_capacity(64);
    match msg {
        ControlMessage::Hello {
            offer,
            preferred_width,
            preferred_height,
            preferred_fps,
        } => {
            payload.push(TAG_HELLO);
            write_version(&mut payload, offer.min_version);
            write_version(&mut payload, offer.max_version);
            payload.extend_from_slice(&offer.features.bits().to_be_bytes());
            write_u16_len(&mut payload, "codecs", offer.codecs.len())?;
            for codec in &offer.codecs {
                payload.push(encode_codec(*codec));
            }
            write_string(&mut payload, "app_version", &offer.app_version)?;
            payload.extend_from_slice(&preferred_width.to_be_bytes());
            payload.extend_from_slice(&preferred_height.to_be_bytes());
            payload.extend_from_slice(&preferred_fps.to_be_bytes());
        }
        ControlMessage::Welcome {
            negotiated,
            width,
            height,
            fps,
            encoder_backend,
            hardware_accelerated,
        } => {
            payload.push(TAG_WELCOME);
            write_version(&mut payload, negotiated.version);
            payload.extend_from_slice(&negotiated.active_features.bits().to_be_bytes());
            payload.push(encode_codec(negotiated.codec));
            payload.extend_from_slice(&width.to_be_bytes());
            payload.extend_from_slice(&height.to_be_bytes());
            payload.extend_from_slice(&fps.to_be_bytes());
            payload.push(encode_backend(*encoder_backend));
            payload.push(u8::from(*hardware_accelerated));
        }
        ControlMessage::VersionMismatch {
            client_needs_update,
            required_min,
            peer_max,
            message,
        } => {
            payload.push(TAG_VERSION_MISMATCH);
            payload.push(u8::from(*client_needs_update));
            write_version(&mut payload, *required_min);
            write_version(&mut payload, *peer_max);
            write_string(&mut payload, "message", message)?;
        }
        ControlMessage::KeyframeRequest {
            reason,
            last_good_sequence,
        } => {
            payload.push(TAG_KEYFRAME_REQUEST);
            payload.push(encode_keyframe_reason(*reason));
            match last_good_sequence {
                None => payload.push(0),
                Some(seq) => {
                    payload.push(1);
                    payload.extend_from_slice(&seq.to_be_bytes());
                }
            }
        }
        ControlMessage::Ping {
            probe_id,
            sent_at_us,
        } => {
            payload.push(TAG_PING);
            payload.extend_from_slice(&probe_id.to_be_bytes());
            payload.extend_from_slice(&sent_at_us.to_be_bytes());
        }
        ControlMessage::Pong {
            probe_id,
            echoed_sent_at_us,
        } => {
            payload.push(TAG_PONG);
            payload.extend_from_slice(&probe_id.to_be_bytes());
            payload.extend_from_slice(&echoed_sent_at_us.to_be_bytes());
        }
        ControlMessage::SessionEnd { reason } => {
            payload.push(TAG_SESSION_END);
            write_string(&mut payload, "reason", reason)?;
        }
        ControlMessage::SessionCancel { reason } => {
            payload.push(TAG_SESSION_CANCEL);
            write_string(&mut payload, "reason", reason)?;
        }
        ControlMessage::AccessDenied { reason } => {
            payload.push(TAG_ACCESS_DENIED);
            write_string(&mut payload, "reason", reason)?;
        }
        ControlMessage::PermissionUpdate { permissions_bits } => {
            payload.push(TAG_PERMISSION_UPDATE);
            payload.extend_from_slice(&permissions_bits.to_be_bytes());
        }
        ControlMessage::PairRequest { code, client_name } => {
            payload.push(TAG_PAIR_REQUEST);
            write_string(&mut payload, "code", code)?;
            write_string(&mut payload, "client_name", client_name)?;
        }
        ControlMessage::PairResponse {
            accepted,
            host_device_id,
            host_name,
            permissions_bits,
            reason,
        } => {
            payload.push(TAG_PAIR_RESPONSE);
            payload.push(u8::from(*accepted));
            write_string(&mut payload, "host_device_id", host_device_id)?;
            write_string(&mut payload, "host_name", host_name)?;
            payload.extend_from_slice(&permissions_bits.to_be_bytes());
            write_string(&mut payload, "reason", reason)?;
        }
        ControlMessage::Nack {
            frame_seq,
            missing_fragments,
        } => {
            if missing_fragments.is_empty() {
                return Err(ProtocolError::EmptyPayload);
            }
            if missing_fragments.len() > MAX_NACK_FRAGMENTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "missing_fragments",
                    len: missing_fragments.len(),
                    max_len: MAX_NACK_FRAGMENTS,
                });
            }
            payload.push(TAG_NACK);
            payload.extend_from_slice(&frame_seq.to_be_bytes());
            write_u16_len(&mut payload, "missing_fragments", missing_fragments.len())?;
            for &frag_idx in missing_fragments {
                payload.extend_from_slice(&frag_idx.to_be_bytes());
            }
        }
        ControlMessage::AppsEnvelope { version, tlvs } => {
            if tlvs.len() > MAX_APPS_ENVELOPE_TLVS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "tlvs",
                    len: tlvs.len(),
                    max_len: MAX_APPS_ENVELOPE_TLVS,
                });
            }
            payload.push(TAG_APPS_ENVELOPE);
            payload.extend_from_slice(&version.to_be_bytes());
            write_u16_len(&mut payload, "tlvs", tlvs.len())?;
            for tlv in tlvs {
                payload.extend_from_slice(&tlv.tag.to_be_bytes());
                payload.push(tlv.flags);
                write_u16_len(&mut payload, "tlv_value", tlv.value.len())?;
                payload.extend_from_slice(&tlv.value);
            }
        }
        ControlMessage::WindowNack {
            window_id,
            frame_seq,
            missing_fragments,
        } => {
            if missing_fragments.is_empty() {
                return Err(ProtocolError::EmptyPayload);
            }
            if missing_fragments.len() > MAX_NACK_FRAGMENTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "missing_fragments",
                    len: missing_fragments.len(),
                    max_len: MAX_NACK_FRAGMENTS,
                });
            }
            payload.push(TAG_WINDOW_NACK);
            payload.extend_from_slice(&window_id.to_be_bytes());
            payload.extend_from_slice(&frame_seq.to_be_bytes());
            write_u16_len(&mut payload, "missing_fragments", missing_fragments.len())?;
            for &frag_idx in missing_fragments {
                payload.extend_from_slice(&frag_idx.to_be_bytes());
            }
        }
        ControlMessage::WindowKeyframeRequest {
            window_id,
            generation,
            reason,
            last_good_sequence,
        } => {
            payload.push(TAG_WINDOW_KEYFRAME_REQUEST);
            payload.extend_from_slice(&window_id.to_be_bytes());
            payload.extend_from_slice(&generation.to_be_bytes());
            payload.push(encode_keyframe_reason(*reason));
            match last_good_sequence {
                None => payload.push(0),
                Some(seq) => {
                    payload.push(1);
                    payload.extend_from_slice(&seq.to_be_bytes());
                }
            }
        }
    }

    if payload.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_CONTROL_MESSAGE_BYTES,
        });
    }

    let len_u32 = u32::try_from(payload.len()).map_err(|_| ProtocolError::FrameTooLarge {
        len: payload.len(),
        max_len: MAX_CONTROL_MESSAGE_BYTES,
    })?;

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a single length-prefixed control frame produced by [`encode_control_message`].
///
/// Strictly validates the 4-byte length prefix, enforces [`MAX_CONTROL_MESSAGE_BYTES`], rejects
/// truncated frames and trailing bytes, and validates all wire tags and UTF-8 strings.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the frame is truncated, empty, oversized, has trailing bytes, or
/// contains invalid tags or UTF-8.
pub fn decode_control_message(frame_bytes: &[u8]) -> Result<ControlMessage, ProtocolError> {
    decode_control_message_for_version(frame_bytes, ProtocolVersion::V1_1)
}

/// Decodes a single length-prefixed control frame under the rules of the negotiated `version`.
///
/// When `version < ProtocolVersion::V1_1`, v1.1-only wire tags (`14..=16`) are rejected with
/// [`ProtocolError::InvalidTag`], matching the behavior of a v1.0 peer.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the frame is truncated, empty, oversized, has trailing bytes, or
/// contains invalid tags or UTF-8.
pub fn decode_control_message_for_version(
    frame_bytes: &[u8],
    version: ProtocolVersion,
) -> Result<ControlMessage, ProtocolError> {
    if frame_bytes.len() < 4 {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: 4,
            actual: frame_bytes.len(),
        });
    }

    let payload_len = u32::from_be_bytes([
        frame_bytes[0],
        frame_bytes[1],
        frame_bytes[2],
        frame_bytes[3],
    ]) as usize;

    if payload_len == 0 {
        return Err(ProtocolError::EmptyPayload);
    }
    if payload_len > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_CONTROL_MESSAGE_BYTES,
        });
    }

    let expected_total = 4 + payload_len;
    if frame_bytes.len() < expected_total {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: expected_total,
            actual: frame_bytes.len(),
        });
    }
    if frame_bytes.len() > expected_total {
        return Err(ProtocolError::TrailingBytes {
            count: frame_bytes.len() - expected_total,
        });
    }

    decode_control_payload_for_version(&frame_bytes[4..expected_total], version)
}

/// Decodes a single control message payload (without the 4-byte length prefix).
///
/// Useful when reading the 4-byte big-endian length prefix first from an async QUIC `RecvStream`
/// and then reading the exact payload bytes into a buffer.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the payload is empty, oversized, truncated, has trailing bytes,
/// or contains invalid tags or UTF-8.
pub fn decode_control_payload(payload: &[u8]) -> Result<ControlMessage, ProtocolError> {
    decode_control_payload_for_version(payload, ProtocolVersion::V1_1)
}

/// Decodes a single control message payload (without the 4-byte length prefix) under the rules of
/// the negotiated `version`.
///
/// When `version < ProtocolVersion::V1_1`, v1.1-only wire tags (`14..=16`) are rejected with
/// [`ProtocolError::InvalidTag`].
///
/// # Errors
///
/// Returns [`ProtocolError`] when the payload is empty, oversized, truncated, has trailing bytes,
/// or contains invalid tags or UTF-8.
pub fn decode_control_payload_for_version(
    payload: &[u8],
    version: ProtocolVersion,
) -> Result<ControlMessage, ProtocolError> {
    if payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if payload.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_CONTROL_MESSAGE_BYTES,
        });
    }

    let mut reader = Reader::new(payload);
    let tag = reader.read_u8()?;

    let msg = match tag {
        TAG_HELLO => {
            let min_version = reader.read_version()?;
            let max_version = reader.read_version()?;
            let features = FeatureFlags::from_bits(reader.read_u32()?);
            let codec_count = usize::from(reader.read_u16()?);
            let codec_bytes = reader.read_slice(codec_count)?;
            let mut codecs = Vec::with_capacity(codec_count);
            for &byte in codec_bytes {
                codecs.push(decode_codec(byte)?);
            }
            let app_version = reader.read_string("app_version")?;
            let preferred_width = reader.read_u32()?;
            let preferred_height = reader.read_u32()?;
            let preferred_fps = reader.read_u32()?;
            ControlMessage::Hello {
                offer: NegotiationOffer {
                    min_version,
                    max_version,
                    features,
                    codecs,
                    app_version,
                },
                preferred_width,
                preferred_height,
                preferred_fps,
            }
        }
        TAG_WELCOME => {
            let version = reader.read_version()?;
            let active_features = FeatureFlags::from_bits(reader.read_u32()?);
            let codec = decode_codec(reader.read_u8()?)?;
            let width = reader.read_u32()?;
            let height = reader.read_u32()?;
            let fps = reader.read_u32()?;
            let encoder_backend = decode_backend(reader.read_u8()?)?;
            let hardware_accelerated = reader.read_bool("hardware_accelerated")?;
            ControlMessage::Welcome {
                negotiated: NegotiatedSession {
                    version,
                    active_features,
                    codec,
                },
                width,
                height,
                fps,
                encoder_backend,
                hardware_accelerated,
            }
        }
        TAG_VERSION_MISMATCH => {
            let client_needs_update = reader.read_bool("client_needs_update")?;
            let required_min = reader.read_version()?;
            let peer_max = reader.read_version()?;
            let message = reader.read_string("message")?;
            ControlMessage::VersionMismatch {
                client_needs_update,
                required_min,
                peer_max,
                message,
            }
        }
        TAG_KEYFRAME_REQUEST => {
            let reason = decode_keyframe_reason(reader.read_u8()?)?;
            let has_seq = reader.read_bool("last_good_sequence")?;
            let last_good_sequence = if has_seq {
                Some(reader.read_u64()?)
            } else {
                None
            };
            ControlMessage::KeyframeRequest {
                reason,
                last_good_sequence,
            }
        }
        TAG_PING => {
            let probe_id = reader.read_u64()?;
            let sent_at_us = reader.read_u64()?;
            ControlMessage::Ping {
                probe_id,
                sent_at_us,
            }
        }
        TAG_PONG => {
            let probe_id = reader.read_u64()?;
            let echoed_sent_at_us = reader.read_u64()?;
            ControlMessage::Pong {
                probe_id,
                echoed_sent_at_us,
            }
        }
        TAG_SESSION_END => {
            let reason = reader.read_string("reason")?;
            ControlMessage::SessionEnd { reason }
        }
        TAG_SESSION_CANCEL => {
            let reason = reader.read_string("reason")?;
            ControlMessage::SessionCancel { reason }
        }
        TAG_ACCESS_DENIED => {
            let reason = reader.read_string("reason")?;
            ControlMessage::AccessDenied { reason }
        }
        TAG_PERMISSION_UPDATE => {
            let permissions_bits = reader.read_u32()?;
            ControlMessage::PermissionUpdate { permissions_bits }
        }
        TAG_PAIR_REQUEST => {
            let code = reader.read_string("code")?;
            let client_name = reader.read_string("client_name")?;
            ControlMessage::PairRequest { code, client_name }
        }
        TAG_PAIR_RESPONSE => {
            let accepted = reader.read_bool("accepted")?;
            let host_device_id = reader.read_string("host_device_id")?;
            let host_name = reader.read_string("host_name")?;
            let permissions_bits = reader.read_u32()?;
            let reason = reader.read_string("reason")?;
            ControlMessage::PairResponse {
                accepted,
                host_device_id,
                host_name,
                permissions_bits,
                reason,
            }
        }
        TAG_NACK => {
            let frame_seq = reader.read_u64()?;
            let count = usize::from(reader.read_u16()?);
            if count == 0 {
                return Err(ProtocolError::EmptyPayload);
            }
            if count > MAX_NACK_FRAGMENTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "missing_fragments",
                    len: count,
                    max_len: MAX_NACK_FRAGMENTS,
                });
            }
            let mut missing_fragments = Vec::with_capacity(count);
            for _ in 0..count {
                missing_fragments.push(reader.read_u16()?);
            }
            ControlMessage::Nack {
                frame_seq,
                missing_fragments,
            }
        }
        TAG_APPS_ENVELOPE if version.supports_apps() => {
            let envelope_version = reader.read_u16()?;
            let count = usize::from(reader.read_u16()?);
            if count > MAX_APPS_ENVELOPE_TLVS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "tlvs",
                    len: count,
                    max_len: MAX_APPS_ENVELOPE_TLVS,
                });
            }
            let mut tlvs = Vec::with_capacity(count);
            for _ in 0..count {
                let tlv_tag = reader.read_u16()?;
                let flags = reader.read_u8()?;
                let len = usize::from(reader.read_u16()?);
                let value = reader.read_slice(len)?.to_vec();
                tlvs.push(TlvField {
                    tag: tlv_tag,
                    flags,
                    value,
                });
            }
            ControlMessage::AppsEnvelope {
                version: envelope_version,
                tlvs,
            }
        }
        TAG_WINDOW_NACK if version.supports_apps() => {
            let window_id = reader.read_u32()?;
            let frame_seq = reader.read_u64()?;
            let count = usize::from(reader.read_u16()?);
            if count == 0 {
                return Err(ProtocolError::EmptyPayload);
            }
            if count > MAX_NACK_FRAGMENTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "missing_fragments",
                    len: count,
                    max_len: MAX_NACK_FRAGMENTS,
                });
            }
            let mut missing_fragments = Vec::with_capacity(count);
            for _ in 0..count {
                missing_fragments.push(reader.read_u16()?);
            }
            ControlMessage::WindowNack {
                window_id,
                frame_seq,
                missing_fragments,
            }
        }
        TAG_WINDOW_KEYFRAME_REQUEST if version.supports_apps() => {
            let window_id = reader.read_u32()?;
            let generation = reader.read_u32()?;
            let reason = decode_keyframe_reason(reader.read_u8()?)?;
            let has_seq = reader.read_bool("last_good_sequence")?;
            let last_good_sequence = if has_seq {
                Some(reader.read_u64()?)
            } else {
                None
            };
            ControlMessage::WindowKeyframeRequest {
                window_id,
                generation,
                reason,
                last_good_sequence,
            }
        }
        other => {
            return Err(ProtocolError::InvalidTag {
                kind: "control_message",
                value: other,
            });
        }
    };

    if reader.remaining() > 0 {
        return Err(ProtocolError::TrailingBytes {
            count: reader.remaining(),
        });
    }

    Ok(msg)
}

fn write_version(buf: &mut Vec<u8>, version: ProtocolVersion) {
    buf.extend_from_slice(&version.major.to_be_bytes());
    buf.extend_from_slice(&version.minor.to_be_bytes());
}

fn write_u16_len(buf: &mut Vec<u8>, field: &'static str, len: usize) -> Result<(), ProtocolError> {
    let len_u16 = u16::try_from(len).map_err(|_| ProtocolError::FieldTooLarge {
        field,
        len,
        max_len: usize::from(u16::MAX),
    })?;
    buf.extend_from_slice(&len_u16.to_be_bytes());
    Ok(())
}

fn write_string(buf: &mut Vec<u8>, field: &'static str, value: &str) -> Result<(), ProtocolError> {
    write_u16_len(buf, field, value.len())?;
    buf.extend_from_slice(value.as_bytes());
    Ok(())
}

const fn encode_codec(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => 1,
        Codec::Hevc => 2,
        Codec::Av1 => 3,
    }
}

const fn decode_codec(value: u8) -> Result<Codec, ProtocolError> {
    match value {
        1 => Ok(Codec::H264),
        2 => Ok(Codec::Hevc),
        3 => Ok(Codec::Av1),
        _ => Err(ProtocolError::InvalidTag {
            kind: "codec",
            value,
        }),
    }
}

const fn encode_backend(backend: EncoderBackendKind) -> u8 {
    match backend {
        EncoderBackendKind::VaApi => 1,
        EncoderBackendKind::Nvenc => 2,
        EncoderBackendKind::VideoToolbox => 3,
        EncoderBackendKind::SoftwareX264 => 4,
        EncoderBackendKind::Fake => 5,
    }
}

const fn decode_backend(value: u8) -> Result<EncoderBackendKind, ProtocolError> {
    match value {
        1 => Ok(EncoderBackendKind::VaApi),
        2 => Ok(EncoderBackendKind::Nvenc),
        3 => Ok(EncoderBackendKind::VideoToolbox),
        4 => Ok(EncoderBackendKind::SoftwareX264),
        5 => Ok(EncoderBackendKind::Fake),
        _ => Err(ProtocolError::InvalidTag {
            kind: "encoder_backend",
            value,
        }),
    }
}

const fn encode_keyframe_reason(reason: KeyframeRequestReason) -> u8 {
    match reason {
        KeyframeRequestReason::InitialSync => 1,
        KeyframeRequestReason::PacketLoss => 2,
        KeyframeRequestReason::DecoderError => 3,
        KeyframeRequestReason::Manual => 4,
        KeyframeRequestReason::ClientBackpressure => 5,
    }
}

const fn decode_keyframe_reason(value: u8) -> Result<KeyframeRequestReason, ProtocolError> {
    match value {
        1 => Ok(KeyframeRequestReason::InitialSync),
        2 => Ok(KeyframeRequestReason::PacketLoss),
        3 => Ok(KeyframeRequestReason::DecoderError),
        4 => Ok(KeyframeRequestReason::Manual),
        5 => Ok(KeyframeRequestReason::ClientBackpressure),
        _ => Err(ProtocolError::InvalidTag {
            kind: "keyframe_request_reason",
            value,
        }),
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], ProtocolError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(ProtocolError::TruncatedFrame {
                expected_at_least: usize::MAX,
                actual: self.bytes.len(),
            })?;
        if end > self.bytes.len() {
            return Err(ProtocolError::TruncatedFrame {
                expected_at_least: end,
                actual: self.bytes.len(),
            });
        }
        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, ProtocolError> {
        let slice = self.read_slice(1)?;
        Ok(slice[0])
    }

    fn read_bool(&mut self, kind: &'static str) -> Result<bool, ProtocolError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(ProtocolError::InvalidTag { kind, value }),
        }
    }

    fn read_u16(&mut self) -> Result<u16, ProtocolError> {
        let slice = self.read_slice(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, ProtocolError> {
        let slice = self.read_slice(4)?;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, ProtocolError> {
        let slice = self.read_slice(8)?;
        Ok(u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn read_version(&mut self) -> Result<ProtocolVersion, ProtocolError> {
        let major = self.read_u16()?;
        let minor = self.read_u16()?;
        Ok(ProtocolVersion::new(major, minor))
    }

    fn read_string(&mut self, field: &'static str) -> Result<String, ProtocolError> {
        let len = usize::from(self.read_u16()?);
        let slice = self.read_slice(len)?;
        std::str::from_utf8(slice)
            .map(ToOwned::to_owned)
            .map_err(|_| ProtocolError::InvalidUtf8 { field })
    }
}
