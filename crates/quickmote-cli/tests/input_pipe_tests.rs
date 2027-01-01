use std::io::Cursor;

use quickmote_cli::error::M2Error;
use quickmote_cli::input_pipe::{
    encode_viewer_input, read_next_viewer_input, translate_viewer_input, InputPipeDecoder,
    TranslatedViewerInput, ViewerInputMessage, PIPE_MAGIC_INPUT_EVENT, PIPE_MAGIC_INPUT_POINTER,
    PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES,
};
use quickmote_input::{evdev, mac, InputTranslator, KeyMappingMode};
use quickmote_protocol::{
    ButtonState, InputEventPayload, KeyState, ModifierFlags, MouseButton, MAX_UNICODE_TEXT_BYTES,
};

#[test]
fn qm3p_and_qm3i_messages_round_trip_byte_for_byte() {
    let messages = vec![
        ViewerInputMessage::Pointer {
            x_norm: 32_768,
            y_norm: 16_384,
            client_ts_us: 1_234_567_890,
        },
        ViewerInputMessage::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Pressed,
            x_norm: 100,
            y_norm: 65_535,
            client_ts_us: 2_000,
        },
        ViewerInputMessage::MouseButton {
            button: MouseButton::Forward,
            state: ButtonState::Released,
            x_norm: 0,
            y_norm: 0,
            client_ts_us: 2_500,
        },
        ViewerInputMessage::MouseScroll {
            dx_120: -240,
            dy_120: 360,
            client_ts_us: 3_000,
        },
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
            characters: Some("C".to_string()),
            client_ts_us: 4_000,
        },
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ESCAPE,
            state: KeyState::Repeat,
            modifiers: ModifierFlags::empty(),
            characters: None,
            client_ts_us: 4_500,
        },
        ViewerInputMessage::UnicodeText {
            text: "zażółć gęślą jaźń — ZAŻÓŁĆ GĘŚLĄ JAŹŃ".to_string(),
            client_ts_us: 5_000,
        },
        ViewerInputMessage::ReleaseAll {
            client_ts_us: 6_000,
        },
        ViewerInputMessage::AppResize {
            width: 1842,
            height: 768,
            client_ts_us: 7_000,
        },
        ViewerInputMessage::AppClose {
            client_ts_us: 8_000,
        },
    ];

    let mut wire = Vec::new();
    for msg in &messages {
        let encoded = encode_viewer_input(msg).expect("encode viewer input");
        wire.extend_from_slice(&encoded);
    }

    // Verify QM3P exact 20-byte big-endian binary layout at start of stream.
    assert_eq!(&wire[0..4], PIPE_MAGIC_INPUT_POINTER);
    assert_eq!(u32::from_be_bytes(wire[4..8].try_into().unwrap()), 12);
    assert_eq!(u16::from_be_bytes(wire[8..10].try_into().unwrap()), 32_768);
    assert_eq!(u16::from_be_bytes(wire[10..12].try_into().unwrap()), 16_384);
    assert_eq!(
        u64::from_be_bytes(wire[12..20].try_into().unwrap()),
        1_234_567_890
    );

    // 1. Decode via synchronous read_next_viewer_input
    let mut cursor = Cursor::new(wire.as_slice());
    let mut decoded_sync = Vec::new();
    while let Some(msg) = read_next_viewer_input(&mut cursor).expect("sync read succeeds") {
        decoded_sync.push(msg);
    }
    assert_eq!(decoded_sync, messages);

    // 2. Decode via incremental InputPipeDecoder fed 1 byte at a time
    let mut decoder = InputPipeDecoder::new();
    let mut decoded_incremental = Vec::new();
    for byte in &wire {
        let batch = decoder.push(&[*byte]).expect("incremental push succeeds");
        decoded_incremental.extend(batch);
    }
    assert_eq!(decoder.buffered_bytes(), 0);
    assert_eq!(decoded_incremental, messages);
}

