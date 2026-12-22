use quickmote_media::{Codec, EncoderBackendKind};
use quickmote_protocol::{
    decode_control_message, decode_control_payload, encode_control_message, ControlMessage,
    FeatureFlags, KeyframeRequestReason, NegotiatedSession, NegotiationOffer, ProtocolError,
    ProtocolVersion, MAX_CONTROL_MESSAGE_BYTES, MAX_NACK_FRAGMENTS,
};

fn sample_messages() -> Vec<ControlMessage> {
    vec![
        ControlMessage::Hello {
            offer: NegotiationOffer {
                min_version: ProtocolVersion::new(1, 0),
                max_version: ProtocolVersion::new(1, 2),
                features: FeatureFlags::VIDEO_H264
                    .union(FeatureFlags::KEYFRAME_REQUEST)
                    .union(FeatureFlags::DIAGNOSTICS),
                codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
                app_version: "0.1.0-m2".to_string(),
            },
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
        ControlMessage::Welcome {
            negotiated: NegotiatedSession {
                version: ProtocolVersion::CURRENT,
                active_features: FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
                codec: Codec::H264,
            },
            width: 1920,
            height: 1080,
            fps: 60,
            encoder_backend: EncoderBackendKind::VaApi,
            hardware_accelerated: true,
        },
        ControlMessage::Welcome {
            negotiated: NegotiatedSession {
                version: ProtocolVersion::new(1, 1),
                active_features: FeatureFlags::empty(),
                codec: Codec::Av1,
            },
            width: 1280,
            height: 720,
            fps: 30,
            encoder_backend: EncoderBackendKind::SoftwareX264,
            hardware_accelerated: false,
        },
        ControlMessage::VersionMismatch {
            client_needs_update: true,
            required_min: ProtocolVersion::new(2, 0),
            peer_max: ProtocolVersion::new(1, 4),
            message: "Zaktualizuj klienta / Please update client".to_string(),
        },
        ControlMessage::KeyframeRequest {
            reason: KeyframeRequestReason::InitialSync,
            last_good_sequence: None,
        },
        ControlMessage::KeyframeRequest {
            reason: KeyframeRequestReason::PacketLoss,
            last_good_sequence: Some(42),
        },
        ControlMessage::KeyframeRequest {
            reason: KeyframeRequestReason::DecoderError,
            last_good_sequence: Some(u64::MAX),
        },
        ControlMessage::KeyframeRequest {
            reason: KeyframeRequestReason::Manual,
            last_good_sequence: Some(0),
        },
        ControlMessage::Ping {
            probe_id: 0x0123_4567_89AB_CDEF,
            sent_at_us: 1_234_567_890,
        },
        ControlMessage::Pong {
            probe_id: 0x0123_4567_89AB_CDEF,
            echoed_sent_at_us: 1_234_567_890,
        },
        ControlMessage::SessionEnd {
            reason: "user disconnected".to_string(),
        },
        ControlMessage::SessionCancel {
            reason: "user cancelled session".to_string(),
        },
        ControlMessage::AccessDenied {
            reason: "client certificate revoked by host".to_string(),
        },
        ControlMessage::PermissionUpdate {
            permissions_bits: 0x0000_0063,
        },
        ControlMessage::Nack {
            frame_seq: 123_456,
            missing_fragments: vec![0, 3, 7, 15],
        },
    ]
}

#[test]
fn control_messages_roundtrip_via_frame_and_payload_decoders() {
    for msg in sample_messages() {
        let encoded = encode_control_message(&msg).expect("encoding valid message should succeed");
        let encoded_again = encode_control_message(&msg).expect("encoding should be deterministic");
        assert_eq!(encoded, encoded_again);

        assert!(encoded.len() > 4);
        let declared_len = u32::from_be_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]);
        assert_eq!(declared_len as usize, encoded.len() - 4);

        let decoded_frame = decode_control_message(&encoded)
            .expect("decoding length-prefixed frame should succeed");
        assert_eq!(decoded_frame, msg);

        let decoded_payload =
            decode_control_payload(&encoded[4..]).expect("decoding raw payload should succeed");
        assert_eq!(decoded_payload, msg);
    }
}

#[test]
fn welcome_roundtrips_all_encoder_backends() {
    let backends = [
        EncoderBackendKind::VaApi,
        EncoderBackendKind::Nvenc,
        EncoderBackendKind::VideoToolbox,
        EncoderBackendKind::SoftwareX264,
        EncoderBackendKind::Fake,
    ];
    for backend in backends {
        let msg = ControlMessage::Welcome {
            negotiated: NegotiatedSession {
                version: ProtocolVersion::CURRENT,
                active_features: FeatureFlags::VIDEO_H264,
                codec: Codec::H264,
            },
            width: 640,
            height: 360,
            fps: 30,
            encoder_backend: backend,
            hardware_accelerated: backend.is_hardware(),
        };
        let encoded = encode_control_message(&msg).expect("encode should succeed");
        let decoded = decode_control_message(&encoded).expect("decode should succeed");
        assert_eq!(decoded, msg);
    }
}

