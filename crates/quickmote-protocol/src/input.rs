//! Wire framing for unreliable pointer position datagrams and reliable discrete input events.
//!
//! ## Pointer Position Datagram Layout (`POINTER_DATAGRAM_LEN = 21` bytes, big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 1    | `channel` (`POINTER_DATAGRAM_CHANNEL = 1`) |
//! | 1..9   | 8    | `sequence` (`u64`) |
//! | 9..11  | 2    | `x_norm` (`u16`) |
//! | 11..13 | 2    | `y_norm` (`u16`) |
//! | 13..21 | 8    | `client_ts_us` (`u64`) |
//!
//! ## Reliable Input Event Frame Layout (big-endian)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0..4   | 4    | `payload_len` (`u32`, `<= MAX_INPUT_EVENT_BYTES`) |
//! | 4..12  | 8    | `sequence` (`u64`) |
//! | 12..20 | 8    | `client_ts_us` (`u64`) |
//! | 20     | 1    | `payload_tag` (`1..=6`) |
//! | 21..   | var  | Tag-specific payload fields |

use crate::apps_wire::{
    AUDIO_DATAGRAM_CHANNEL, WINDOW_POINTER_DATAGRAM_CHANNEL, WINDOW_VIDEO_DATAGRAM_CHANNEL,
};
use crate::error::ProtocolError;
use crate::priority::TrafficClass;
use crate::version::ProtocolVersion;
use crate::video_datagram::VIDEO_DATAGRAM_CHANNEL;

/// Datagram channel prefix byte assigned to [`TrafficClass::PointerPosition`].
pub const POINTER_DATAGRAM_CHANNEL: u8 = 1;

/// Exact byte length of a serialized pointer position datagram including the leading channel byte.
pub const POINTER_DATAGRAM_LEN: usize = 21;

/// Maximum permitted byte length of a single reliable input event payload (excluding the 4-byte length prefix).
pub const MAX_INPUT_EVENT_BYTES: usize = 4096;

/// Maximum permitted UTF-8 byte length of a [`InputEventPayload::UnicodeText`] string.
pub const MAX_UNICODE_TEXT_BYTES: usize = 256;

/// Maximum number of simultaneous finger contacts supported in a [`InputEventPayload::TouchpadFrame`].
pub const MAX_TOUCHPAD_CONTACTS: usize = 5;

const TOUCHPAD_CONTACT_WIRE_LEN: usize = 5;

const TAG_MOUSE_BUTTON: u8 = 1;
const TAG_MOUSE_SCROLL: u8 = 2;
const TAG_KEY_EVENT: u8 = 3;
const TAG_UNICODE_TEXT: u8 = 4;
const TAG_RELEASE_ALL: u8 = 5;
const TAG_TOUCHPAD_FRAME: u8 = 6;

/// Multiplexed QUIC datagram channel identified by the leading channel byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DatagramChannel {
    /// Unreliable high-frequency pointer position updates (`POINTER_DATAGRAM_CHANNEL = 1`).
    PointerPosition,
    /// Unreliable fragmented video media packets (`VIDEO_DATAGRAM_CHANNEL = 2`).
    VideoMedia,
    /// Negotiated v1.1+ per-window fragmented video datagrams (`WINDOW_VIDEO_DATAGRAM_CHANNEL = 3`).
    WindowVideo,
    /// Negotiated v1.1+ per-window absolute or relative pointer datagrams
    /// (`WINDOW_POINTER_DATAGRAM_CHANNEL = 4`).
    WindowPointer,
    /// Negotiated v1.1+ low-latency application audio datagrams (`AUDIO_DATAGRAM_CHANNEL = 5`).
    Audio,
}

impl DatagramChannel {
    /// Returns the 1-byte wire prefix associated with this datagram channel.
    #[must_use]
    pub const fn channel_id(self) -> u8 {
        match self {
            Self::PointerPosition => POINTER_DATAGRAM_CHANNEL,
            Self::VideoMedia => VIDEO_DATAGRAM_CHANNEL,
            Self::WindowVideo => WINDOW_VIDEO_DATAGRAM_CHANNEL,
            Self::WindowPointer => WINDOW_POINTER_DATAGRAM_CHANNEL,
            Self::Audio => AUDIO_DATAGRAM_CHANNEL,
        }
    }

