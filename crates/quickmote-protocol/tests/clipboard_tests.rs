use quickmote_protocol::{
    decode_clipboard_message, decode_clipboard_payload, encode_clipboard_message, ClipboardMessage,
    ProtocolError, MAX_CLIPBOARD_MESSAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
};

#[test]
fn clipboard_max_text_bytes_is_one_mib() {
    assert_eq!(MAX_CLIPBOARD_TEXT_BYTES, 1024 * 1024);
    const {
        assert!(MAX_CLIPBOARD_MESSAGE_BYTES > MAX_CLIPBOARD_TEXT_BYTES);
    }
}

#[test]
fn clipboard_text_update_roundtrips_deterministically_for_ascii_unicode_and_empty() {
    let samples = [
        ClipboardMessage::TextUpdate {
            seq: 0,
            origin_id: 0,
            text: String::new(),
        },
        ClipboardMessage::TextUpdate {
            seq: 1,
            origin_id: 0xDEAD_BEEF_CAFE_BABE,
            text: "Hello Quickmote clipboard!".to_string(),
        },
        ClipboardMessage::TextUpdate {
            seq: u64::MAX,
            origin_id: 42,
            text: "Zażółć gęślą jaźń — ąćęłńóśźż ĄĆĘŁŃÓŚŹŻ 🚀\nLine 2".to_string(),
        },
    ];

    for msg in samples {
        let encoded = encode_clipboard_message(&msg).expect("valid clipboard message encodes");
        let encoded_again = encode_clipboard_message(&msg).expect("encoding must be deterministic");
        assert_eq!(encoded, encoded_again);

        assert!(encoded.len() > 4);
        let declared_len = u32::from_be_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]);
        assert_eq!(declared_len as usize, encoded.len() - 4);

        let decoded = decode_clipboard_message(&encoded)
            .expect("length-prefixed clipboard frame should decode");
        assert_eq!(decoded, msg);

        let decoded_payload =
            decode_clipboard_payload(&encoded[4..]).expect("raw clipboard payload should decode");
        assert_eq!(decoded_payload, msg);
    }
}

#[test]
fn clipboard_exact_max_size_roundtrips_and_one_byte_over_is_rejected() {
    let exact_max = ClipboardMessage::TextUpdate {
        seq: 7,
        origin_id: 99,
        text: "a".repeat(MAX_CLIPBOARD_TEXT_BYTES),
    };
    let encoded = encode_clipboard_message(&exact_max)
        .expect("clipboard text of exactly MAX_CLIPBOARD_TEXT_BYTES must encode");
    let decoded = decode_clipboard_message(&encoded)
        .expect("clipboard text of exactly MAX_CLIPBOARD_TEXT_BYTES must decode");
    assert_eq!(decoded, exact_max);

    let too_large = ClipboardMessage::TextUpdate {
        seq: 8,
        origin_id: 99,
        text: "a".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1),
    };
    let err = encode_clipboard_message(&too_large)
        .expect_err("clipboard text exceeding MAX_CLIPBOARD_TEXT_BYTES must fail encoding");
    assert!(matches!(
        err,
        ProtocolError::FieldTooLarge { .. } | ProtocolError::FrameTooLarge { .. }
    ));

    // Oversized length prefix on decode must be rejected before allocating payload.
    let declared_too_big = ((MAX_CLIPBOARD_MESSAGE_BYTES + 1) as u32).to_be_bytes();
    let mut oversized_frame = declared_too_big.to_vec();
    oversized_frame.push(1);
    assert!(matches!(
        decode_clipboard_message(&oversized_frame),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    // Oversized raw payload must be rejected.
    let oversized_payload = vec![1u8; MAX_CLIPBOARD_MESSAGE_BYTES + 1];
    assert!(matches!(
        decode_clipboard_payload(&oversized_payload),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

#[test]
fn clipboard_decoder_rejects_empty_truncated_trailing_invalid_tag_and_invalid_utf8() {
    // Empty payload and zero length prefix
    assert!(matches!(
        decode_clipboard_payload(&[]),
        Err(ProtocolError::EmptyPayload)
    ));
    assert!(matches!(
        decode_clipboard_message(&[0, 0, 0, 0]),
        Err(ProtocolError::EmptyPayload)
    ));

    // Truncated frame at every prefix boundary
    let msg = ClipboardMessage::TextUpdate {
        seq: 12,
        origin_id: 34,
        text: "quickmote".to_string(),
    };
    let encoded = encode_clipboard_message(&msg).expect("encode succeeds");
    for prefix_len in 0..encoded.len() {
        assert!(
            decode_clipboard_message(&encoded[..prefix_len]).is_err(),
            "truncated clipboard frame of length {prefix_len} must be rejected"
        );
    }

    // Trailing bytes on frame and raw payload
    let mut frame_with_trailing = encoded.clone();
    frame_with_trailing.push(0x00);
    assert!(matches!(
        decode_clipboard_message(&frame_with_trailing),
        Err(ProtocolError::TrailingBytes { count: 1 })
    ));

    let mut payload_with_trailing = encoded[4..].to_vec();
    payload_with_trailing.extend_from_slice(&[0xAA, 0xBB]);
    assert!(matches!(
        decode_clipboard_payload(&payload_with_trailing),
        Err(ProtocolError::TrailingBytes { count: 2 })
    ));

    // Invalid message tag
    let mut bad_tag_payload = encoded[4..].to_vec();
    bad_tag_payload[0] = 0x7F;
    assert!(matches!(
        decode_clipboard_payload(&bad_tag_payload),
        Err(ProtocolError::InvalidTag { value: 0x7F, .. })
    ));

    // Invalid UTF-8 in text field
    let mut bad_utf8 = Vec::new();
    bad_utf8.push(1u8); // TAG_TEXT_UPDATE
    bad_utf8.extend_from_slice(&1u64.to_be_bytes());
    bad_utf8.extend_from_slice(&2u64.to_be_bytes());
    bad_utf8.extend_from_slice(&3u32.to_be_bytes());
    bad_utf8.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
    assert!(matches!(
        decode_clipboard_payload(&bad_utf8),
        Err(ProtocolError::InvalidUtf8 { field: "text" })
    ));
}
