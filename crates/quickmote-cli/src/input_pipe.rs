//! Wire parser and translator for the Quickmote M3 viewer stdout input pipe protocol
//! (`QM3P` pointer packets and `QM3I` JSON discrete event packets).
//!
//! Matches `apps/macos-viewer/Sources/QuickmoteViewerCore/InputPipeProtocol.swift` byte-for-byte.

use std::io::Read;

use quickmote_input::{InputTranslator, LinuxKeyInput, LinuxToMacInputTranslator, MacKeyInput};
use quickmote_probe::sanitize::{json_quote, parse_json, JsonValue};
use quickmote_protocol::{
    ButtonState, InputEventPayload, KeyState, ModifierFlags, MouseButton, PointerPositionDatagram,
    TouchpadContact, MAX_TOUCHPAD_CONTACTS, MAX_UNICODE_TEXT_BYTES,
};

use crate::error::M2Error;

/// Fixed 8-byte header size (`4-byte magic + 4-byte big-endian payload length`).
pub const PIPE_INPUT_HEADER_BYTES: usize = 8;

/// Wire magic bytes for an absolute pointer position packet (`"QM3P"`).
pub const PIPE_MAGIC_INPUT_POINTER: &[u8; 4] = b"QM3P";

/// Wire magic bytes for a discrete UTF-8 JSON input event packet (`"QM3I"`).
pub const PIPE_MAGIC_INPUT_EVENT: &[u8; 4] = b"QM3I";

/// Wire magic bytes for a binary multitouch touchpad contact snapshot (`"QM3T"`).
pub const PIPE_MAGIC_INPUT_TOUCHPAD: &[u8; 4] = b"QM3T";

/// Exact payload length for a `"QM3P"` pointer packet (`x_norm: u16 + y_norm: u16 + client_ts_us: u64`).
pub const PIPE_INPUT_POINTER_PAYLOAD_BYTES: u32 = 12;

/// Minimum payload length for a `"QM3T"` binary touchpad frame (`client_ts_us: u64 + count: u8`).
pub const PIPE_INPUT_TOUCHPAD_MIN_PAYLOAD_BYTES: u32 = 9;

/// Maximum payload length for a `"QM3T"` binary touchpad frame (`9 + MAX_TOUCHPAD_CONTACTS * 5`).
pub const PIPE_INPUT_TOUCHPAD_MAX_PAYLOAD_BYTES: u32 = 34;

/// Maximum permitted payload length for a `"QM3I"` JSON input event packet (64 KiB).
pub const PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES: u32 = 65_536;

