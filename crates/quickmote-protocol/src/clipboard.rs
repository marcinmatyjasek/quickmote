//! Deterministic big-endian length-prefixed framing for the reliable `Clipboard` QUIC stream.
//!
//! ## Wire Layout (big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0..4   | 4    | `payload_len` (`u32`, `1..=MAX_CLIPBOARD_MESSAGE_BYTES`) |
//! | 4      | 1    | `tag` (`1` = `TextUpdate`) |
//! | 5..13  | 8    | `seq` (`u64`) |
//! | 13..21 | 8    | `origin_id` (`u64`) |
//! | 21..25 | 4    | `text_len` (`u32`, `<= MAX_CLIPBOARD_TEXT_BYTES`) |
//! | 25..   | var  | UTF-8 `text` bytes |

use crate::error::ProtocolError;

/// Maximum permitted UTF-8 byte length of a synchronized clipboard text payload (`1 MiB`).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;

const TEXT_UPDATE_HEADER_BYTES: usize = 1 + 8 + 8 + 4;

/// Maximum permitted byte length of a single clipboard message payload (excluding the 4-byte
/// length prefix).
pub const MAX_CLIPBOARD_MESSAGE_BYTES: usize = MAX_CLIPBOARD_TEXT_BYTES + TEXT_UPDATE_HEADER_BYTES;

const TAG_TEXT_UPDATE: u8 = 1;

/// Messages exchanged over the reliable bidirectional `Clipboard` QUIC stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardMessage {
    /// UTF-8 text clipboard synchronization update.
    TextUpdate {
        /// Monotonically increasing clipboard update sequence number from the sender.
        seq: u64,
        /// Stable identifier of the peer that originated the clipboard update (used for loop
        /// suppression when synchronizing bidirectionally).
        origin_id: u64,
        /// UTF-8 clipboard text payload (at most [`MAX_CLIPBOARD_TEXT_BYTES`] bytes).
        text: String,
    },
}

/// Encodes a [`ClipboardMessage`] into a deterministic big-endian length-prefixed wire frame.
///
/// The returned buffer begins with a 4-byte unsigned big-endian payload length followed by the
/// 1-byte message tag and big-endian payload fields.
///
/// # Errors
///
/// Returns [`ProtocolError::FieldTooLarge`] if `text` exceeds [`MAX_CLIPBOARD_TEXT_BYTES`], or
/// [`ProtocolError::FrameTooLarge`] if the encoded payload exceeds [`MAX_CLIPBOARD_MESSAGE_BYTES`].
pub fn encode_clipboard_message(msg: &ClipboardMessage) -> Result<Vec<u8>, ProtocolError> {
    let mut payload = Vec::new();
    match msg {
        ClipboardMessage::TextUpdate {
            seq,
            origin_id,
            text,
        } => {
            if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                return Err(ProtocolError::FieldTooLarge {
                    field: "text",
                    len: text.len(),
                    max_len: MAX_CLIPBOARD_TEXT_BYTES,
                });
            }
            let text_len = u32::try_from(text.len()).map_err(|_| ProtocolError::FieldTooLarge {
                field: "text",
                len: text.len(),
                max_len: MAX_CLIPBOARD_TEXT_BYTES,
            })?;

            payload.reserve(TEXT_UPDATE_HEADER_BYTES + text.len());
            payload.push(TAG_TEXT_UPDATE);
            payload.extend_from_slice(&seq.to_be_bytes());
            payload.extend_from_slice(&origin_id.to_be_bytes());
            payload.extend_from_slice(&text_len.to_be_bytes());
            payload.extend_from_slice(text.as_bytes());
        }
    }

    if payload.len() > MAX_CLIPBOARD_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_CLIPBOARD_MESSAGE_BYTES,
        });
    }

    let len_u32 = u32::try_from(payload.len()).map_err(|_| ProtocolError::FrameTooLarge {
        len: payload.len(),
        max_len: MAX_CLIPBOARD_MESSAGE_BYTES,
    })?;

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a single length-prefixed clipboard frame produced by [`encode_clipboard_message`].
///
/// Strictly validates the 4-byte length prefix, enforces [`MAX_CLIPBOARD_MESSAGE_BYTES`] and
/// [`MAX_CLIPBOARD_TEXT_BYTES`], rejects empty or truncated frames and trailing bytes, and
/// validates the message tag and UTF-8 text.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the frame is empty, truncated, oversized, has trailing bytes, or
/// contains an invalid tag or invalid UTF-8.
pub fn decode_clipboard_message(frame_bytes: &[u8]) -> Result<ClipboardMessage, ProtocolError> {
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
    if payload_len > MAX_CLIPBOARD_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_CLIPBOARD_MESSAGE_BYTES,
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

    decode_clipboard_payload(&frame_bytes[4..expected_total])
}

/// Decodes a single clipboard message payload (without the 4-byte length prefix).
///
/// # Errors
///
/// Returns [`ProtocolError`] when the payload is empty, oversized, truncated, has trailing bytes,
/// or contains an invalid tag or invalid UTF-8.
pub fn decode_clipboard_payload(payload: &[u8]) -> Result<ClipboardMessage, ProtocolError> {
    if payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if payload.len() > MAX_CLIPBOARD_MESSAGE_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_CLIPBOARD_MESSAGE_BYTES,
        });
    }

    let mut reader = Reader::new(payload);
    let tag = reader.read_u8()?;

    let msg = match tag {
        TAG_TEXT_UPDATE => {
            let seq = reader.read_u64()?;
            let origin_id = reader.read_u64()?;
            let text_len = reader.read_u32()? as usize;
            if text_len > MAX_CLIPBOARD_TEXT_BYTES {
                return Err(ProtocolError::FieldTooLarge {
                    field: "text",
                    len: text_len,
                    max_len: MAX_CLIPBOARD_TEXT_BYTES,
                });
            }
            let text_bytes = reader.read_slice(text_len)?;
            let text = std::str::from_utf8(text_bytes)
                .map(ToOwned::to_owned)
                .map_err(|_| ProtocolError::InvalidUtf8 { field: "text" })?;
            ClipboardMessage::TextUpdate {
                seq,
                origin_id,
                text,
            }
        }
        other => {
            return Err(ProtocolError::InvalidTag {
                kind: "clipboard_message",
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
}