    /// Returns the [`TrafficClass`] corresponding to this datagram channel.
    #[must_use]
    pub const fn traffic_class(self) -> TrafficClass {
        match self {
            Self::PointerPosition | Self::WindowPointer => TrafficClass::PointerPosition,
            Self::VideoMedia | Self::WindowVideo | Self::Audio => TrafficClass::VideoMedia,
        }
    }
}

/// Classifies an incoming QUIC datagram for protocol `1.0` by inspecting its leading channel
/// prefix byte.
///
/// Only v1.0 channels (`1` and `2`) are accepted; v1.1+ channels (`3`, `4`, `5`) require
/// [`classify_datagram_channel_for_version`] with a negotiated version `>= 1.1`.
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `bytes` is empty, or
/// [`ProtocolError::InvalidTag`] with `kind = "datagram_channel"` if the leading byte does not
/// match a v1.0 datagram channel.
pub fn classify_datagram_channel(bytes: &[u8]) -> Result<DatagramChannel, ProtocolError> {
    classify_datagram_channel_for_version(bytes, ProtocolVersion::V1_0)
}

/// Classifies an incoming QUIC datagram under the negotiated [`ProtocolVersion`].
///
/// On protocol `1.0`, channels `3`, `4`, and `5` are strictly rejected as invalid tags. On
/// protocol `1.1+` (`version.supports_apps()`), they classify as [`DatagramChannel::WindowVideo`],
/// [`DatagramChannel::WindowPointer`], and [`DatagramChannel::Audio`].
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `bytes` is empty, or
/// [`ProtocolError::InvalidTag`] with `kind = "datagram_channel"` if the leading byte is not
/// valid for `version`.
pub fn classify_datagram_channel_for_version(
    bytes: &[u8],
    version: ProtocolVersion,
) -> Result<DatagramChannel, ProtocolError> {
    let Some(&channel) = bytes.first() else {
        return Err(ProtocolError::EmptyPayload);
    };

    match channel {
        POINTER_DATAGRAM_CHANNEL => Ok(DatagramChannel::PointerPosition),
        VIDEO_DATAGRAM_CHANNEL => Ok(DatagramChannel::VideoMedia),
        WINDOW_VIDEO_DATAGRAM_CHANNEL if version.supports_apps() => {
            Ok(DatagramChannel::WindowVideo)
        }
        WINDOW_POINTER_DATAGRAM_CHANNEL if version.supports_apps() => {
            Ok(DatagramChannel::WindowPointer)
        }
        AUDIO_DATAGRAM_CHANNEL if version.supports_apps() => Ok(DatagramChannel::Audio),
        other => Err(ProtocolError::InvalidTag {
            kind: "datagram_channel",
            value: other,
        }),
    }
}

/// Absolute normalized pointer position sample sent over unreliable QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerPositionDatagram {
    /// Monotonically increasing pointer sample sequence number.
    pub sequence: u64,
    /// Normalized horizontal coordinate (`0` = left edge, `u16::MAX` = right edge).
    pub x_norm: u16,
    /// Normalized vertical coordinate (`0` = top edge, `u16::MAX` = bottom edge).
    pub y_norm: u16,
    /// Client monotonic timestamp in microseconds when the pointer position was sampled.
    pub client_ts_us: u64,
}

/// Encodes a [`PointerPositionDatagram`] into its fixed 21-byte big-endian wire representation.
#[must_use]
pub fn encode_pointer_datagram(pos: &PointerPositionDatagram) -> [u8; POINTER_DATAGRAM_LEN] {
    let mut buf = [0u8; POINTER_DATAGRAM_LEN];
    buf[0] = POINTER_DATAGRAM_CHANNEL;
    buf[1..9].copy_from_slice(&pos.sequence.to_be_bytes());
    buf[9..11].copy_from_slice(&pos.x_norm.to_be_bytes());
    buf[11..13].copy_from_slice(&pos.y_norm.to_be_bytes());
    buf[13..21].copy_from_slice(&pos.client_ts_us.to_be_bytes());
    buf
}