/// Decoded input message emitted by `QuickmoteViewer` over its standard output pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerInputMessage {
    /// App content size in logical pixels, excluding native title bar and borders.
    AppResize {
        /// Width of the client viewport.
        width: u16,
        /// Height of the client viewport.
        height: u16,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Explicit Seamless App window close (`X` button; `QM3I` with `"kind": "app_close"`).
    AppClose {
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Absolute normalized pointer position update (`QM3P`).
    Pointer {
        /// Normalized horizontal coordinate (`0..=u16::MAX`).
        x_norm: u16,
        /// Normalized vertical coordinate (`0..=u16::MAX`).
        y_norm: u16,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Mouse button press or release (`QM3I` with `"kind": "mouse_button"`).
    MouseButton {
        /// Mouse button identifier.
        button: MouseButton,
        /// Press or release transition state.
        state: ButtonState,
        /// Normalized horizontal coordinate (`0..=u16::MAX`).
        x_norm: u16,
        /// Normalized vertical coordinate (`0..=u16::MAX`).
        y_norm: u16,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// High-resolution wheel or trackpad scroll delta (`QM3I` with `"kind": "mouse_scroll"`).
    MouseScroll {
        /// Horizontal scroll delta in 1/120th detent units.
        dx_120: i32,
        /// Vertical scroll delta in 1/120th detent units.
        dy_120: i32,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Raw macOS keyboard event (`QM3I` with `"kind": "key"`).
    Key {
        /// macOS virtual keycode (`kVK_*`).
        mac_keycode: u16,
        /// Press, release, or repeat state.
        state: KeyState,
        /// Active keyboard modifier bitmask.
        modifiers: ModifierFlags,
        /// Optional composed characters reported by macOS.
        characters: Option<String>,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Raw Linux keyboard event (`QM3I` with `"kind": "linux_key"`).
    LinuxKey {
        /// Linux evdev keycode (`xkb_hardware_keycode - 8`).
        evdev_code: u16,
        /// Press, release, or repeat state.
        state: KeyState,
        /// Active keyboard modifier bitmask.
        modifiers: ModifierFlags,
        /// Optional composed printable/Polish character reported by GTK4/XKB.
        characters: Option<String>,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Direct composed UTF-8 text entry (`QM3I` with `"kind": "unicode_text"`).
    UnicodeText {
        /// UTF-8 text string (including composed Polish diacritics).
        text: String,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Focus-loss safety release of all held keys and buttons (`QM3I` with `"kind": "release_all"`).
    ReleaseAll {
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
    /// Atomic multitouch touchpad contact snapshot (`QM3T`, empty lifts all fingers).
    TouchpadFrame {
        /// Active finger contacts in top-left normalized coordinates (`0..=65535`).
        contacts: Vec<TouchpadContact>,
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
    },
}

/// Translated output produced by [`translate_viewer_input`] ready for QUIC transmission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslatedViewerInput {
    /// Layout request for the app control stream, never a desktop input event.
    AppResize(u16, u16),
    /// Explicit Seamless App window close for the app control stream, never a desktop input event.
    AppClose,
    /// Unreliable pointer position datagram (`sequence` is initialized to `0` for the sender to stamp).
    Pointer(PointerPositionDatagram),
    /// Zero or more reliable discrete input payloads with the originating client timestamp.
    Events {
        /// Client monotonic timestamp in microseconds.
        client_ts_us: u64,
        /// Translated [`InputEventPayload`] sequence for the priority-30 `InputEvents` stream.
        payloads: Vec<InputEventPayload>,
    },
}

/// Translates a [`ViewerInputMessage`] from the macOS viewer pipe into QUIC wire payloads using
/// `translator`.
///
/// For [`ViewerInputMessage::Pointer`], returns [`TranslatedViewerInput::Pointer`] with
/// `sequence: 0` (callers assign a monotonically increasing sequence before calling
/// `send_pointer_position`).
///
/// For [`ViewerInputMessage::UnicodeText`], empty strings emit zero payloads and strings exceeding
/// [`MAX_UNICODE_TEXT_BYTES`] are split safely along UTF-8 character boundaries into multiple
/// [`InputEventPayload::UnicodeText`] payloads.
#[must_use]
pub fn translate_viewer_input(
    msg: ViewerInputMessage,
    translator: &mut InputTranslator,
) -> TranslatedViewerInput {
    match msg {
        ViewerInputMessage::AppResize { width, height, .. } => {
            TranslatedViewerInput::AppResize(width, height)
        }
        ViewerInputMessage::AppClose { .. } => TranslatedViewerInput::AppClose,
        ViewerInputMessage::Pointer {
            x_norm,
            y_norm,
            client_ts_us,
        } => TranslatedViewerInput::Pointer(PointerPositionDatagram {
            sequence: 0,
            x_norm,
            y_norm,
            client_ts_us,
        }),
        ViewerInputMessage::MouseButton {
            button,
            state,
            x_norm,
            y_norm,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::MouseButton {
                button,
                state,
                x_norm,
                y_norm,
            }],
        },
        ViewerInputMessage::MouseScroll {
            dx_120,
            dy_120,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::MouseScroll { dx_120, dy_120 }],
        },
        ViewerInputMessage::Key {
            mac_keycode,
            state,
            modifiers,
            characters,
            client_ts_us,
        } => {
            let input = MacKeyInput {
                mac_keycode,
                state,
                modifiers,
                characters,
            };
            let payloads = translator.translate_key(&input);
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads,
            }
        }
        ViewerInputMessage::LinuxKey {
            evdev_code,
            state,
            modifiers,
            characters: _,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::KeyEvent {
                evdev_code,
                state,
                modifiers,
            }],
        },
        ViewerInputMessage::UnicodeText { text, client_ts_us } => {
            let payloads = split_unicode_text_payloads(&text);
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads,
            }
        }
        ViewerInputMessage::ReleaseAll { client_ts_us } => {
            let mode = translator.mode().clone();
            *translator = InputTranslator::new(mode);
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads: vec![InputEventPayload::ReleaseAll],
            }
        }
        ViewerInputMessage::TouchpadFrame {
            contacts,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::TouchpadFrame { contacts }],
        },
    }
}

