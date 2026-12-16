use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    classify_datagram_channel, decode_input_event, decode_input_event_payload,
    decode_pointer_datagram, encode_input_event, encode_pointer_datagram, fragment_encoded_packet,
    ButtonState, DatagramChannel, InputEvent, InputEventPayload, KeyState, ModifierFlags,
    MouseButton, PointerOrderFilter, PointerPositionDatagram, ProtocolError, TouchpadContact,
    TrafficClass, TransportKind, MAX_INPUT_EVENT_BYTES, MAX_TOUCHPAD_CONTACTS,
    MAX_UNICODE_TEXT_BYTES, POINTER_DATAGRAM_CHANNEL, POINTER_DATAGRAM_LEN, VIDEO_DATAGRAM_CHANNEL,
};

fn sample_events() -> Vec<InputEvent> {
    vec![
        InputEvent {
            sequence: 1,
            client_ts_us: 100_000,
            payload: InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x_norm: 32_768,
                y_norm: 16_384,
            },
        },
        InputEvent {
            sequence: 2,
            client_ts_us: 105_000,
            payload: InputEventPayload::MouseScroll {
                dx_120: -240,
                dy_120: 120,
            },
        },
        InputEvent {
            sequence: 3,
            client_ts_us: 110_000,
            payload: InputEventPayload::KeyEvent {
                evdev_code: 30, // KEY_A
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL.union(ModifierFlags::SHIFT),
            },
        },
        InputEvent {
            sequence: 4,
            client_ts_us: 115_000,
            payload: InputEventPayload::UnicodeText {
                text: "zażółć gęślą jaźń ZAŻÓŁĆ GĘŚLĄ JAŹŃ".to_string(),
            },
        },
        InputEvent {
            sequence: 5,
            client_ts_us: 120_000,
            payload: InputEventPayload::ReleaseAll,
        },
        InputEvent {
            sequence: 6,
            client_ts_us: 125_000,
            payload: InputEventPayload::TouchpadFrame {
                contacts: vec![
                    TouchpadContact {
                        slot: 0,
                        x_norm: 16_384,
                        y_norm: 32_768,
                    },
                    TouchpadContact {
                        slot: 1,
                        x_norm: 49_152,
                        y_norm: 40_000,
                    },
                ],
            },
        },
    ]
}

fn raw_event_header(sequence: u64, client_ts_us: u64, tag: u8) -> Vec<u8> {
    let mut buf = Vec::with_capacity(24);
    buf.extend_from_slice(&sequence.to_be_bytes());
    buf.extend_from_slice(&client_ts_us.to_be_bytes());
    buf.push(tag);
    buf
}

#[test]
fn pointer_datagram_constants_match_traffic_class_and_priority() {
    assert_eq!(POINTER_DATAGRAM_CHANNEL, 1);
    assert_eq!(POINTER_DATAGRAM_LEN, 21);
    assert_eq!(MAX_INPUT_EVENT_BYTES, 4096);
    assert_eq!(MAX_UNICODE_TEXT_BYTES, 256);
    assert_eq!(MAX_TOUCHPAD_CONTACTS, 5);

    assert_eq!(
        TrafficClass::PointerPosition.datagram_channel_id(),
        Some(POINTER_DATAGRAM_CHANNEL)
    );
    assert_eq!(
        TrafficClass::VideoMedia.datagram_channel_id(),
        Some(VIDEO_DATAGRAM_CHANNEL)
    );
    assert_eq!(
        TrafficClass::PointerPosition.transport_kind(),
        TransportKind::Datagram
    );
    assert_eq!(
        TrafficClass::InputEvents.transport_kind(),
        TransportKind::ReliableStream
    );
    assert_eq!(TrafficClass::InputEvents.datagram_channel_id(), None);
    assert_eq!(TrafficClass::PointerPosition.quic_stream_priority(), None);

    assert_eq!(
        TrafficClass::PointerPosition.priority_rank(),
        TrafficClass::InputEvents.priority_rank()
    );
    assert!(TrafficClass::InputEvents.priority_rank() > TrafficClass::VideoMedia.priority_rank());
    assert!(
        TrafficClass::InputEvents.quic_stream_priority()
            > TrafficClass::SessionControl.quic_stream_priority()
    );
}

#[test]
fn classify_datagram_channel_identifies_pointer_and_video() {
    let pointer_bytes = encode_pointer_datagram(&PointerPositionDatagram {
        sequence: 7,
        x_norm: 1000,
        y_norm: 2000,
        client_ts_us: 99_999,
    });
    assert_eq!(
        classify_datagram_channel(&pointer_bytes),
        Ok(DatagramChannel::PointerPosition)
    );
    assert_eq!(
        DatagramChannel::PointerPosition.channel_id(),
        POINTER_DATAGRAM_CHANNEL
    );
    assert_eq!(
        DatagramChannel::PointerPosition.traffic_class(),
        TrafficClass::PointerPosition
    );

    let video_packet = EncodedPacket {
        sequence: 1,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: 1,
        capture_done_us: 2,
        encode_start_us: 3,
        encode_done_us: 4,
        payload: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0xAA],
    };
    let video_datagrams =
        fragment_encoded_packet(&video_packet, 1200).expect("video fragmentation should succeed");
    assert_eq!(
        classify_datagram_channel(&video_datagrams[0]),
        Ok(DatagramChannel::VideoMedia)
    );
    assert_eq!(
        DatagramChannel::VideoMedia.channel_id(),
        VIDEO_DATAGRAM_CHANNEL
    );
    assert_eq!(
        DatagramChannel::VideoMedia.traffic_class(),
        TrafficClass::VideoMedia
    );
}