/// Decodes and validates a fixed-length pointer position datagram.
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if `bytes` is empty,
/// [`ProtocolError::InvalidDatagramChannel`] if the channel byte is not
/// [`POINTER_DATAGRAM_CHANNEL`], [`ProtocolError::TruncatedFrame`] if `bytes` is shorter than
/// [`POINTER_DATAGRAM_LEN`], or [`ProtocolError::TrailingBytes`] if `bytes` is longer than
/// [`POINTER_DATAGRAM_LEN`].
pub fn decode_pointer_datagram(bytes: &[u8]) -> Result<PointerPositionDatagram, ProtocolError> {
    if bytes.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if bytes[0] != POINTER_DATAGRAM_CHANNEL {
        return Err(ProtocolError::InvalidDatagramChannel {
            expected: POINTER_DATAGRAM_CHANNEL,
            actual: bytes[0],
        });
    }
    if bytes.len() < POINTER_DATAGRAM_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected_at_least: POINTER_DATAGRAM_LEN,
            actual: bytes.len(),
        });
    }
    if bytes.len() > POINTER_DATAGRAM_LEN {
        return Err(ProtocolError::TrailingBytes {
            count: bytes.len() - POINTER_DATAGRAM_LEN,
        });
    }

    let sequence = u64::from_be_bytes([
        bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8],
    ]);
    let x_norm = u16::from_be_bytes([bytes[9], bytes[10]]);
    let y_norm = u16::from_be_bytes([bytes[11], bytes[12]]);
    let client_ts_us = u64::from_be_bytes([
        bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19], bytes[20],
    ]);

    Ok(PointerPositionDatagram {
        sequence,
        x_norm,
        y_norm,
        client_ts_us,
    })
}

/// Stateful sequence filter that accepts only strictly newer pointer position datagrams.
///
/// Because QUIC datagrams may arrive out of order or be duplicated, the host passes each decoded
/// [`PointerPositionDatagram`] through this filter before injecting cursor motion so stale
/// positions never pull the cursor backwards.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PointerOrderFilter {
    last_sequence: Option<u64>,
    dropped_out_of_order: u64,
}

impl PointerOrderFilter {
    /// Creates a new [`PointerOrderFilter`] with no packets observed yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_sequence: None,
            dropped_out_of_order: 0,
        }
    }

    /// Evaluates `pos` against the highest previously accepted sequence number.
    ///
    /// Always accepts the first packet. Subsequent packets are accepted only when
    /// `pos.sequence > last_sequence`; duplicate or older packets increment the dropped counter
    /// and return `false`.
    pub fn accept(&mut self, pos: &PointerPositionDatagram) -> bool {
        match self.last_sequence {
            None => {
                self.last_sequence = Some(pos.sequence);
                true
            }
            Some(last) if pos.sequence > last => {
                self.last_sequence = Some(pos.sequence);
                true
            }
            Some(_) => {
                self.dropped_out_of_order = self.dropped_out_of_order.saturating_add(1);
                false
            }
        }
    }

    /// Returns the highest accepted pointer sequence number, or `None` if no packet was accepted.
    #[must_use]
    pub const fn last_sequence(&self) -> Option<u64> {
        self.last_sequence
    }

    /// Returns the total count of duplicate or out-of-order pointer datagrams dropped so far.
    #[must_use]
    pub const fn dropped_out_of_order(&self) -> u64 {
        self.dropped_out_of_order
    }
}

/// Discrete mouse button identifiers supported by Quickmote remote input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary (left) mouse button (`BTN_LEFT = 0x110`).
    Left,
    /// Secondary (right) mouse button (`BTN_RIGHT = 0x111`).
    Right,
    /// Middle (wheel) mouse button (`BTN_MIDDLE = 0x112`).
    Middle,
    /// Side / browser-back mouse button (`BTN_SIDE = 0x113`).
    Back,
    /// Extra / browser-forward mouse button (`BTN_EXTRA = 0x114`).
    Forward,
}

impl MouseButton {
    /// Returns a canonical lowercase string name for diagnostics and logging.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
            Self::Back => "back",
            Self::Forward => "forward",
        }
    }

    /// Returns the Linux `input-event-codes.h` evdev button code for this mouse button.
    #[must_use]
    pub const fn linux_evdev_code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
            Self::Back => 0x113,
            Self::Forward => 0x114,
        }
    }
}