/// Translates a [`ViewerInputMessage`] from the Linux GTK4 viewer pipe into QUIC wire payloads
/// using `translator` (targeting a macOS host).
///
/// Handles [`ViewerInputMessage::LinuxKey`] through [`LinuxToMacInputTranslator::translate_key`],
/// resets translator state on [`ViewerInputMessage::ReleaseAll`], and forwards pointer, mouse,
/// scroll, Unicode text, and touchpad frames identically to [`translate_viewer_input`].
#[must_use]
pub fn translate_linux_viewer_input(
    msg: ViewerInputMessage,
    translator: &mut LinuxToMacInputTranslator,
) -> TranslatedViewerInput {
    match msg {
        ViewerInputMessage::AppResize { width, height, .. } => {
            TranslatedViewerInput::AppResize(width, height)
        }
        ViewerInputMessage::AppClose { .. } => TranslatedViewerInput::AppClose,
        ViewerInputMessage::Pointer {
            x_norm,
            y_norm,
            client_ts_us,
        } => TranslatedViewerInput::Pointer(PointerPositionDatagram {
            sequence: 0,
            x_norm,
            y_norm,
            client_ts_us,
        }),
        ViewerInputMessage::MouseButton {
            button,
            state,
            x_norm,
            y_norm,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::MouseButton {
                button,
                state,
                x_norm,
                y_norm,
            }],
        },
        ViewerInputMessage::MouseScroll {
            dx_120,
            dy_120,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::MouseScroll { dx_120, dy_120 }],
        },
        ViewerInputMessage::LinuxKey {
            evdev_code,
            state,
            modifiers,
            characters,
            client_ts_us,
        } => {
            let input = LinuxKeyInput {
                evdev_code,
                state,
                modifiers,
                characters,
            };
            let payloads = translator.translate_key(&input);
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads,
            }
        }
        ViewerInputMessage::Key {
            mac_keycode,
            state,
            modifiers,
            characters,
            client_ts_us,
        } => {
            let mut mac_translator =
                InputTranslator::new(quickmote_input::KeyMappingMode::Physical);
            let payloads = mac_translator.translate_key(&MacKeyInput {
                mac_keycode,
                state,
                modifiers,
                characters,
            });
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads,
            }
        }
        ViewerInputMessage::UnicodeText { text, client_ts_us } => {
            let payloads = split_unicode_text_payloads(&text);
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads,
            }
        }
        ViewerInputMessage::ReleaseAll { client_ts_us } => {
            translator.reset();
            TranslatedViewerInput::Events {
                client_ts_us,
                payloads: vec![InputEventPayload::ReleaseAll],
            }
        }
        ViewerInputMessage::TouchpadFrame {
            contacts,
            client_ts_us,
        } => TranslatedViewerInput::Events {
            client_ts_us,
            payloads: vec![InputEventPayload::TouchpadFrame { contacts }],
        },
    }
}