#[test]
fn input_pipe_parses_swift_exact_json_payloads_with_missing_or_null_characters() {
    let raw_events = [
        r#"{"kind":"mouse_button","button":"middle","state":"pressed","x_norm":12,"y_norm":34,"client_ts_us":99}"#,
        r#"{"kind":"mouse_button","button":"back","state":"released","x_norm":56,"y_norm":78,"client_ts_us":100}"#,
        r#"{"kind":"mouse_button","button":"right","state":"pressed","x_norm":90,"y_norm":91,"client_ts_us":101}"#,
        r#"{"kind":"key","mac_keycode":8,"state":"released","modifiers":2,"client_ts_us":102}"#,
        r#"{"kind":"key","mac_keycode":0,"state":"pressed","modifiers":16,"characters":"\u0105","client_ts_us":103}"#,
    ];

    let mut wire = Vec::new();
    for json in raw_events {
        wire.extend_from_slice(PIPE_MAGIC_INPUT_EVENT);
        wire.extend_from_slice(&(json.len() as u32).to_be_bytes());
        wire.extend_from_slice(json.as_bytes());
    }

    let mut decoder = InputPipeDecoder::new();
    let decoded = decoder.push(&wire).expect("swift JSON payloads decode");
    assert_eq!(decoded.len(), 5);
    assert_eq!(
        decoded[3],
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::CTRL,
            characters: None,
            client_ts_us: 102,
        }
    );
    assert_eq!(
        decoded[4],
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_A,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT_GR,
            characters: Some("ą".to_string()),
            client_ts_us: 103,
        }
    );
}

#[test]
fn input_pipe_rejects_bad_magic_bounds_truncation_and_invalid_json() {
    // Unknown magic
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(
        dec.push(b"QM2F\x00\x00\x00\x00"),
        Err(M2Error::Sink(_))
    ));

    // Wrong QM3P payload length (must be 12)
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(
        dec.push(b"QM3P\x00\x00\x00\x08"),
        Err(M2Error::Sink(_))
    ));

    // Empty QM3I payload
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(
        dec.push(b"QM3I\x00\x00\x00\x00"),
        Err(M2Error::Sink(_))
    ));

    // Oversized QM3I payload (> 65536)
    let mut oversized_hdr = Vec::new();
    oversized_hdr.extend_from_slice(PIPE_MAGIC_INPUT_EVENT);
    oversized_hdr.extend_from_slice(&(PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES + 1).to_be_bytes());
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(dec.push(&oversized_hdr), Err(M2Error::Sink(_))));

    // Invalid UTF-8 in QM3I
    let mut bad_utf8 = Vec::new();
    bad_utf8.extend_from_slice(PIPE_MAGIC_INPUT_EVENT);
    bad_utf8.extend_from_slice(&2u32.to_be_bytes());
    bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(dec.push(&bad_utf8), Err(M2Error::Sink(_))));

    // Unknown event kind
    let unknown_kind = br#"{"kind":"gesture","client_ts_us":1}"#;
    let mut wire = Vec::new();
    wire.extend_from_slice(PIPE_MAGIC_INPUT_EVENT);
    wire.extend_from_slice(&(unknown_kind.len() as u32).to_be_bytes());
    wire.extend_from_slice(unknown_kind);
    let mut dec = InputPipeDecoder::new();
    assert!(matches!(dec.push(&wire), Err(M2Error::Sink(_))));

    // Truncated header & payload in read_next_viewer_input
    let mut short_hdr = Cursor::new(&b"QM3"[..]);
    assert!(matches!(
        read_next_viewer_input(&mut short_hdr),
        Err(M2Error::Sink(_))
    ));
    let mut short_payload = Cursor::new(&b"QM3P\x00\x00\x00\x0C\x01\x02"[..]);
    assert!(matches!(
        read_next_viewer_input(&mut short_payload),
        Err(M2Error::Sink(_))
    ));
}