/// Press or release transition for a mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ButtonState {
    /// Button transitioned to the released state.
    Released,
    /// Button transitioned to the pressed state.
    Pressed,
}

impl ButtonState {
    /// Returns `true` when this state represents a pressed button.
    #[must_use]
    pub const fn is_pressed(self) -> bool {
        matches!(self, Self::Pressed)
    }
}

/// Key transition state for discrete keyboard events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyState {
    /// Key was released.
    Released,
    /// Key was initially pressed.
    Pressed,
    /// Key emitted an auto-repeat event while held down.
    Repeat,
}

/// Bitmask of active keyboard modifier keys accompanying a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModifierFlags(u8);

impl ModifierFlags {
    /// Shift modifier bit (`1 << 0`).
    pub const SHIFT: Self = Self(1 << 0);
    /// Control modifier bit (`1 << 1`).
    pub const CTRL: Self = Self(1 << 1);
    /// Alt / Option modifier bit (`1 << 2`).
    pub const ALT: Self = Self(1 << 2);
    /// Super / Meta / Command modifier bit (`1 << 3`).
    pub const SUPER: Self = Self(1 << 3);
    /// AltGr (Right Alt / ISO Level 3 Shift) modifier bit (`1 << 4`).
    pub const ALT_GR: Self = Self(1 << 4);
    /// Caps Lock modifier bit (`1 << 5`).
    pub const CAPS_LOCK: Self = Self(1 << 5);

    /// Returns an empty modifier bitmask with no modifiers active.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Constructs a [`ModifierFlags`] value from raw wire bits.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// Returns the raw `u8` bitmask representation.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when every modifier bit set in `other` is also set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise union of two modifier masks (`self | other`).
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the bitwise intersection of two modifier masks (`self & other`).
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Single active finger contact on a virtual multitouch touchpad in top-left normalized
/// coordinates (`0..=65535`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchpadContact {
    /// Stable kernel multitouch slot index (`0..MAX_TOUCHPAD_CONTACTS`).
    pub slot: u8,
    /// Normalized horizontal coordinate (`0` = left edge, `65535` = right edge).
    pub x_norm: u16,
    /// Normalized vertical coordinate (`0` = top edge, `65535` = bottom edge).
    pub y_norm: u16,
}

/// Payload variants transmitted over the reliable `InputEvents` QUIC stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEventPayload {
    /// Mouse button press or release along with normalized pointer coordinates.
    MouseButton {
        /// Mouse button being pressed or released.
        button: MouseButton,
        /// Button transition state.
        state: ButtonState,
        /// Normalized horizontal coordinate (`0..=u16::MAX`).
        x_norm: u16,
        /// Normalized vertical coordinate (`0..=u16::MAX`).
        y_norm: u16,
    },
    /// High-resolution wheel or trackpad scroll delta in 1/120th detent increments.
    MouseScroll {
        /// Horizontal scroll delta in 1/120th detent units.
        dx_120: i32,
        /// Vertical scroll delta in 1/120th detent units.
        dy_120: i32,
    },
    /// Physical keyboard key transition expressed as a Linux evdev keycode.
    KeyEvent {
        /// Linux evdev keycode (e.g. `KEY_A = 30`).
        evdev_code: u16,
        /// Key press, release, or auto-repeat state.
        state: KeyState,
        /// Active keyboard modifiers at the time of the key event.
        modifiers: ModifierFlags,
    },
    /// Direct UTF-8 text entry for composed or layout-dependent characters (e.g. Polish diacritics).
    UnicodeText {
        /// Non-empty UTF-8 text payload (`<= MAX_UNICODE_TEXT_BYTES` bytes).
        text: String,
    },
    /// Safety reset instructing the host to release all currently held keys and mouse buttons.
    ReleaseAll,
    /// Atomic snapshot of active multitouch touchpad contacts (`0..=5`; empty lifts all fingers).
    TouchpadFrame {
        /// Active finger contacts in this frame; an empty slice releases all active slots.
        contacts: Vec<TouchpadContact>,
    },
}