fn split_unicode_text_payloads(text: &str) -> Vec<InputEventPayload> {
    if text.is_empty() {
        return Vec::new();
    }
    if text.len() <= MAX_UNICODE_TEXT_BYTES {
        return vec![InputEventPayload::UnicodeText {
            text: text.to_string(),
        }];
    }

    let mut payloads = Vec::new();
    let mut chunk = String::new();
    for ch in text.chars() {
        let ch_len = ch.len_utf8();
        if !chunk.is_empty() && chunk.len() + ch_len > MAX_UNICODE_TEXT_BYTES {
            payloads.push(InputEventPayload::UnicodeText {
                text: std::mem::take(&mut chunk),
            });
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        payloads.push(InputEventPayload::UnicodeText { text: chunk });
    }
    payloads
}

/// Encodes a [`ViewerInputMessage`] into its big-endian `QM3P` / `QM3I` binary pipe wire format.
///
/// # Errors
///
/// Returns [`M2Error::Sink`] if the serialized JSON payload exceeds
/// [`PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES`].
pub fn encode_viewer_input(msg: &ViewerInputMessage) -> Result<Vec<u8>, M2Error> {
    match msg {
        ViewerInputMessage::AppResize { width, height, client_ts_us } => frame_event_json(&format!(
            "{{\"kind\":\"app_resize\",\"width\":{width},\"height\":{height},\"client_ts_us\":{client_ts_us}}}"
        )),
        ViewerInputMessage::AppClose { client_ts_us } => frame_event_json(&format!(
            "{{\"kind\":\"app_close\",\"client_ts_us\":{client_ts_us}}}"
        )),
        ViewerInputMessage::Pointer {
            x_norm,
            y_norm,
            client_ts_us,
        } => {
            let mut out = Vec::with_capacity(
                PIPE_INPUT_HEADER_BYTES + PIPE_INPUT_POINTER_PAYLOAD_BYTES as usize,
            );
            out.extend_from_slice(PIPE_MAGIC_INPUT_POINTER);
            out.extend_from_slice(&PIPE_INPUT_POINTER_PAYLOAD_BYTES.to_be_bytes());
            out.extend_from_slice(&x_norm.to_be_bytes());
            out.extend_from_slice(&y_norm.to_be_bytes());
            out.extend_from_slice(&client_ts_us.to_be_bytes());
            Ok(out)
        }
        ViewerInputMessage::MouseButton {
            button,
            state,
            x_norm,
            y_norm,
            client_ts_us,
        } => {
            let state_str = match state {
                ButtonState::Pressed => "pressed",
                ButtonState::Released => "released",
            };
            let json = format!(
                "{{\"kind\":\"mouse_button\",\"button\":\"{}\",\"state\":\"{}\",\"x_norm\":{},\"y_norm\":{},\"client_ts_us\":{}}}",
                button.as_str(),
                state_str,
                x_norm,
                y_norm,
                client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::MouseScroll {
            dx_120,
            dy_120,
            client_ts_us,
        } => {
            let json = format!(
                "{{\"kind\":\"mouse_scroll\",\"dx_120\":{},\"dy_120\":{},\"client_ts_us\":{}}}",
                dx_120, dy_120, client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::Key {
            mac_keycode,
            state,
            modifiers,
            characters,
            client_ts_us,
        } => {
            let state_str = match state {
                KeyState::Pressed => "pressed",
                KeyState::Released => "released",
                KeyState::Repeat => "repeat",
            };
            let chars_json = match characters {
                Some(s) => escape_json_string(s),
                None => "null".to_string(),
            };
            let json = format!(
                "{{\"kind\":\"key\",\"mac_keycode\":{},\"state\":\"{}\",\"modifiers\":{},\"characters\":{},\"client_ts_us\":{}}}",
                mac_keycode,
                state_str,
                modifiers.bits(),
                chars_json,
                client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::LinuxKey {
            evdev_code,
            state,
            modifiers,
            characters,
            client_ts_us,
        } => {
            let state_str = match state {
                KeyState::Pressed => "pressed",
                KeyState::Released => "released",
                KeyState::Repeat => "repeat",
            };
            let chars_json = match characters {
                Some(s) => escape_json_string(s),
                None => "null".to_string(),
            };
            let json = format!(
                "{{\"kind\":\"linux_key\",\"evdev_code\":{},\"state\":\"{}\",\"modifiers\":{},\"characters\":{},\"client_ts_us\":{}}}",
                evdev_code,
                state_str,
                modifiers.bits(),
                chars_json,
                client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::UnicodeText { text, client_ts_us } => {
            let json = format!(
                "{{\"kind\":\"unicode_text\",\"text\":{},\"client_ts_us\":{}}}",
                escape_json_string(text),
                client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::ReleaseAll { client_ts_us } => {
            let json = format!(
                "{{\"kind\":\"release_all\",\"client_ts_us\":{}}}",
                client_ts_us
            );
            frame_event_json(&json)
        }
        ViewerInputMessage::TouchpadFrame {
            contacts,
            client_ts_us,
        } => encode_touchpad_frame(contacts, *client_ts_us),
    }
}

fn encode_touchpad_frame(
    contacts: &[TouchpadContact],
    client_ts_us: u64,
) -> Result<Vec<u8>, M2Error> {
    if contacts.len() > MAX_TOUCHPAD_CONTACTS {
        return Err(M2Error::Sink(format!(
            "QM3T touchpad frame contact count ({}) exceeds limit ({MAX_TOUCHPAD_CONTACTS})",
            contacts.len()
        )));
    }
    let mut seen_slots = [false; MAX_TOUCHPAD_CONTACTS];
    for contact in contacts {
        let slot_idx = usize::from(contact.slot);
        if slot_idx >= MAX_TOUCHPAD_CONTACTS {
            return Err(M2Error::Sink(format!(
                "QM3T touchpad slot {} exceeds max slot {}",
                contact.slot,
                MAX_TOUCHPAD_CONTACTS - 1
            )));
        }
        if seen_slots[slot_idx] {
            return Err(M2Error::Sink(format!(
                "QM3T touchpad frame contains duplicate slot {}",
                contact.slot
            )));
        }
        seen_slots[slot_idx] = true;
    }

    let payload_len = 9usize + contacts.len() * 5;
    let payload_len_u32 = u32::try_from(payload_len)
        .map_err(|_| M2Error::Sink("QM3T touchpad payload exceeds u32 length".to_string()))?;
    let count_u8 = u8::try_from(contacts.len())
        .map_err(|_| M2Error::Sink("QM3T touchpad count exceeds u8".to_string()))?;

    let mut out = Vec::with_capacity(PIPE_INPUT_HEADER_BYTES + payload_len);
    out.extend_from_slice(PIPE_MAGIC_INPUT_TOUCHPAD);
    out.extend_from_slice(&payload_len_u32.to_be_bytes());
    out.extend_from_slice(&client_ts_us.to_be_bytes());
    out.push(count_u8);
    for contact in contacts {
        out.push(contact.slot);
        out.extend_from_slice(&contact.x_norm.to_be_bytes());
        out.extend_from_slice(&contact.y_norm.to_be_bytes());
    }
    Ok(out)
}

fn frame_event_json(json: &str) -> Result<Vec<u8>, M2Error> {
    let bytes = json.as_bytes();
    if bytes.is_empty() {
        return Err(M2Error::Sink(
            "QM3I input event payload must not be empty".to_string(),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| M2Error::Sink("QM3I input event payload exceeds u32 length".to_string()))?;
    if len > PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES {
        return Err(M2Error::Sink(format!(
            "QM3I input event payload size ({len} bytes) exceeds limit ({PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES} bytes)"
        )));
    }
    let mut out = Vec::with_capacity(PIPE_INPUT_HEADER_BYTES + bytes.len());
    out.extend_from_slice(PIPE_MAGIC_INPUT_EVENT);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(out)
}

fn escape_json_string(input: &str) -> String {
    json_quote(input)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputPacketKind {
    Pointer,
    Event,
    Touchpad,
}

fn parse_and_validate_header(
    header: &[u8; PIPE_INPUT_HEADER_BYTES],
) -> Result<(InputPacketKind, usize), M2Error> {
    let magic = [header[0], header[1], header[2], header[3]];
    let payload_len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);

    let kind = if &magic == PIPE_MAGIC_INPUT_POINTER {
        if payload_len != PIPE_INPUT_POINTER_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM3P pointer payload length must be {PIPE_INPUT_POINTER_PAYLOAD_BYTES} bytes, got {payload_len}"
            )));
        }
        InputPacketKind::Pointer
    } else if &magic == PIPE_MAGIC_INPUT_EVENT {
        if payload_len == 0 {
            return Err(M2Error::Sink(
                "QM3I input event payload must not be empty".to_string(),
            ));
        }
        if payload_len > PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES {
            return Err(M2Error::Sink(format!(
                "QM3I input event payload length ({payload_len} bytes) exceeds limit ({PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES} bytes)"
            )));
        }
        InputPacketKind::Event
    } else if &magic == PIPE_MAGIC_INPUT_TOUCHPAD {
        if !(PIPE_INPUT_TOUCHPAD_MIN_PAYLOAD_BYTES..=PIPE_INPUT_TOUCHPAD_MAX_PAYLOAD_BYTES)
            .contains(&payload_len)
        {
            return Err(M2Error::Sink(format!(
                "QM3T touchpad payload length ({payload_len} bytes) outside valid range {PIPE_INPUT_TOUCHPAD_MIN_PAYLOAD_BYTES}..={PIPE_INPUT_TOUCHPAD_MAX_PAYLOAD_BYTES}"
            )));
        }
        InputPacketKind::Touchpad
    } else {
        return Err(M2Error::Sink(format!(
            "invalid input pipe magic bytes: {:02X}{:02X}{:02X}{:02X}",
            magic[0], magic[1], magic[2], magic[3]
        )));
    };

    Ok((kind, payload_len as usize))
}

fn decode_packet_payload(
    kind: InputPacketKind,
    payload: &[u8],
) -> Result<ViewerInputMessage, M2Error> {
    match kind {
        InputPacketKind::Pointer => decode_pointer_payload(payload),
        InputPacketKind::Event => decode_event_payload(payload),
        InputPacketKind::Touchpad => decode_touchpad_payload(payload),
    }
}

fn decode_touchpad_payload(payload: &[u8]) -> Result<ViewerInputMessage, M2Error> {
    if payload.len() < PIPE_INPUT_TOUCHPAD_MIN_PAYLOAD_BYTES as usize {
        return Err(M2Error::Sink(format!(
            "QM3T touchpad payload too short: {} bytes",
            payload.len()
        )));
    }
    let client_ts_us = u64::from_be_bytes([
        payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
        payload[7],
    ]);
    let count = usize::from(payload[8]);
    if count > MAX_TOUCHPAD_CONTACTS {
        return Err(M2Error::Sink(format!(
            "QM3T touchpad contact count ({count}) exceeds limit ({MAX_TOUCHPAD_CONTACTS})"
        )));
    }
    let expected_len = 9usize + count * 5;
    if payload.len() != expected_len {
        return Err(M2Error::Sink(format!(
            "QM3T touchpad payload length mismatch: expected {expected_len} bytes for {count} contacts, got {}",
            payload.len()
        )));
    }

    let mut seen_slots = [false; MAX_TOUCHPAD_CONTACTS];
    let mut contacts = Vec::with_capacity(count);
    for idx in 0..count {
        let base = 9 + idx * 5;
        let slot = payload[base];
        let slot_idx = usize::from(slot);
        if slot_idx >= MAX_TOUCHPAD_CONTACTS {
            return Err(M2Error::Sink(format!(
                "QM3T touchpad slot {slot} exceeds max slot {}",
                MAX_TOUCHPAD_CONTACTS - 1
            )));
        }
        if seen_slots[slot_idx] {
            return Err(M2Error::Sink(format!(
                "QM3T touchpad frame contains duplicate slot {slot}"
            )));
        }
        seen_slots[slot_idx] = true;
        let x_norm = u16::from_be_bytes([payload[base + 1], payload[base + 2]]);
        let y_norm = u16::from_be_bytes([payload[base + 3], payload[base + 4]]);
        contacts.push(TouchpadContact {
            slot,
            x_norm,
            y_norm,
        });
    }

    Ok(ViewerInputMessage::TouchpadFrame {
        contacts,
        client_ts_us,
    })
}

fn decode_pointer_payload(payload: &[u8]) -> Result<ViewerInputMessage, M2Error> {
    if payload.len() != PIPE_INPUT_POINTER_PAYLOAD_BYTES as usize {
        return Err(M2Error::Sink(format!(
            "QM3P pointer payload expected {PIPE_INPUT_POINTER_PAYLOAD_BYTES} bytes, got {}",
            payload.len()
        )));
    }
    let x_norm = u16::from_be_bytes([payload[0], payload[1]]);
    let y_norm = u16::from_be_bytes([payload[2], payload[3]]);
    let client_ts_us = u64::from_be_bytes([
        payload[4],
        payload[5],
        payload[6],
        payload[7],
        payload[8],
        payload[9],
        payload[10],
        payload[11],
    ]);
    Ok(ViewerInputMessage::Pointer {
        x_norm,
        y_norm,
        client_ts_us,
    })
}

fn decode_event_payload(payload: &[u8]) -> Result<ViewerInputMessage, M2Error> {
    let json_str = std::str::from_utf8(payload)
        .map_err(|err| M2Error::Sink(format!("invalid UTF-8 in QM3I payload: {err}")))?;
    let root = parse_json(json_str)
        .map_err(|err| M2Error::Sink(format!("invalid JSON in QM3I payload: {err}")))?;

    let kind = required_str(&root, "kind")?;
    let client_ts_us = required_u64(&root, "client_ts_us")?;

    match kind {
        "app_resize" => Ok(ViewerInputMessage::AppResize {
            width: required_u16(&root, "width")?,
            height: required_u16(&root, "height")?,
            client_ts_us,
        }),
        "app_close" => Ok(ViewerInputMessage::AppClose { client_ts_us }),
        "mouse_button" => {
            let button = parse_mouse_button(required_str(&root, "button")?)?;
            let state = parse_button_state(required_str(&root, "state")?)?;
            let x_norm = required_u16(&root, "x_norm")?;
            let y_norm = required_u16(&root, "y_norm")?;
            Ok(ViewerInputMessage::MouseButton {
                button,
                state,
                x_norm,
                y_norm,
                client_ts_us,
            })
        }
        "mouse_scroll" => {
            let dx_120 = required_i32(&root, "dx_120")?;
            let dy_120 = required_i32(&root, "dy_120")?;
            Ok(ViewerInputMessage::MouseScroll {
                dx_120,
                dy_120,
                client_ts_us,
            })
        }
        "key" => {
            let mac_keycode = required_u16(&root, "mac_keycode")?;
            let state = parse_key_state(required_str(&root, "state")?)?;
            let modifiers_raw = required_u8(&root, "modifiers")?;
            let characters = optional_str(&root, "characters")?;
            Ok(ViewerInputMessage::Key {
                mac_keycode,
                state,
                modifiers: ModifierFlags::from_bits(modifiers_raw),
                characters,
                client_ts_us,
            })
        }
        "linux_key" => {
            let evdev_code = required_u16(&root, "evdev_code")?;
            let state = parse_key_state(required_str(&root, "state")?)?;
            let modifiers_raw = required_u8(&root, "modifiers")?;
            let characters = optional_str(&root, "characters")?;
            Ok(ViewerInputMessage::LinuxKey {
                evdev_code,
                state,
                modifiers: ModifierFlags::from_bits(modifiers_raw),
                characters,
                client_ts_us,
            })
        }
        "unicode_text" => {
            let text = required_str(&root, "text")?.to_string();
            Ok(ViewerInputMessage::UnicodeText { text, client_ts_us })
        }
        "release_all" => Ok(ViewerInputMessage::ReleaseAll { client_ts_us }),
        unknown => Err(M2Error::Sink(format!(
            "unknown QM3I input event kind `{unknown}`"
        ))),
    }
}

fn required_field<'a>(root: &'a JsonValue, key: &str) -> Result<&'a JsonValue, M2Error> {
    root.get(key)
        .ok_or_else(|| M2Error::Sink(format!("missing required QM3I JSON field `{key}`")))
}

fn required_str<'a>(root: &'a JsonValue, key: &str) -> Result<&'a str, M2Error> {
    required_field(root, key)?
        .as_str()
        .ok_or_else(|| M2Error::Sink(format!("QM3I JSON field `{key}` must be a string")))
}

fn optional_str(root: &JsonValue, key: &str) -> Result<Option<String>, M2Error> {
    match root.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a string or null"
        ))),
    }
}

fn required_number_str<'a>(root: &'a JsonValue, key: &str) -> Result<&'a str, M2Error> {
    match required_field(root, key)? {
        JsonValue::Number(raw) => Ok(raw.as_str()),
        _ => Err(M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a number"
        ))),
    }
}