#[test]
fn classify_datagram_channel_rejects_empty_and_unknown_channels() {
    assert_eq!(
        classify_datagram_channel(&[]),
        Err(ProtocolError::EmptyPayload)
    );

    for bad_channel in [0u8, 3, 42, 255] {
        assert_eq!(
            classify_datagram_channel(&[bad_channel, 0xAA, 0xBB]),
            Err(ProtocolError::InvalidTag {
                kind: "datagram_channel",
                value: bad_channel,
            })
        );
    }
}

#[test]
fn pointer_datagram_roundtrip_and_wire_layout() {
    let pos = PointerPositionDatagram {
        sequence: 0x0102_0304_0506_0708,
        x_norm: 0x1234,
        y_norm: 0x5678,
        client_ts_us: 0x1122_3344_5566_7788,
    };

    let encoded = encode_pointer_datagram(&pos);
    assert_eq!(encoded.len(), POINTER_DATAGRAM_LEN);
    assert_eq!(encoded[0], POINTER_DATAGRAM_CHANNEL);
    assert_eq!(&encoded[1..9], &pos.sequence.to_be_bytes());
    assert_eq!(&encoded[9..11], &pos.x_norm.to_be_bytes());
    assert_eq!(&encoded[11..13], &pos.y_norm.to_be_bytes());
    assert_eq!(&encoded[13..21], &pos.client_ts_us.to_be_bytes());

    let decoded = decode_pointer_datagram(&encoded).expect("valid pointer datagram should decode");
    assert_eq!(decoded, pos);
}

#[test]
fn pointer_datagram_roundtrip_boundary_values() {
    let cases = [
        PointerPositionDatagram {
            sequence: 0,
            x_norm: 0,
            y_norm: 0,
            client_ts_us: 0,
        },
        PointerPositionDatagram {
            sequence: u64::MAX,
            x_norm: u16::MAX,
            y_norm: u16::MAX,
            client_ts_us: u64::MAX,
        },
        PointerPositionDatagram {
            sequence: 1,
            x_norm: 0,
            y_norm: u16::MAX,
            client_ts_us: 42,
        },
    ];

    for pos in cases {
        let encoded = encode_pointer_datagram(&pos);
        let decoded = decode_pointer_datagram(&encoded).expect("boundary values should decode");
        assert_eq!(decoded, pos);
    }
}

#[test]
fn pointer_datagram_decode_rejects_empty_and_truncated() {
    assert_eq!(
        decode_pointer_datagram(&[]),
        Err(ProtocolError::EmptyPayload)
    );

    let valid = encode_pointer_datagram(&PointerPositionDatagram {
        sequence: 10,
        x_norm: 500,
        y_norm: 600,
        client_ts_us: 700,
    });

    for len in 1..POINTER_DATAGRAM_LEN {
        assert_eq!(
            decode_pointer_datagram(&valid[..len]),
            Err(ProtocolError::TruncatedFrame {
                expected_at_least: POINTER_DATAGRAM_LEN,
                actual: len,
            })
        );
    }
}

#[test]
fn pointer_datagram_decode_rejects_trailing_bytes() {
    let valid = encode_pointer_datagram(&PointerPositionDatagram {
        sequence: 10,
        x_norm: 500,
        y_norm: 600,
        client_ts_us: 700,
    });

    let mut one_extra = valid.to_vec();
    one_extra.push(0x00);
    assert_eq!(
        decode_pointer_datagram(&one_extra),
        Err(ProtocolError::TrailingBytes { count: 1 })
    );

    let mut nine_extra = valid.to_vec();
    nine_extra.extend_from_slice(&[0xFF; 9]);
    assert_eq!(
        decode_pointer_datagram(&nine_extra),
        Err(ProtocolError::TrailingBytes { count: 9 })
    );
}

#[test]
fn pointer_datagram_decode_rejects_wrong_channel() {
    let mut bad = encode_pointer_datagram(&PointerPositionDatagram {
        sequence: 1,
        x_norm: 2,
        y_norm: 3,
        client_ts_us: 4,
    });

    for wrong_channel in [0u8, VIDEO_DATAGRAM_CHANNEL, 99, 255] {
        bad[0] = wrong_channel;
        assert_eq!(
            decode_pointer_datagram(&bad),
            Err(ProtocolError::InvalidDatagramChannel {
                expected: POINTER_DATAGRAM_CHANNEL,
                actual: wrong_channel,
            })
        );
        // Wrong channel is rejected even on short slices.
        assert_eq!(
            decode_pointer_datagram(&[wrong_channel]),
            Err(ProtocolError::InvalidDatagramChannel {
                expected: POINTER_DATAGRAM_CHANNEL,
                actual: wrong_channel,
            })
        );
    }
}