/// Reliable input event envelope exchanged over the `InputEvents` QUIC stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    /// Monotonically increasing reliable input event sequence number.
    pub sequence: u64,
    /// Client monotonic timestamp in microseconds when the input event was captured.
    pub client_ts_us: u64,
    /// Event-specific payload.
    pub payload: InputEventPayload,
}

/// Encodes an [`InputEvent`] into a deterministic big-endian length-prefixed wire frame.
///
/// The returned buffer starts with a 4-byte unsigned big-endian payload length followed by the
/// 8-byte `sequence`, 8-byte `client_ts_us`, 1-byte payload tag, and big-endian variant fields.
///
/// # Errors
///
/// Returns [`ProtocolError::EmptyPayload`] if a [`InputEventPayload::UnicodeText`] event has an
/// empty string, [`ProtocolError::FieldTooLarge`] if `UnicodeText` exceeds
/// [`MAX_UNICODE_TEXT_BYTES`] or `TouchpadFrame` has more than [`MAX_TOUCHPAD_CONTACTS`] contacts,
/// [`ProtocolError::InvalidTouchpadSlot`] if a contact slot is `>= MAX_TOUCHPAD_CONTACTS`,
/// [`ProtocolError::DuplicateTouchpadSlot`] if two contacts in the same frame share a slot, or
/// [`ProtocolError::FrameTooLarge`] if the total encoded payload exceeds [`MAX_INPUT_EVENT_BYTES`].
pub fn encode_input_event(event: &InputEvent) -> Result<Vec<u8>, ProtocolError> {
    let mut payload = Vec::with_capacity(32);
    payload.extend_from_slice(&event.sequence.to_be_bytes());
    payload.extend_from_slice(&event.client_ts_us.to_be_bytes());

    match &event.payload {
        InputEventPayload::MouseButton {
            button,
            state,
            x_norm,
            y_norm,
        } => {
            payload.push(TAG_MOUSE_BUTTON);
            payload.push(encode_mouse_button(*button));
            payload.push(encode_button_state(*state));
            payload.extend_from_slice(&x_norm.to_be_bytes());
            payload.extend_from_slice(&y_norm.to_be_bytes());
        }
        InputEventPayload::MouseScroll { dx_120, dy_120 } => {
            payload.push(TAG_MOUSE_SCROLL);
            payload.extend_from_slice(&dx_120.to_be_bytes());
            payload.extend_from_slice(&dy_120.to_be_bytes());
        }
        InputEventPayload::KeyEvent {
            evdev_code,
            state,
            modifiers,
        } => {
            payload.push(TAG_KEY_EVENT);
            payload.extend_from_slice(&evdev_code.to_be_bytes());
            payload.push(encode_key_state(*state));
            payload.push(modifiers.bits());
        }
        InputEventPayload::UnicodeText { text } => {
            if text.is_empty() {
                return Err(ProtocolError::EmptyPayload);
            }
            if text.len() > MAX_UNICODE_TEXT_BYTES {
                return Err(ProtocolError::FieldTooLarge {
                    field: "unicode_text",
                    len: text.len(),
                    max_len: MAX_UNICODE_TEXT_BYTES,
                });
            }
            let text_len = u16::try_from(text.len()).map_err(|_| ProtocolError::FieldTooLarge {
                field: "unicode_text",
                len: text.len(),
                max_len: MAX_UNICODE_TEXT_BYTES,
            })?;
            payload.push(TAG_UNICODE_TEXT);
            payload.extend_from_slice(&text_len.to_be_bytes());
            payload.extend_from_slice(text.as_bytes());
        }
        InputEventPayload::ReleaseAll => {
            payload.push(TAG_RELEASE_ALL);
        }
        InputEventPayload::TouchpadFrame { contacts } => {
            if contacts.len() > MAX_TOUCHPAD_CONTACTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "touchpad_contacts",
                    len: contacts.len(),
                    max_len: MAX_TOUCHPAD_CONTACTS,
                });
            }
            let count = u8::try_from(contacts.len()).map_err(|_| ProtocolError::FieldTooLarge {
                field: "touchpad_contacts",
                len: contacts.len(),
                max_len: MAX_TOUCHPAD_CONTACTS,
            })?;
            let mut seen_slots = 0u8;
            for contact in contacts {
                validate_touchpad_slot(contact.slot, &mut seen_slots)?;
            }
            payload.push(TAG_TOUCHPAD_FRAME);
            payload.push(count);
            for contact in contacts {
                payload.push(contact.slot);
                payload.extend_from_slice(&contact.x_norm.to_be_bytes());
                payload.extend_from_slice(&contact.y_norm.to_be_bytes());
            }
        }
    }

    if payload.len() > MAX_INPUT_EVENT_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_INPUT_EVENT_BYTES,
        });
    }

    let len_u32 = u32::try_from(payload.len()).map_err(|_| ProtocolError::FrameTooLarge {
        len: payload.len(),
        max_len: MAX_INPUT_EVENT_BYTES,
    })?;

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a single length-prefixed reliable input event frame produced by [`encode_input_event`].
///
/// Strictly validates the 4-byte length prefix, enforces [`MAX_INPUT_EVENT_BYTES`], rejects
/// truncated frames and trailing bytes, and validates all wire tags and UTF-8 text payloads.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the frame is truncated, empty, oversized, contains trailing
/// bytes, or holds invalid tags or UTF-8.
pub fn decode_input_event(frame_bytes: &[u8]) -> Result<InputEvent, ProtocolError> {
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
    if payload_len > MAX_INPUT_EVENT_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_INPUT_EVENT_BYTES,
        });
    }

    let expected_total = 4usize
        .checked_add(payload_len)
        .ok_or(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_INPUT_EVENT_BYTES,
        })?;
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

    decode_input_event_payload(&frame_bytes[4..expected_total])
}