#[test]
fn translate_viewer_input_handles_auto_translate_physical_polish_and_long_unicode() {
    // 1. AutoTranslate mode: Cmd+C -> Ctrl+C, terminal Ctrl+C preserved, Polish diacritic -> UnicodeText
    let mut auto = InputTranslator::new(KeyMappingMode::AutoTranslate);

    let ptr = translate_viewer_input(
        ViewerInputMessage::Pointer {
            x_norm: 1000,
            y_norm: 2000,
            client_ts_us: 77,
        },
        &mut auto,
    );
    assert!(matches!(
        ptr,
        TranslatedViewerInput::Pointer(pos)
            if pos.x_norm == 1000 && pos.y_norm == 2000 && pos.client_ts_us == 77
    ));

    let cmd_c = translate_viewer_input(
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: Some("c".to_string()),
            client_ts_us: 100,
        },
        &mut auto,
    );
    let TranslatedViewerInput::Events {
        client_ts_us,
        payloads,
    } = cmd_c
    else {
        panic!("expected Events for Cmd+C");
    };
    assert_eq!(client_ts_us, 100);
    assert!(payloads.contains(&InputEventPayload::KeyEvent {
        evdev_code: evdev::KEY_LEFTCTRL,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
    }));
    assert!(payloads.contains(&InputEventPayload::KeyEvent {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
    }));

    // Release Cmd+C
    let _ = translate_viewer_input(
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::SUPER,
            characters: Some("c".to_string()),
            client_ts_us: 110,
        },
        &mut auto,
    );

    // Terminal Ctrl+C stays Ctrl+C
    let ctrl_c = translate_viewer_input(
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
            client_ts_us: 120,
        },
        &mut auto,
    );
    let TranslatedViewerInput::Events { payloads, .. } = ctrl_c else {
        panic!("expected Events for Ctrl+C");
    };
    assert_eq!(
        payloads,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
        }]
    );

    // Polish diacritic Option+L -> UnicodeText("ł")
    let polish = translate_viewer_input(
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_L,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT,
            characters: Some("ł".to_string()),
            client_ts_us: 130,
        },
        &mut auto,
    );
    let TranslatedViewerInput::Events { payloads, .. } = polish else {
        panic!("expected Events for Polish diacritic");
    };
    assert_eq!(
        payloads,
        vec![InputEventPayload::UnicodeText {
            text: "ł".to_string(),
        }]
    );

    // Long UTF-8 string splits safely along character boundaries within MAX_UNICODE_TEXT_BYTES.
    let long_polish = "żółć ".repeat(40); // 40 * 8 bytes = 320 bytes > 256
    assert!(long_polish.len() > MAX_UNICODE_TEXT_BYTES);
    let split = translate_viewer_input(
        ViewerInputMessage::UnicodeText {
            text: long_polish.clone(),
            client_ts_us: 140,
        },
        &mut auto,
    );
    let TranslatedViewerInput::Events { payloads, .. } = split else {
        panic!("expected Events for long UnicodeText");
    };
    assert!(payloads.len() >= 2);
    let mut rejoined = String::new();
    for p in payloads {
        let InputEventPayload::UnicodeText { text } = p else {
            panic!("expected UnicodeText chunk");
        };
        assert!(!text.is_empty() && text.len() <= MAX_UNICODE_TEXT_BYTES);
        rejoined.push_str(&text);
    }
    assert_eq!(rejoined, long_polish);

    // ReleaseAll emits ReleaseAll and resets translator state cleanly
    let rel = translate_viewer_input(
        ViewerInputMessage::ReleaseAll { client_ts_us: 150 },
        &mut auto,
    );
    assert_eq!(
        rel,
        TranslatedViewerInput::Events {
            client_ts_us: 150,
            payloads: vec![InputEventPayload::ReleaseAll],
        }
    );

    // 2. Physical mode: Cmd+C forwards SUPER+KEY_C without remapping to Ctrl
    let mut physical = InputTranslator::new(KeyMappingMode::Physical);
    let phys_cmd_c = translate_viewer_input(
        ViewerInputMessage::Key {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: Some("c".to_string()),
            client_ts_us: 200,
        },
        &mut physical,
    );
    assert_eq!(
        phys_cmd_c,
        TranslatedViewerInput::Events {
            client_ts_us: 200,
            payloads: vec![InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            }],
        }
    );
}