#[test]
fn pointer_order_filter_accepts_first_packet_including_sequence_zero() {
    let mut filter = PointerOrderFilter::new();
    assert_eq!(filter.last_sequence(), None);
    assert_eq!(filter.dropped_out_of_order(), 0);

    let p0 = PointerPositionDatagram {
        sequence: 0,
        x_norm: 10,
        y_norm: 20,
        client_ts_us: 100,
    };
    assert!(filter.accept(&p0));
    assert_eq!(filter.last_sequence(), Some(0));
    assert_eq!(filter.dropped_out_of_order(), 0);

    // Duplicate sequence 0 is rejected.
    assert!(!filter.accept(&p0));
    assert_eq!(filter.last_sequence(), Some(0));
    assert_eq!(filter.dropped_out_of_order(), 1);

    let p1 = PointerPositionDatagram {
        sequence: 1,
        x_norm: 11,
        y_norm: 21,
        client_ts_us: 200,
    };
    assert!(filter.accept(&p1));
    assert_eq!(filter.last_sequence(), Some(1));
    assert_eq!(filter.dropped_out_of_order(), 1);
}

#[test]
fn pointer_order_filter_handles_monotonic_gaps_duplicates_and_reordering() {
    let mut filter = PointerOrderFilter::default();

    let pkt = |sequence| PointerPositionDatagram {
        sequence,
        x_norm: 100,
        y_norm: 200,
        client_ts_us: sequence.saturating_mul(1000),
    };

    assert!(filter.accept(&pkt(10)));
    assert!(filter.accept(&pkt(12))); // gap is accepted
    assert!(!filter.accept(&pkt(11))); // late out-of-order
    assert!(!filter.accept(&pkt(12))); // duplicate of latest
    assert!(!filter.accept(&pkt(5))); // much older
    assert_eq!(filter.last_sequence(), Some(12));
    assert_eq!(filter.dropped_out_of_order(), 3);

    assert!(filter.accept(&pkt(100)));
    assert!(!filter.accept(&pkt(99)));
    assert!(!filter.accept(&pkt(100)));
    assert!(filter.accept(&pkt(u64::MAX)));
    assert!(!filter.accept(&pkt(u64::MAX)));
    assert!(!filter.accept(&pkt(0)));
    assert_eq!(filter.last_sequence(), Some(u64::MAX));
    assert_eq!(filter.dropped_out_of_order(), 7);
}

#[test]
fn mouse_button_as_str_and_linux_evdev_codes() {
    let expected = [
        (MouseButton::Left, "left", 0x110u32),
        (MouseButton::Right, "right", 0x111u32),
        (MouseButton::Middle, "middle", 0x112u32),
        (MouseButton::Back, "back", 0x113u32),
        (MouseButton::Forward, "forward", 0x114u32),
    ];

    for (button, name, evdev_code) in expected {
        assert_eq!(button.as_str(), name);
        assert_eq!(button.linux_evdev_code(), evdev_code);
    }
}

#[test]
fn button_state_is_pressed() {
    assert!(!ButtonState::Released.is_pressed());
    assert!(ButtonState::Pressed.is_pressed());
}

#[test]
fn modifier_flags_bit_operations_and_constants() {
    assert_eq!(ModifierFlags::empty().bits(), 0);
    assert_eq!(ModifierFlags::default(), ModifierFlags::empty());
    assert_eq!(ModifierFlags::SHIFT.bits(), 1 << 0);
    assert_eq!(ModifierFlags::CTRL.bits(), 1 << 1);
    assert_eq!(ModifierFlags::ALT.bits(), 1 << 2);
    assert_eq!(ModifierFlags::SUPER.bits(), 1 << 3);
    assert_eq!(ModifierFlags::ALT_GR.bits(), 1 << 4);

    let combo = ModifierFlags::SHIFT
        .union(ModifierFlags::CTRL)
        .union(ModifierFlags::ALT_GR);
    assert_eq!(combo.bits(), (1 << 0) | (1 << 1) | (1 << 4));
    assert!(combo.contains(ModifierFlags::SHIFT));
    assert!(combo.contains(ModifierFlags::CTRL));
    assert!(combo.contains(ModifierFlags::ALT_GR));
    assert!(combo.contains(ModifierFlags::SHIFT.union(ModifierFlags::ALT_GR)));
    assert!(!combo.contains(ModifierFlags::ALT));
    assert!(!combo.contains(ModifierFlags::SUPER));
    assert!(combo.contains(ModifierFlags::empty()));

    let other = ModifierFlags::CTRL.union(ModifierFlags::SUPER);
    assert_eq!(combo.intersection(other), ModifierFlags::CTRL);
    assert_eq!(ModifierFlags::from_bits(combo.bits()), combo);
}