fn required_u8(root: &JsonValue, key: &str) -> Result<u8, M2Error> {
    let raw = required_number_str(root, key)?;
    raw.parse::<u8>().map_err(|_| {
        M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a valid u8, got `{raw}`"
        ))
    })
}

fn required_u16(root: &JsonValue, key: &str) -> Result<u16, M2Error> {
    let raw = required_number_str(root, key)?;
    raw.parse::<u16>().map_err(|_| {
        M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a valid u16, got `{raw}`"
        ))
    })
}

fn required_u64(root: &JsonValue, key: &str) -> Result<u64, M2Error> {
    let raw = required_number_str(root, key)?;
    raw.parse::<u64>().map_err(|_| {
        M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a valid u64, got `{raw}`"
        ))
    })
}

fn required_i32(root: &JsonValue, key: &str) -> Result<i32, M2Error> {
    let raw = required_number_str(root, key)?;
    raw.parse::<i32>().map_err(|_| {
        M2Error::Sink(format!(
            "QM3I JSON field `{key}` must be a valid i32, got `{raw}`"
        ))
    })
}

fn parse_mouse_button(raw: &str) -> Result<MouseButton, M2Error> {
    match raw {
        "left" => Ok(MouseButton::Left),
        "right" => Ok(MouseButton::Right),
        "middle" => Ok(MouseButton::Middle),
        "back" => Ok(MouseButton::Back),
        "forward" => Ok(MouseButton::Forward),
        other => Err(M2Error::Sink(format!(
            "unknown QM3I mouse button `{other}`"
        ))),
    }
}