#[test]
fn qm3t_touchpad_frames_round_trip_validate_and_translate() {
    let lift = ViewerInputMessage::TouchpadFrame {
        contacts: Vec::new(),
        client_ts_us: 42_000,
    };
    let three_finger = ViewerInputMessage::TouchpadFrame {
        contacts: vec![
            quickmote_protocol::TouchpadContact {
                slot: 0,
                x_norm: 10_000,
                y_norm: 20_000,
            },
            quickmote_protocol::TouchpadContact {
                slot: 1,
                x_norm: 30_000,
                y_norm: 20_500,
            },
            quickmote_protocol::TouchpadContact {
                slot: 2,
                x_norm: 50_000,
                y_norm: 21_000,
            },
        ],
        client_ts_us: 43_000,
    };

    let mut wire = encode_viewer_input(&three_finger).expect("encode 3-finger QM3T");
    assert_eq!(&wire[0..4], quickmote_cli::PIPE_MAGIC_INPUT_TOUCHPAD);
    assert_eq!(u32::from_be_bytes([wire[4], wire[5], wire[6], wire[7]]), 24);
    wire.extend_from_slice(&encode_viewer_input(&lift).expect("encode lift QM3T"));

    let mut cursor = std::io::Cursor::new(wire);
    let first = read_next_viewer_input(&mut cursor)
        .expect("read 3-finger")
        .expect("some first");
    let second = read_next_viewer_input(&mut cursor)
        .expect("read lift")
        .expect("some second");
    let eof = read_next_viewer_input(&mut cursor).expect("read eof");

    assert_eq!(first, three_finger);
    assert_eq!(second, lift);
    assert_eq!(eof, None);

    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let translated = translate_viewer_input(first, &mut translator);
    assert_eq!(
        translated,
        TranslatedViewerInput::Events {
            client_ts_us: 43_000,
            payloads: vec![InputEventPayload::TouchpadFrame {
                contacts: vec![
                    quickmote_protocol::TouchpadContact {
                        slot: 0,
                        x_norm: 10_000,
                        y_norm: 20_000,
                    },
                    quickmote_protocol::TouchpadContact {
                        slot: 1,
                        x_norm: 30_000,
                        y_norm: 20_500,
                    },
                    quickmote_protocol::TouchpadContact {
                        slot: 2,
                        x_norm: 50_000,
                        y_norm: 21_000,
                    },
                ],
            }],
        }
    );

    // Reject duplicate slot on encode.
    let dup = ViewerInputMessage::TouchpadFrame {
        contacts: vec![
            quickmote_protocol::TouchpadContact {
                slot: 1,
                x_norm: 100,
                y_norm: 200,
            },
            quickmote_protocol::TouchpadContact {
                slot: 1,
                x_norm: 300,
                y_norm: 400,
            },
        ],
        client_ts_us: 50_000,
    };
    assert!(encode_viewer_input(&dup).is_err());

    // Reject out-of-range slot on decode.
    let mut bad_slot = Vec::new();
    bad_slot.extend_from_slice(quickmote_cli::PIPE_MAGIC_INPUT_TOUCHPAD);
    bad_slot.extend_from_slice(&14u32.to_be_bytes());
    bad_slot.extend_from_slice(&99u64.to_be_bytes());
    bad_slot.push(1u8);
    bad_slot.push(5u8); // invalid slot >= 5
    bad_slot.extend_from_slice(&0u16.to_be_bytes());
    bad_slot.extend_from_slice(&0u16.to_be_bytes());
    let mut bad_cursor = std::io::Cursor::new(bad_slot);
    assert!(read_next_viewer_input(&mut bad_cursor).is_err());
}