#[test]
fn input_event_roundtrip_all_mouse_buttons_and_states() {
    let buttons = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ];
    let states = [ButtonState::Released, ButtonState::Pressed];

    let mut seq = 1u64;
    for button in buttons {
        for state in states {
            let event = InputEvent {
                sequence: seq,
                client_ts_us: seq * 1_234,
                payload: InputEventPayload::MouseButton {
                    button,
                    state,
                    x_norm: (seq as u16).wrapping_mul(1021),
                    y_norm: u16::MAX.wrapping_sub((seq as u16).wrapping_mul(503)),
                },
            };
            seq += 1;

            let encoded = encode_input_event(&event).expect("mouse button should encode");
            let encoded_again = encode_input_event(&event).expect("encoding is deterministic");
            assert_eq!(encoded, encoded_again);

            let declared_len =
                u32::from_be_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]) as usize;
            assert_eq!(declared_len, encoded.len() - 4);
            assert_eq!(declared_len, 8 + 8 + 1 + 1 + 1 + 2 + 2);

            assert_eq!(decode_input_event(&encoded), Ok(event.clone()));
            assert_eq!(decode_input_event_payload(&encoded[4..]), Ok(event));
        }
    }
}

#[test]
fn input_event_roundtrip_mouse_scroll_positive_negative_and_extremes() {
    let deltas = [
        (0, 0),
        (120, -120),
        (-60, 240),
        (i32::MIN, i32::MAX),
        (i32::MAX, i32::MIN),
    ];

    for (idx, (dx_120, dy_120)) in deltas.into_iter().enumerate() {
        let event = InputEvent {
            sequence: idx as u64,
            client_ts_us: 50_000 + idx as u64,
            payload: InputEventPayload::MouseScroll { dx_120, dy_120 },
        };
        let encoded = encode_input_event(&event).expect("scroll event should encode");
        assert_eq!(encoded.len(), 4 + 8 + 8 + 1 + 4 + 4);
        assert_eq!(decode_input_event(&encoded), Ok(event.clone()));
        assert_eq!(decode_input_event_payload(&encoded[4..]), Ok(event));
    }
}

#[test]
fn input_event_roundtrip_key_event_all_states_and_modifiers() {
    let states = [KeyState::Released, KeyState::Pressed, KeyState::Repeat];
    let modifier_sets = [
        ModifierFlags::empty(),
        ModifierFlags::SHIFT,
        ModifierFlags::CTRL.union(ModifierFlags::ALT),
        ModifierFlags::ALT_GR,
        ModifierFlags::SHIFT
            .union(ModifierFlags::CTRL)
            .union(ModifierFlags::ALT)
            .union(ModifierFlags::SUPER)
            .union(ModifierFlags::ALT_GR),
    ];
    let keycodes = [0u16, 1, 30, 57, 125, u16::MAX];

    let mut seq = 100u64;
    for state in states {
        for modifiers in modifier_sets {
            for evdev_code in keycodes {
                let event = InputEvent {
                    sequence: seq,
                    client_ts_us: seq * 10,
                    payload: InputEventPayload::KeyEvent {
                        evdev_code,
                        state,
                        modifiers,
                    },
                };
                seq += 1;

                let encoded = encode_input_event(&event).expect("key event should encode");
                assert_eq!(encoded.len(), 4 + 8 + 8 + 1 + 2 + 1 + 1);
                assert_eq!(decode_input_event(&encoded), Ok(event.clone()));
                assert_eq!(decode_input_event_payload(&encoded[4..]), Ok(event));
            }
        }
    }
}

#[test]
fn input_event_roundtrip_polish_unicode_diacritics() {
    let samples = [
        "zażółć gęślą jaźń ZAŻÓŁĆ GĘŚLĄ JAŹŃ",
        "ą ć ę ł ń ó ś ź ż Ą Ć Ę Ł Ń Ó Ś Ź Ż",
        "ą",
        "Ż",
        "Łódź — 100% € ✓",
    ];

    for (idx, text) in samples.into_iter().enumerate() {
        let event = InputEvent {
            sequence: 500 + idx as u64,
            client_ts_us: 900_000 + idx as u64,
            payload: InputEventPayload::UnicodeText {
                text: text.to_string(),
            },
        };
        let encoded = encode_input_event(&event).expect("unicode text should encode");
        assert_eq!(encoded.len(), 4 + 8 + 8 + 1 + 2 + text.len());
        assert_eq!(decode_input_event(&encoded), Ok(event.clone()));
        assert_eq!(decode_input_event_payload(&encoded[4..]), Ok(event));
    }
}