/// Decodes a single reliable input event payload (without the leading 4-byte length prefix).
///
/// Intended for async QUIC stream readers that read the 4-byte big-endian length prefix first and
/// then read the exact payload bytes into a buffer.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the payload is empty, oversized, truncated, contains trailing
/// bytes, or holds invalid tags, empty/oversized `UnicodeText`, invalid UTF-8, or invalid/duplicate
/// `TouchpadFrame` slots or contact counts.
pub fn decode_input_event_payload(payload: &[u8]) -> Result<InputEvent, ProtocolError> {
    if payload.is_empty() {
        return Err(ProtocolError::EmptyPayload);
    }
    if payload.len() > MAX_INPUT_EVENT_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max_len: MAX_INPUT_EVENT_BYTES,
        });
    }

    let mut reader = Reader::new(payload);
    let sequence = reader.read_u64()?;
    let client_ts_us = reader.read_u64()?;
    let tag = reader.read_u8()?;

    let event_payload = match tag {
        TAG_MOUSE_BUTTON => {
            let button = decode_mouse_button(reader.read_u8()?)?;
            let state = decode_button_state(reader.read_u8()?)?;
            let x_norm = reader.read_u16()?;
            let y_norm = reader.read_u16()?;
            InputEventPayload::MouseButton {
                button,
                state,
                x_norm,
                y_norm,
            }
        }
        TAG_MOUSE_SCROLL => {
            let dx_120 = reader.read_i32()?;
            let dy_120 = reader.read_i32()?;
            InputEventPayload::MouseScroll { dx_120, dy_120 }
        }
        TAG_KEY_EVENT => {
            let evdev_code = reader.read_u16()?;
            let state = decode_key_state(reader.read_u8()?)?;
            let modifiers = ModifierFlags::from_bits(reader.read_u8()?);
            InputEventPayload::KeyEvent {
                evdev_code,
                state,
                modifiers,
            }
        }
        TAG_UNICODE_TEXT => {
            let len = usize::from(reader.read_u16()?);
            if len == 0 {
                return Err(ProtocolError::EmptyPayload);
            }
            if len > MAX_UNICODE_TEXT_BYTES {
                return Err(ProtocolError::FieldTooLarge {
                    field: "unicode_text",
                    len,
                    max_len: MAX_UNICODE_TEXT_BYTES,
                });
            }
            let slice = reader.read_slice(len)?;
            let text = std::str::from_utf8(slice)
                .map(ToOwned::to_owned)
                .map_err(|_| ProtocolError::InvalidUtf8 {
                    field: "unicode_text",
                })?;
            InputEventPayload::UnicodeText { text }
        }
        TAG_RELEASE_ALL => InputEventPayload::ReleaseAll,
        TAG_TOUCHPAD_FRAME => {
            let count = usize::from(reader.read_u8()?);
            if count > MAX_TOUCHPAD_CONTACTS {
                return Err(ProtocolError::FieldTooLarge {
                    field: "touchpad_contacts",
                    len: count,
                    max_len: MAX_TOUCHPAD_CONTACTS,
                });
            }
            let expected_bytes = count * TOUCHPAD_CONTACT_WIRE_LEN;
            if reader.remaining() < expected_bytes {
                return Err(ProtocolError::TruncatedFrame {
                    expected_at_least: payload.len() + (expected_bytes - reader.remaining()),
                    actual: payload.len(),
                });
            }
            if reader.remaining() > expected_bytes {
                return Err(ProtocolError::TrailingBytes {
                    count: reader.remaining() - expected_bytes,
                });
            }
            let mut contacts = Vec::with_capacity(count);
            let mut seen_slots = 0u8;
            for _ in 0..count {
                let slot = reader.read_u8()?;
                validate_touchpad_slot(slot, &mut seen_slots)?;
                let x_norm = reader.read_u16()?;
                let y_norm = reader.read_u16()?;
                contacts.push(TouchpadContact {
                    slot,
                    x_norm,
                    y_norm,
                });
            }
            InputEventPayload::TouchpadFrame { contacts }
        }
        other => {
            return Err(ProtocolError::InvalidTag {
                kind: "input_event",
                value: other,
            });
        }
    };

    if reader.remaining() > 0 {
        return Err(ProtocolError::TrailingBytes {
            count: reader.remaining(),
        });
    }

    Ok(InputEvent {
        sequence,
        client_ts_us,
        payload: event_payload,
    })
}