#[test]
fn qm3i_linux_key_round_trips_and_translates_linux_to_macos() {
    use quickmote_cli::translate_linux_viewer_input;
    use quickmote_input::{LinuxKeyMappingMode, LinuxToMacInputTranslator};

    let polish = ViewerInputMessage::LinuxKey {
        evdev_code: evdev::KEY_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR.union(ModifierFlags::SHIFT),
        characters: Some("Ą".to_string()),
        client_ts_us: 555,
    };
    let wire = encode_viewer_input(&polish).expect("encode linux_key QM3I");
    let mut cursor = std::io::Cursor::new(wire);
    let decoded = read_next_viewer_input(&mut cursor)
        .expect("decode linux_key")
        .expect("expected message");
    assert_eq!(decoded, polish);

    let mut auto = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let translated_polish = translate_linux_viewer_input(decoded, &mut auto);
    assert_eq!(
        translated_polish,
        TranslatedViewerInput::Events {
            client_ts_us: 555,
            payloads: vec![InputEventPayload::UnicodeText {
                text: "Ą".to_string(),
            }],
        }
    );

    // Standard Linux Ctrl+C translates to macOS Cmd+C (SUPER modifier)
    let ctrl_c = ViewerInputMessage::LinuxKey {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: Some("c".to_string()),
        client_ts_us: 600,
    };
    let translated_ctrl_c = translate_linux_viewer_input(ctrl_c, &mut auto);
    let TranslatedViewerInput::Events { payloads, .. } = translated_ctrl_c else {
        panic!("expected Events for Ctrl+C");
    };
    assert!(payloads.iter().any(|p| {
        matches!(
            p,
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers,
            } if modifiers.contains(ModifierFlags::SUPER)
        )
    }));

    // ReleaseAll resets translator cleanly
    let rel = translate_linux_viewer_input(
        ViewerInputMessage::ReleaseAll { client_ts_us: 700 },
        &mut auto,
    );
    assert_eq!(
        rel,
        TranslatedViewerInput::Events {
            client_ts_us: 700,
            payloads: vec![InputEventPayload::ReleaseAll],
        }
    );
}

#[test]
fn linux_evdev_and_gtk_gestures_flow_end_to_end_through_qm3t_to_macos_planner() {
    use std::path::PathBuf;
    use std::process::Command;

    use quickmote_cli::translate_linux_viewer_input;
    use quickmote_input::{
        mac, CgDisplayBounds, LinuxKeyMappingMode, LinuxToMacInputTranslator, MacOsEventPlanner,
        MacOsModifierMask, MacOsPlannedEvent,
    };
    use quickmote_protocol::{decode_input_event, encode_input_event, InputEvent};

    let linux_viewer_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/linux-viewer")
        .canonicalize()
        .expect("apps/linux-viewer directory must exist");

    // Drive the actual Linux Python modules (evdev_touchpad + viewer_core) and emit raw QM3T bytes:
    // 1. 2-slot touchpad BTN_TOOL_TRIPLETAP upward swipe -> Mission Control (Ctrl + Up)
    // 2. 4-finger swipe left with staggered 4 -> 3 lift -> Move right a space (Ctrl + Right) ONCE
    // 3. GTK4 2-finger pinch update(1.25) without prior begin -> Cmd + '=' zoom in
    let py_script = r#"
import sys
import evdev_touchpad as ev
import viewer_core as vc

out = sys.stdout.buffer
ts = 1000

def emit(contacts):
    global ts
    if contacts is None:
        return
    ts += 1000
    out.write(vc.InputPipeEncoder.encode_touchpad_frame(contacts, ts))

# 1. 2-slot semi-MT touchpad with held BTN_TOOL_TRIPLETAP swiping up
tracker = ev.EvdevTouchpadTracker(0, 1000, 0, 1000, proxy_mode=True)
tracker.set_active(True)
for slot, x in ((0, 400), (1, 600)):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, slot + 1)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 700)
tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_TRIPLETAP, 1)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