#[test]
fn input_event_roundtrip_unicode_text_exact_max_byte_boundary() {
    // 256 ASCII bytes
    let ascii_max = "a".repeat(MAX_UNICODE_TEXT_BYTES);
    assert_eq!(ascii_max.len(), MAX_UNICODE_TEXT_BYTES);
    let event_ascii = InputEvent {
        sequence: 1,
        client_ts_us: 2,
        payload: InputEventPayload::UnicodeText { text: ascii_max },
    };
    let encoded_ascii = encode_input_event(&event_ascii).expect("exact max ASCII should encode");
    assert_eq!(decode_input_event(&encoded_ascii), Ok(event_ascii));

    // 128 two-byte Polish 'ł' characters == 256 UTF-8 bytes
    let polish_max = "ł".repeat(MAX_UNICODE_TEXT_BYTES / 2);
    assert_eq!(polish_max.len(), MAX_UNICODE_TEXT_BYTES);
    let event_polish = InputEvent {
        sequence: 2,
        client_ts_us: 3,
        payload: InputEventPayload::UnicodeText { text: polish_max },
    };
    let encoded_polish = encode_input_event(&event_polish).expect("exact max Polish should encode");
    assert_eq!(decode_input_event(&encoded_polish), Ok(event_polish));
}

#[test]
fn input_event_roundtrip_release_all() {
    let event = InputEvent {
        sequence: u64::MAX,
        client_ts_us: 0xDEAD_BEEF_CAFE_BABE,
        payload: InputEventPayload::ReleaseAll,
    };

    let encoded = encode_input_event(&event).expect("release_all should encode");
    assert_eq!(encoded.len(), 4 + 8 + 8 + 1);
    assert_eq!(encoded[20], 5);
    assert_eq!(decode_input_event(&encoded), Ok(event.clone()));
    assert_eq!(decode_input_event_payload(&encoded[4..]), Ok(event));
}

#[test]
fn input_event_wire_tags_match_specification() {
    let expected_tags = [1u8, 2, 3, 4, 5, 6];
    for (event, expected_tag) in sample_events().into_iter().zip(expected_tags) {
        let encoded = encode_input_event(&event).expect("sample event should encode");
        assert_eq!(&encoded[4..12], &event.sequence.to_be_bytes());
        assert_eq!(&encoded[12..20], &event.client_ts_us.to_be_bytes());
        assert_eq!(encoded[20], expected_tag);
    }
}

#[test]
fn input_event_rejects_empty_unicode_text_on_encode_and_decode() {
    let empty_text = InputEvent {
        sequence: 1,
        client_ts_us: 2,
        payload: InputEventPayload::UnicodeText {
            text: String::new(),
        },
    };
    assert_eq!(
        encode_input_event(&empty_text),
        Err(ProtocolError::EmptyPayload)
    );

    // Wire payload with TAG_UNICODE_TEXT (4) and length 0.
    let mut raw_payload = raw_event_header(1, 2, 4);
    raw_payload.extend_from_slice(&0u16.to_be_bytes());
    assert_eq!(
        decode_input_event_payload(&raw_payload),
        Err(ProtocolError::EmptyPayload)
    );

    let mut raw_frame = (raw_payload.len() as u32).to_be_bytes().to_vec();
    raw_frame.extend_from_slice(&raw_payload);
    assert_eq!(
        decode_input_event(&raw_frame),
        Err(ProtocolError::EmptyPayload)
    );
}

#[test]
fn input_event_rejects_oversized_unicode_text_on_encode_and_decode() {
    let too_long_ascii = "x".repeat(MAX_UNICODE_TEXT_BYTES + 1);
    let event_ascii = InputEvent {
        sequence: 10,
        client_ts_us: 20,
        payload: InputEventPayload::UnicodeText {
            text: too_long_ascii,
        },
    };
    assert_eq!(
        encode_input_event(&event_ascii),
        Err(ProtocolError::FieldTooLarge {
            field: "unicode_text",
            len: MAX_UNICODE_TEXT_BYTES + 1,
            max_len: MAX_UNICODE_TEXT_BYTES,
        })
    );

    // 129 two-byte Polish 'ą' characters == 258 UTF-8 bytes
    let too_long_polish = "ą".repeat(MAX_UNICODE_TEXT_BYTES / 2 + 1);
    let polish_len = too_long_polish.len();
    let event_polish = InputEvent {
        sequence: 11,
        client_ts_us: 21,
        payload: InputEventPayload::UnicodeText {
            text: too_long_polish,
        },
    };
    assert_eq!(
        encode_input_event(&event_polish),
        Err(ProtocolError::FieldTooLarge {
            field: "unicode_text",
            len: polish_len,
            max_len: MAX_UNICODE_TEXT_BYTES,
        })
    );

    // Crafted wire payload claiming 257 UTF-8 bytes
    let mut raw_payload = raw_event_header(12, 22, 4);
    raw_payload.extend_from_slice(&((MAX_UNICODE_TEXT_BYTES + 1) as u16).to_be_bytes());
    raw_payload.extend(std::iter::repeat_n(b'a', MAX_UNICODE_TEXT_BYTES + 1));
    assert_eq!(
        decode_input_event_payload(&raw_payload),
        Err(ProtocolError::FieldTooLarge {
            field: "unicode_text",
            len: MAX_UNICODE_TEXT_BYTES + 1,
            max_len: MAX_UNICODE_TEXT_BYTES,
        })
    );
}