const fn validate_touchpad_slot(slot: u8, seen_slots: &mut u8) -> Result<(), ProtocolError> {
    if (slot as usize) >= MAX_TOUCHPAD_CONTACTS {
        return Err(ProtocolError::InvalidTouchpadSlot {
            slot,
            max_slots: MAX_TOUCHPAD_CONTACTS,
        });
    }
    let bit = 1u8 << slot;
    if (*seen_slots & bit) != 0 {
        return Err(ProtocolError::DuplicateTouchpadSlot { slot });
    }
    *seen_slots |= bit;
    Ok(())
}

const fn encode_mouse_button(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 3,
        MouseButton::Back => 4,
        MouseButton::Forward => 5,
    }
}

const fn decode_mouse_button(value: u8) -> Result<MouseButton, ProtocolError> {
    match value {
        1 => Ok(MouseButton::Left),
        2 => Ok(MouseButton::Right),
        3 => Ok(MouseButton::Middle),
        4 => Ok(MouseButton::Back),
        5 => Ok(MouseButton::Forward),
        _ => Err(ProtocolError::InvalidTag {
            kind: "mouse_button",
            value,
        }),
    }
}

const fn encode_button_state(state: ButtonState) -> u8 {
    match state {
        ButtonState::Released => 0,
        ButtonState::Pressed => 1,
    }
}

const fn decode_button_state(value: u8) -> Result<ButtonState, ProtocolError> {
    match value {
        0 => Ok(ButtonState::Released),
        1 => Ok(ButtonState::Pressed),
        _ => Err(ProtocolError::InvalidTag {
            kind: "button_state",
            value,
        }),
    }
}

const fn encode_key_state(state: KeyState) -> u8 {
    match state {
        KeyState::Released => 0,
        KeyState::Pressed => 1,
        KeyState::Repeat => 2,
    }
}

const fn decode_key_state(value: u8) -> Result<KeyState, ProtocolError> {
    match value {
        0 => Ok(KeyState::Released),
        1 => Ok(KeyState::Pressed),
        2 => Ok(KeyState::Repeat),
        _ => Err(ProtocolError::InvalidTag {
            kind: "key_state",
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

    fn read_u16(&mut self) -> Result<u16, ProtocolError> {
        let slice = self.read_slice(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn read_i32(&mut self) -> Result<i32, ProtocolError> {
        let slice = self.read_slice(4)?;
        Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, ProtocolError> {
        let slice = self.read_slice(8)?;
        Ok(u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }
}