fn parse_button_state(raw: &str) -> Result<ButtonState, M2Error> {
    match raw {
        "pressed" => Ok(ButtonState::Pressed),
        "released" => Ok(ButtonState::Released),
        other => Err(M2Error::Sink(format!(
            "unknown QM3I button state `{other}`"
        ))),
    }
}

fn parse_key_state(raw: &str) -> Result<KeyState, M2Error> {
    match raw {
        "pressed" => Ok(KeyState::Pressed),
        "released" => Ok(KeyState::Released),
        "repeat" => Ok(KeyState::Repeat),
        other => Err(M2Error::Sink(format!("unknown QM3I key state `{other}`"))),
    }
}

/// Incremental streaming decoder for `QM3P` / `QM3I` stdout input packets arriving in arbitrary
/// byte chunks.
#[derive(Debug, Default, Clone)]
pub struct InputPipeDecoder {
    buf: Vec<u8>,
    read_offset: usize,
}

impl InputPipeDecoder {
    /// Creates an empty [`InputPipeDecoder`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of unconsumed bytes currently buffered.
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.buf.len().saturating_sub(self.read_offset)
    }

    /// Appends `chunk` to the internal stream buffer and decodes all complete messages available.
    ///
    /// Validates packet magic and payload length bounds immediately upon receiving an 8-byte
    /// header before waiting for oversized or malformed payloads.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Sink`] if a frame header has an unknown magic or out-of-bounds payload
    /// length, or if a `QM3I` JSON payload is invalid.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<ViewerInputMessage>, M2Error> {
        if !chunk.is_empty() {
            self.buf.extend_from_slice(chunk);
        }

        let mut messages = Vec::new();
        while self.buffered_bytes() >= PIPE_INPUT_HEADER_BYTES {
            let start = self.read_offset;
            let header: [u8; PIPE_INPUT_HEADER_BYTES] = self.buf
                [start..start + PIPE_INPUT_HEADER_BYTES]
                .try_into()
                .expect("checked header slice length");
            let (kind, payload_len) = parse_and_validate_header(&header)?;

            let total_len = PIPE_INPUT_HEADER_BYTES + payload_len;
            if self.buffered_bytes() < total_len {
                break;
            }

            let payload_start = start + PIPE_INPUT_HEADER_BYTES;
            let payload_end = payload_start + payload_len;
            let msg = decode_packet_payload(kind, &self.buf[payload_start..payload_end])?;
            self.read_offset = payload_end;
            messages.push(msg);
        }

        self.compact_if_needed();
        Ok(messages)
    }

    fn compact_if_needed(&mut self) {
        if self.read_offset == 0 {
            return;
        }
        if self.read_offset >= self.buf.len() {
            self.buf.clear();
            self.read_offset = 0;
        } else if self.read_offset >= 65_536 {
            self.buf.drain(..self.read_offset);
            self.read_offset = 0;
        }
    }
}