#[test]
fn input_event_rejects_invalid_utf8_in_unicode_text() {
    let mut raw_payload = raw_event_header(1, 2, 4);
    raw_payload.extend_from_slice(&3u16.to_be_bytes());
    raw_payload.extend_from_slice(&[0xFF, 0xFE, 0x80]);

    assert_eq!(
        decode_input_event_payload(&raw_payload),
        Err(ProtocolError::InvalidUtf8 {
            field: "unicode_text",
        })
    );

    let mut raw_frame = (raw_payload.len() as u32).to_be_bytes().to_vec();
    raw_frame.extend_from_slice(&raw_payload);
    assert_eq!(
        decode_input_event(&raw_frame),
        Err(ProtocolError::InvalidUtf8 {
            field: "unicode_text",
        })
    );
}

#[test]
fn input_event_rejects_invalid_payload_tag() {
    for bad_tag in [0u8, 7, 42, 255] {
        let raw_payload = raw_event_header(1, 2, bad_tag);
        assert_eq!(
            decode_input_event_payload(&raw_payload),
            Err(ProtocolError::InvalidTag {
                kind: "input_event",
                value: bad_tag,
            })
        );
    }
}

#[test]
fn input_event_rejects_invalid_mouse_button_button_state_and_key_state_tags() {
    // Invalid mouse button tag (0, 6, 255)
    for bad_button in [0u8, 6, 255] {
        let mut payload = raw_event_header(1, 2, 1);
        payload.push(bad_button);
        payload.push(1); // Pressed
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        assert_eq!(
            decode_input_event_payload(&payload),
            Err(ProtocolError::InvalidTag {
                kind: "mouse_button",
                value: bad_button,
            })
        );
    }

    // Invalid button state boolean byte (2, 255)
    for bad_state in [2u8, 99, 255] {
        let mut payload = raw_event_header(1, 2, 1);
        payload.push(1); // Left
        payload.push(bad_state);
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        assert_eq!(
            decode_input_event_payload(&payload),
            Err(ProtocolError::InvalidTag {
                kind: "button_state",
                value: bad_state,
            })
        );
    }

    // Invalid key state tag (3, 255)
    for bad_key_state in [3u8, 128, 255] {
        let mut payload = raw_event_header(1, 2, 3);
        payload.extend_from_slice(&30u16.to_be_bytes());
        payload.push(bad_key_state);
        payload.push(0);
        assert_eq!(
            decode_input_event_payload(&payload),
            Err(ProtocolError::InvalidTag {
                kind: "key_state",
                value: bad_key_state,
            })
        );
    }
}

#[test]
fn input_event_rejects_truncated_frames_for_all_variants() {
    for event in sample_events() {
        let encoded = encode_input_event(&event).expect("sample event should encode");
        for prefix_len in 0..encoded.len() {
            assert!(
                decode_input_event(&encoded[..prefix_len]).is_err(),
                "truncated frame of len {prefix_len} should fail for {event:?}"
            );
        }

        let payload = &encoded[4..];
        for prefix_len in 0..payload.len() {
            assert!(
                decode_input_event_payload(&payload[..prefix_len]).is_err(),
                "truncated payload of len {prefix_len} should fail for {event:?}"
            );
        }
    }
}

#[test]
fn input_event_rejects_trailing_bytes_on_frame_and_payload() {
    for event in sample_events() {
        let encoded = encode_input_event(&event).expect("sample event should encode");

        let mut frame_with_trailing = encoded.clone();
        frame_with_trailing.push(0xAA);
        assert_eq!(
            decode_input_event(&frame_with_trailing),
            Err(ProtocolError::TrailingBytes { count: 1 })
        );

        let mut payload_with_trailing = encoded[4..].to_vec();
        payload_with_trailing.extend_from_slice(&[0x01, 0x02]);
        assert_eq!(
            decode_input_event_payload(&payload_with_trailing),
            Err(ProtocolError::TrailingBytes { count: 2 })
        );
    }
}

#[test]
fn input_event_rejects_empty_and_oversized_frames_and_payloads() {
    // Truncated length prefix
    assert_eq!(
        decode_input_event(&[]),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 4,
            actual: 0,
        })
    );
    assert_eq!(
        decode_input_event(&[0, 0, 1]),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 4,
            actual: 3,
        })
    );

    // Empty payload or zero length prefix
    assert_eq!(
        decode_input_event_payload(&[]),
        Err(ProtocolError::EmptyPayload)
    );
    assert_eq!(
        decode_input_event(&[0, 0, 0, 0]),
        Err(ProtocolError::EmptyPayload)
    );

    // Declared length > MAX_INPUT_EVENT_BYTES
    let too_big = (MAX_INPUT_EVENT_BYTES + 1) as u32;
    let mut header = too_big.to_be_bytes().to_vec();
    header.push(5);
    assert_eq!(
        decode_input_event(&header),
        Err(ProtocolError::FrameTooLarge {
            len: MAX_INPUT_EVENT_BYTES + 1,
            max_len: MAX_INPUT_EVENT_BYTES,
        })
    );

    let oversized_payload = vec![0u8; MAX_INPUT_EVENT_BYTES + 1];
    assert_eq!(
        decode_input_event_payload(&oversized_payload),
        Err(ProtocolError::FrameTooLarge {
            len: MAX_INPUT_EVENT_BYTES + 1,
            max_len: MAX_INPUT_EVENT_BYTES,
        })
    );
}