#[test]
fn truncated_control_frames_and_trailing_bytes_are_rejected() {
    for msg in sample_messages() {
        let encoded = encode_control_message(&msg).expect("encode should succeed");

        for prefix_len in 0..encoded.len() {
            assert!(
                decode_control_message(&encoded[..prefix_len]).is_err(),
                "truncated frame of len {prefix_len} should fail for {msg:?}"
            );
        }

        let mut with_trailing = encoded.clone();
        with_trailing.push(0x00);
        assert!(decode_control_message(&with_trailing).is_err());

        let mut payload_with_trailing = encoded[4..].to_vec();
        payload_with_trailing.push(0xFF);
        assert!(matches!(
            decode_control_payload(&payload_with_trailing),
            Err(ProtocolError::TrailingBytes { count: 1 })
        ));
    }
}

#[test]
fn oversized_and_empty_control_messages_are_rejected() {
    assert_eq!(MAX_CONTROL_MESSAGE_BYTES, 64 * 1024);

    // Empty payload or zero length prefix
    assert!(decode_control_payload(&[]).is_err());
    assert!(decode_control_message(&[0, 0, 0, 0]).is_err());

    // Oversized frame on decode (prefix declares > MAX_CONTROL_MESSAGE_BYTES)
    let too_big = (MAX_CONTROL_MESSAGE_BYTES + 1) as u32;
    let mut header = too_big.to_be_bytes().to_vec();
    header.push(5); // Ping tag
    assert!(matches!(
        decode_control_message(&header),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    let oversized_payload = vec![0u8; MAX_CONTROL_MESSAGE_BYTES + 1];
    assert!(matches!(
        decode_control_payload(&oversized_payload),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    // Oversized message on encode
    let huge = ControlMessage::SessionEnd {
        reason: "a".repeat(MAX_CONTROL_MESSAGE_BYTES),
    };
    assert!(encode_control_message(&huge).is_err());
}

#[test]
fn invalid_tags_booleans_and_utf8_are_rejected_without_panicking() {
    // Unknown message tag
    assert!(matches!(
        decode_control_payload(&[0xFF]),
        Err(ProtocolError::InvalidTag { .. })
    ));

    // Invalid UTF-8 in SessionEnd (tag 7, len 2, invalid UTF-8 bytes)
    let bad_utf8 = [7u8, 0, 2, 0xFF, 0xFE];
    assert!(matches!(
        decode_control_payload(&bad_utf8),
        Err(ProtocolError::InvalidUtf8 { .. })
    ));

    // Invalid KeyframeRequestReason tag (tag 4, bad reason 99, None flag 0)
    let bad_reason = [4u8, 99, 0];
    assert!(matches!(
        decode_control_payload(&bad_reason),
        Err(ProtocolError::InvalidTag { .. })
    ));

    // Invalid Option discriminant in KeyframeRequest (tag 4, InitialSync 1, bad opt 2)
    let bad_opt = [4u8, 1, 2];
    assert!(matches!(
        decode_control_payload(&bad_opt),
        Err(ProtocolError::InvalidTag { .. })
    ));

    // Invalid boolean in Welcome
    let valid_welcome = encode_control_message(&ControlMessage::Welcome {
        negotiated: NegotiatedSession {
            version: ProtocolVersion::CURRENT,
            active_features: FeatureFlags::VIDEO_H264,
            codec: Codec::H264,
        },
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    })
    .expect("valid welcome encodes");
    let mut bad_bool_payload = valid_welcome[4..].to_vec();
    let last = bad_bool_payload.len() - 1;
    bad_bool_payload[last] = 2;
    assert!(matches!(
        decode_control_payload(&bad_bool_payload),
        Err(ProtocolError::InvalidTag { .. })
    ));
}

#[test]
fn m6_control_messages_use_expected_wire_tags_and_validate_utf8() {
    let cancel_frame = encode_control_message(&ControlMessage::SessionCancel {
        reason: "explicit cancel".to_string(),
    })
    .expect("SessionCancel encodes");
    assert_eq!(cancel_frame[4], 8, "SessionCancel must use wire tag 8");

    let denied_frame = encode_control_message(&ControlMessage::AccessDenied {
        reason: "Odmowa dostępu / Access denied".to_string(),
    })
    .expect("AccessDenied encodes");
    assert_eq!(denied_frame[4], 9, "AccessDenied must use wire tag 9");

    let perm_frame = encode_control_message(&ControlMessage::PermissionUpdate {
        permissions_bits: 0x1234_5678,
    })
    .expect("PermissionUpdate encodes");
    assert_eq!(perm_frame[4], 10, "PermissionUpdate must use wire tag 10");
    assert_eq!(&perm_frame[5..9], &0x1234_5678u32.to_be_bytes());

    // Invalid UTF-8 in SessionCancel (tag 8) and AccessDenied (tag 9)
    assert!(matches!(
        decode_control_payload(&[8u8, 0, 2, 0xFF, 0xFE]),
        Err(ProtocolError::InvalidUtf8 { field: "reason" })
    ));
    assert!(matches!(
        decode_control_payload(&[9u8, 0, 2, 0xC0, 0xAF]),
        Err(ProtocolError::InvalidUtf8 { field: "reason" })
    ));
}

#[test]
fn pair_request_and_pair_response_round_trip() {
    let req = ControlMessage::PairRequest {
        code: "ABCD-2345".to_string(),
        client_name: "MacBook Pro".to_string(),
    };
    let req_bytes = encode_control_message(&req).expect("encode PairRequest");
    assert_eq!(req_bytes[4], 11);
    assert_eq!(
        decode_control_message(&req_bytes).expect("decode PairRequest"),
        req
    );

    let resp = ControlMessage::PairResponse {
        accepted: true,
        host_device_id: "qm-host-1".to_string(),
        host_name: "Ubuntu Desktop".to_string(),
        permissions_bits: 0b111,
        reason: "paired".to_string(),
    };
    let resp_bytes = encode_control_message(&resp).expect("encode PairResponse");
    assert_eq!(resp_bytes[4], 12);
    assert_eq!(
        decode_control_message(&resp_bytes).expect("decode PairResponse"),
        resp
    );
}

#[test]
fn nack_round_trip_wire_layout_and_bounds_validation() {
    assert_eq!(MAX_NACK_FRAGMENTS, 64);

    // Single missing fragment and deterministic big-endian layout check.
    let single = ControlMessage::Nack {
        frame_seq: 0x0102_0304_0506_0708,
        missing_fragments: vec![42],
    };
    let encoded = encode_control_message(&single).expect("encode single Nack");
    // 4-byte len prefix + 1-byte tag (13) + 8-byte frame_seq + 2-byte count (1) + 2-byte frag_idx (42).
    assert_eq!(encoded.len(), 4 + 1 + 8 + 2 + 2);
    assert_eq!(encoded[4], 13);
    assert_eq!(&encoded[5..13], &0x0102_0304_0506_0708u64.to_be_bytes());
    assert_eq!(&encoded[13..15], &1u16.to_be_bytes());
    assert_eq!(&encoded[15..17], &42u16.to_be_bytes());
    assert_eq!(
        decode_control_message(&encoded).expect("decode single Nack"),
        single
    );

    // Maximum permitted fragment count round-trips cleanly.
    let max_nack = ControlMessage::Nack {
        frame_seq: 99,
        missing_fragments: (0..MAX_NACK_FRAGMENTS as u16).collect(),
    };
    let max_encoded = encode_control_message(&max_nack).expect("encode max Nack");
    assert_eq!(
        decode_control_message(&max_encoded).expect("decode max Nack"),
        max_nack
    );

    // Empty NACK payload is rejected on encode and decode.
    let empty_nack = ControlMessage::Nack {
        frame_seq: 10,
        missing_fragments: Vec::new(),
    };
    assert!(matches!(
        encode_control_message(&empty_nack),
        Err(ProtocolError::EmptyPayload)
    ));
    let mut raw_empty = vec![13u8];
    raw_empty.extend_from_slice(&10u64.to_be_bytes());
    raw_empty.extend_from_slice(&0u16.to_be_bytes());
    assert!(matches!(
        decode_control_payload(&raw_empty),
        Err(ProtocolError::EmptyPayload)
    ));

    // Oversized NACK payload (> MAX_NACK_FRAGMENTS) is rejected on encode and decode.
    let oversized_nack = ControlMessage::Nack {
        frame_seq: 11,
        missing_fragments: (0..=(MAX_NACK_FRAGMENTS as u16)).collect(),
    };
    assert!(matches!(
        encode_control_message(&oversized_nack),
        Err(ProtocolError::FieldTooLarge {
            field: "missing_fragments",
            len,
            max_len: MAX_NACK_FRAGMENTS,
        }) if len == MAX_NACK_FRAGMENTS + 1
    ));

    let mut raw_oversized = vec![13u8];
    raw_oversized.extend_from_slice(&11u64.to_be_bytes());
    raw_oversized.extend_from_slice(&((MAX_NACK_FRAGMENTS + 1) as u16).to_be_bytes());
    for idx in 0..=(MAX_NACK_FRAGMENTS as u16) {
        raw_oversized.extend_from_slice(&idx.to_be_bytes());
    }
    assert!(matches!(
        decode_control_payload(&raw_oversized),
        Err(ProtocolError::FieldTooLarge {
            field: "missing_fragments",
            len,
            max_len: MAX_NACK_FRAGMENTS,
        }) if len == MAX_NACK_FRAGMENTS + 1
    ));
}