/// Reads and decodes the next `QM3P` or `QM3I` message synchronously from `reader`.
///
/// Returns `Ok(None)` on a clean EOF at a message boundary (0 header bytes read).
///
/// # Errors
///
/// Returns [`M2Error::Sink`] on mid-header/mid-payload truncation, invalid magic, out-of-bounds
/// length, or malformed JSON, and [`M2Error::Io`] on underlying reader failures.
pub fn read_next_viewer_input<R: Read>(
    reader: &mut R,
) -> Result<Option<ViewerInputMessage>, M2Error> {
    let mut header = [0u8; PIPE_INPUT_HEADER_BYTES];
    let mut header_read = 0usize;
    while header_read < PIPE_INPUT_HEADER_BYTES {
        match reader.read(&mut header[header_read..]) {
            Ok(0) => {
                if header_read == 0 {
                    return Ok(None);
                }
                return Err(M2Error::Sink(format!(
                    "input pipe closed mid-header after {header_read} byte(s)"
                )));
            }
            Ok(n) => header_read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(M2Error::Io(err)),
        }
    }

    let (kind, payload_len) = parse_and_validate_header(&header)?;
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload).map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            M2Error::Sink(format!(
                "input pipe closed mid-payload (expected {payload_len} bytes)"
            ))
        } else {
            M2Error::Io(err)
        }
    })?;

    decode_packet_payload(kind, &payload).map(Some)
}