#[test]
fn input_event_roundtrip_touchpad_frame_empty_and_multi_finger() {
    let empty_lift = InputEvent {
        sequence: 100,
        client_ts_us: 200_000,
        payload: InputEventPayload::TouchpadFrame {
            contacts: Vec::new(),
        },
    };
    let encoded_empty = encode_input_event(&empty_lift).expect("empty lift frame should encode");
    assert_eq!(encoded_empty.len(), 4 + 8 + 8 + 2);
    assert_eq!(encoded_empty[20], 6);
    assert_eq!(encoded_empty[21], 0);
    assert_eq!(decode_input_event(&encoded_empty), Ok(empty_lift.clone()));
    assert_eq!(
        decode_input_event_payload(&encoded_empty[4..]),
        Ok(empty_lift)
    );

    let two_finger = InputEvent {
        sequence: 101,
        client_ts_us: 205_000,
        payload: InputEventPayload::TouchpadFrame {
            contacts: vec![
                TouchpadContact {
                    slot: 1,
                    x_norm: 0x1234,
                    y_norm: 0x5678,
                },
                TouchpadContact {
                    slot: 4,
                    x_norm: 0x9ABC,
                    y_norm: 0xDEF0,
                },
            ],
        },
    };
    let encoded_two = encode_input_event(&two_finger).expect("2-finger frame should encode");
    assert_eq!(encoded_two.len(), 4 + 8 + 8 + 2 + 2 * 5);
    assert_eq!(encoded_two[20], 6);
    assert_eq!(encoded_two[21], 2);
    assert_eq!(&encoded_two[22..27], &[1, 0x12, 0x34, 0x56, 0x78]);
    assert_eq!(&encoded_two[27..32], &[4, 0x9A, 0xBC, 0xDE, 0xF0]);
    assert_eq!(decode_input_event(&encoded_two), Ok(two_finger.clone()));
    assert_eq!(
        decode_input_event_payload(&encoded_two[4..]),
        Ok(two_finger)
    );

    let three_finger = InputEvent {
        sequence: 102,
        client_ts_us: 210_000,
        payload: InputEventPayload::TouchpadFrame {
            contacts: vec![
                TouchpadContact {
                    slot: 0,
                    x_norm: 10_000,
                    y_norm: 20_000,
                },
                TouchpadContact {
                    slot: 2,
                    x_norm: 30_000,
                    y_norm: 25_000,
                },
                TouchpadContact {
                    slot: 3,
                    x_norm: 50_000,
                    y_norm: 30_000,
                },
            ],
        },
    };
    let encoded_three = encode_input_event(&three_finger).expect("3-finger frame should encode");
    assert_eq!(encoded_three.len(), 4 + 8 + 8 + 2 + 3 * 5);
    assert_eq!(decode_input_event(&encoded_three), Ok(three_finger.clone()));
    assert_eq!(
        decode_input_event_payload(&encoded_three[4..]),
        Ok(three_finger)
    );

    let five_finger = InputEvent {
        sequence: 103,
        client_ts_us: 215_000,
        payload: InputEventPayload::TouchpadFrame {
            contacts: vec![
                TouchpadContact {
                    slot: 0,
                    x_norm: 0,
                    y_norm: 0,
                },
                TouchpadContact {
                    slot: 1,
                    x_norm: 16_384,
                    y_norm: 16_384,
                },
                TouchpadContact {
                    slot: 2,
                    x_norm: 32_768,
                    y_norm: 32_768,
                },
                TouchpadContact {
                    slot: 3,
                    x_norm: 49_152,
                    y_norm: 49_152,
                },
                TouchpadContact {
                    slot: 4,
                    x_norm: u16::MAX,
                    y_norm: u16::MAX,
                },
            ],
        },
    };
    let encoded_five = encode_input_event(&five_finger).expect("5-finger frame should encode");
    assert_eq!(encoded_five.len(), 4 + 8 + 8 + 2 + 5 * 5);
    assert_eq!(decode_input_event(&encoded_five), Ok(five_finger.clone()));
    assert_eq!(
        decode_input_event_payload(&encoded_five[4..]),
        Ok(five_finger)
    );
}

#[test]
fn input_event_rejects_touchpad_frame_with_too_many_contacts() {
    let six_contacts = InputEvent {
        sequence: 1,
        client_ts_us: 2,
        payload: InputEventPayload::TouchpadFrame {
            contacts: (0..6)
                .map(|slot| TouchpadContact {
                    slot,
                    x_norm: 1000,
                    y_norm: 2000,
                })
                .collect(),
        },
    };
    assert_eq!(
        encode_input_event(&six_contacts),
        Err(ProtocolError::FieldTooLarge {
            field: "touchpad_contacts",
            len: 6,
            max_len: MAX_TOUCHPAD_CONTACTS,
        })
    );

    for bad_count in [6u8, 10, 255] {
        let mut raw_payload = raw_event_header(1, 2, 6);
        raw_payload.push(bad_count);
        for slot in 0..bad_count.min(6) {
            raw_payload.push(slot % 5);
            raw_payload.extend_from_slice(&100u16.to_be_bytes());
            raw_payload.extend_from_slice(&200u16.to_be_bytes());
        }
        assert_eq!(
            decode_input_event_payload(&raw_payload),
            Err(ProtocolError::FieldTooLarge {
                field: "touchpad_contacts",
                len: usize::from(bad_count),
                max_len: MAX_TOUCHPAD_CONTACTS,
            })
        );
    }
}