for slot in (0, 1):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 500)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_TRIPLETAP, 0)
for slot in (0, 1):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

# 2. 4-finger swipe left followed by staggered 4 -> 3 lift continuing left
for slot, x in ((0, 600), (1, 650), (2, 700), (3, 750)):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, slot + 10)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 500)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

for slot, x in ((0, 450), (1, 500), (2, 550), (3, 600)):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

# Staggered lift: slot 3 lifts while slots 0..2 continue left
tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 3)
tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
for slot, x in ((0, 250), (1, 300), (2, 350)):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

for slot in (0, 1, 2):
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
    tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
_, _, c = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
emit(c)

# 3. GTK4 pinch update(1.25) arriving without prior begin
synth = vc.TouchpadGestureSynthesizer()
for frame in synth.on_pinch_frames("update", 1.25):
    emit(frame)
for frame in synth.on_pinch_frames("end", 1.25):
    emit(frame)
out.flush()
"#;

    let output = Command::new("python3")
        .arg("-c")
        .arg(py_script)
        .env("PYTHONPATH", &linux_viewer_dir)
        .output()
        .expect("python3 must run Linux viewer gesture modules");
    assert!(
        output.status.success(),
        "python3 gesture generator failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stdout.is_empty(),
        "expected non-empty QM3T binary stream from Linux viewer modules"
    );

    let mut cursor = std::io::Cursor::new(output.stdout);
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let bounds = CgDisplayBounds::new(0.0, 0.0, 3440.0, 1440.0).expect("valid bounds");
    let mut planner = MacOsEventPlanner::new(bounds).expect("macOS event planner");

    let mut seq = 1u64;
    let mut planned_keydowns: Vec<(u16, u64)> = Vec::new();
    while let Some(msg) = read_next_viewer_input(&mut cursor).expect("decode QM3T pipe packet") {
        let TranslatedViewerInput::Events {
            client_ts_us,
            payloads,
        } = translate_linux_viewer_input(msg, &mut translator)
        else {
            panic!("expected discrete TouchpadFrame events");
        };
        for payload in payloads {
            let wire = encode_input_event(&InputEvent {
                sequence: seq,
                client_ts_us,
                payload,
            })
            .expect("encode QUIC InputEvent");
            seq += 1;
            let decoded = decode_input_event(&wire).expect("decode QUIC InputEvent");
            let InputEventPayload::TouchpadFrame { contacts } = decoded.payload else {
                panic!("expected TouchpadFrame after wire roundtrip");
            };
            for ev in planner.plan_touchpad_frame(&contacts) {
                if let MacOsPlannedEvent::Key {
                    mac_keycode,
                    key_down: true,
                    flags,
                } = ev
                {
                    if mac_keycode != mac::VK_CONTROL && mac_keycode != mac::VK_COMMAND {
                        planned_keydowns.push((mac_keycode, flags));
                    }
                }
            }
        }
    }

    let arrow_ctrl_flags = MacOsModifierMask::CONTROL.0
        | MacOsModifierMask::NUMERIC_PAD.0
        | MacOsModifierMask::SECONDARY_FN.0;
    assert_eq!(
        planned_keydowns,
        vec![
            (mac::VK_UP_ARROW, arrow_ctrl_flags),
            (mac::VK_RIGHT_ARROW, arrow_ctrl_flags),
            (mac::VK_ANSI_EQUAL, MacOsModifierMask::COMMAND.0),
        ],
        "expected exactly one Mission Control, one Space-Right (no staggered-lift double-fire), and one Cmd+= zoom-in"
    );
}