#[test]
fn input_event_rejects_touchpad_frame_with_out_of_range_slot() {
    for bad_slot in [5u8, 6, 255] {
        let event = InputEvent {
            sequence: 1,
            client_ts_us: 2,
            payload: InputEventPayload::TouchpadFrame {
                contacts: vec![TouchpadContact {
                    slot: bad_slot,
                    x_norm: 1000,
                    y_norm: 2000,
                }],
            },
        };
        assert_eq!(
            encode_input_event(&event),
            Err(ProtocolError::InvalidTouchpadSlot {
                slot: bad_slot,
                max_slots: MAX_TOUCHPAD_CONTACTS,
            })
        );

        let mut raw_payload = raw_event_header(1, 2, 6);
        raw_payload.push(1);
        raw_payload.push(bad_slot);
        raw_payload.extend_from_slice(&1000u16.to_be_bytes());
        raw_payload.extend_from_slice(&2000u16.to_be_bytes());
        assert_eq!(
            decode_input_event_payload(&raw_payload),
            Err(ProtocolError::InvalidTouchpadSlot {
                slot: bad_slot,
                max_slots: MAX_TOUCHPAD_CONTACTS,
            })
        );
    }
}

#[test]
fn input_event_rejects_touchpad_frame_with_duplicate_slots() {
    let cases = [
        (
            vec![
                TouchpadContact {
                    slot: 0,
                    x_norm: 10,
                    y_norm: 20,
                },
                TouchpadContact {
                    slot: 0,
                    x_norm: 30,
                    y_norm: 40,
                },
            ],
            0u8,
        ),
        (
            vec![
                TouchpadContact {
                    slot: 0,
                    x_norm: 10,
                    y_norm: 20,
                },
                TouchpadContact {
                    slot: 2,
                    x_norm: 30,
                    y_norm: 40,
                },
                TouchpadContact {
                    slot: 1,
                    x_norm: 50,
                    y_norm: 60,
                },
                TouchpadContact {
                    slot: 2,
                    x_norm: 70,
                    y_norm: 80,
                },
            ],
            2u8,
        ),
    ];

    for (contacts, duplicate_slot) in cases {
        let event = InputEvent {
            sequence: 10,
            client_ts_us: 20,
            payload: InputEventPayload::TouchpadFrame {
                contacts: contacts.clone(),
            },
        };
        assert_eq!(
            encode_input_event(&event),
            Err(ProtocolError::DuplicateTouchpadSlot {
                slot: duplicate_slot,
            })
        );

        let mut raw_payload = raw_event_header(10, 20, 6);
        raw_payload.push(contacts.len() as u8);
        for contact in contacts {
            raw_payload.push(contact.slot);
            raw_payload.extend_from_slice(&contact.x_norm.to_be_bytes());
            raw_payload.extend_from_slice(&contact.y_norm.to_be_bytes());
        }
        assert_eq!(
            decode_input_event_payload(&raw_payload),
            Err(ProtocolError::DuplicateTouchpadSlot {
                slot: duplicate_slot,
            })
        );
    }
}

#[test]
fn input_event_rejects_truncated_and_trailing_touchpad_frame() {
    // Missing count byte after tag 6.
    let missing_count = raw_event_header(1, 2, 6);
    assert_eq!(
        decode_input_event_payload(&missing_count),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 18,
            actual: 17,
        })
    );

    // Declares 2 contacts (needs 18 + 10 = 28 bytes), provides only 1 contact + 2 bytes (25 bytes).
    let mut partial = raw_event_header(1, 2, 6);
    partial.push(2);
    partial.extend_from_slice(&[0, 0x10, 0x20, 0x30, 0x40, 1, 0x50]);
    assert_eq!(
        decode_input_event_payload(&partial),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 28,
            actual: 25,
        })
    );

    // Declares 0 contacts with 1 trailing byte.
    let mut extra_on_empty = raw_event_header(1, 2, 6);
    extra_on_empty.push(0);
    extra_on_empty.push(0xFF);
    assert_eq!(
        decode_input_event_payload(&extra_on_empty),
        Err(ProtocolError::TrailingBytes { count: 1 })
    );

    // Declares 1 contact with 3 trailing bytes.
    let mut extra_on_one = raw_event_header(1, 2, 6);
    extra_on_one.push(1);
    extra_on_one.extend_from_slice(&[0, 0x00, 0x01, 0x00, 0x02, 0xAA, 0xBB, 0xCC]);
    assert_eq!(
        decode_input_event_payload(&extra_on_one),
        Err(ProtocolError::TrailingBytes { count: 3 })
    );
}
