use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    classify_datagram_channel, classify_datagram_channel_for_version, decode_audio_datagram,
    decode_control_message, decode_control_message_for_version, decode_control_payload,
    decode_control_payload_for_version, decode_stream_preamble, decode_window_pointer_datagram,
    encode_audio_datagram, encode_control_message, encode_control_message_for_version,
    encode_stream_preamble, encode_window_pointer_datagram, filter_envelope_tlvs,
    fragment_window_packet, fragment_window_packet_with_fec, negotiate_session,
    parse_window_video_datagram, AudioDatagram, ControlMessage, DatagramChannel, DropReason,
    FeatureFlags, FrameReassemblerConfig, KeyframeRequestReason, MultiWindowReassembler,
    NegotiatedSession, NegotiationOffer, ProtocolError, ProtocolVersion, StreamPreamble, TlvField,
    TrafficClass, WindowFrameMeta, WindowPointerDatagram, WindowPointerMode,
    WindowPointerOrderFilter, AUDIO_DATAGRAM_CHANNEL, AUDIO_DATAGRAM_HEADER_LEN, FLAG_FEC_PARITY,
    FLAG_HAS_PARAM_SETS, FLAG_KEYFRAME, MAX_APPS_ENVELOPE_TLVS, MAX_AUDIO_PAYLOAD_BYTES,
    MAX_NACK_FRAGMENTS, STREAM_PREAMBLE_LEN, TLV_FLAG_CRITICAL, WINDOW_POINTER_DATAGRAM_CHANNEL,
    WINDOW_POINTER_DATAGRAM_LEN, WINDOW_VIDEO_DATAGRAM_CHANNEL, WINDOW_VIDEO_DATAGRAM_HEADER_LEN,
};

fn offer(
    min: ProtocolVersion,
    max: ProtocolVersion,
    features: FeatureFlags,
    codecs: Vec<Codec>,
) -> NegotiationOffer {
    NegotiationOffer {
        min_version: min,
        max_version: max,
        features,
        codecs,
        app_version: "0.2.0".to_string(),
    }
}

fn h264_keyframe_packet(sequence: u64, payload_len: usize) -> EncodedPacket {
    // Prefix with Annex-B SPS + PPS + IDR NAL start codes so FLAG_HAS_PARAM_SETS is set.
    let mut payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, // IDR
    ];
    let fill_len = payload_len.saturating_sub(payload.len());
    payload.extend((0..fill_len).map(|i| ((sequence as usize + i) & 0xFF) as u8));
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: sequence * 16_000,
        capture_done_us: sequence * 16_000 + 500,
        encode_start_us: sequence * 16_000 + 600,
        encode_done_us: sequence * 16_000 + 1_200,
        payload,
    }
}

fn h264_pframe_packet(sequence: u64, payload_len: usize) -> EncodedPacket {
    let mut payload = vec![0x00, 0x00, 0x00, 0x01, 0x41]; // non-IDR slice
    let fill_len = payload_len.saturating_sub(payload.len());
    payload.extend((0..fill_len).map(|i| ((sequence as usize * 7 + i) & 0xFF) as u8));
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: false,
        capture_start_us: sequence * 16_000,
        capture_done_us: sequence * 16_000 + 500,
        encode_start_us: sequence * 16_000 + 600,
        encode_done_us: sequence * 16_000 + 1_200,
        payload,
    }
}

fn default_window_meta(window_id: u32, generation: u32) -> WindowFrameMeta {
    WindowFrameMeta {
        window_id,
        generation,
        encoded_w: 1280,
        encoded_h: 720,
        content_w: 1280,
        content_h: 720,
        scale_fp: 256,
        geometry_epoch: 1,
    }
}

#[test]
fn version_constants_supports_apps_and_v1_1_feature_flags() {
    assert_eq!(ProtocolVersion::CURRENT, ProtocolVersion::V1_0);
    assert_eq!(ProtocolVersion::V1_0, ProtocolVersion::new(1, 0));
    assert_eq!(ProtocolVersion::V1_1, ProtocolVersion::new(1, 1));

    assert!(!ProtocolVersion::V1_0.supports_apps());
    assert!(ProtocolVersion::V1_1.supports_apps());
    assert!(ProtocolVersion::new(1, 2).supports_apps());
    assert!(ProtocolVersion::new(2, 0).supports_apps());

    assert_eq!(FeatureFlags::APPS_SESSION.bits(), 1 << 11);
    assert_eq!(FeatureFlags::RELATIVE_POINTER.bits(), 1 << 12);
    assert_eq!(FeatureFlags::APP_AUDIO.bits(), 1 << 13);
    assert_eq!(FeatureFlags::RICH_CLIPBOARD.bits(), 1 << 14);
    assert_eq!(FeatureFlags::WINDOW_MULTIPLEX.bits(), 1 << 15);

    let all_flags = [
        FeatureFlags::VIDEO_H264,
        FeatureFlags::VIDEO_HEVC,
        FeatureFlags::VIDEO_AV1,
        FeatureFlags::KEYFRAME_REQUEST,
        FeatureFlags::DIAGNOSTICS,
        FeatureFlags::INPUT_CONTROL,
        FeatureFlags::CLIPBOARD_TEXT,
        FeatureFlags::FILE_TRANSFER,
        FeatureFlags::VIDEO_FEC,
        FeatureFlags::TOUCHPAD_MULTITOUCH,
        FeatureFlags::CLIENT_CURSOR,
        FeatureFlags::APPS_SESSION,
        FeatureFlags::RELATIVE_POINTER,
        FeatureFlags::APP_AUDIO,
        FeatureFlags::RICH_CLIPBOARD,
        FeatureFlags::WINDOW_MULTIPLEX,
    ];
    let mut seen = FeatureFlags::empty();
    for flag in all_flags {
        assert_eq!(flag.bits().count_ones(), 1);
        assert!(!seen.contains(flag));
        seen = seen.union(flag);
    }
}

#[test]
fn negotiate_v1_0_with_v1_1_disables_all_v1_1_features_and_stays_v1_0() {
    let v1_0_features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::INPUT_CONTROL);
    let v1_1_features = v1_0_features
        .union(FeatureFlags::APPS_SESSION)
        .union(FeatureFlags::RELATIVE_POINTER)
        .union(FeatureFlags::APP_AUDIO)
        .union(FeatureFlags::RICH_CLIPBOARD)
        .union(FeatureFlags::WINDOW_MULTIPLEX);

    let v1_0_peer = offer(
        ProtocolVersion::V1_0,
        ProtocolVersion::V1_0,
        v1_0_features,
        vec![Codec::H264],
    );
    let v1_1_peer = offer(
        ProtocolVersion::V1_0,
        ProtocolVersion::V1_1,
        v1_1_features,
        vec![Codec::Hevc, Codec::H264],
    );

    // v1.0 client <-> v1.1 host
    let session = negotiate_session(&v1_0_peer, &v1_1_peer).expect("v1.0 <-> v1.1 must succeed");
    assert_eq!(session.version, ProtocolVersion::V1_0);
    assert!(!session.version.supports_apps());
    assert_eq!(session.active_features, v1_0_features);
    assert!(!session.active_features.contains(FeatureFlags::APPS_SESSION));
    assert!(!session
        .active_features
        .contains(FeatureFlags::RELATIVE_POINTER));
    assert!(!session.active_features.contains(FeatureFlags::APP_AUDIO));
    assert!(!session
        .active_features
        .contains(FeatureFlags::RICH_CLIPBOARD));
    assert!(!session
        .active_features
        .contains(FeatureFlags::WINDOW_MULTIPLEX));

    // v1.1 client <-> v1.0 host
    let session_rev =
        negotiate_session(&v1_1_peer, &v1_0_peer).expect("v1.1 <-> v1.0 must succeed");
    assert_eq!(session_rev.version, ProtocolVersion::V1_0);
    assert_eq!(session_rev.active_features, v1_0_features);

    // Defensive: even if a misbehaving v1.0 peer advertised v1.1 feature bits, negotiating v1.0
    // must not leave v1.1 bits active.
    let misbehaving_v1_0 = offer(
        ProtocolVersion::V1_0,
        ProtocolVersion::V1_0,
        v1_1_features,
        vec![Codec::H264],
    );
    let session_masked = negotiate_session(&misbehaving_v1_0, &v1_1_peer)
        .expect("v1.0 negotiation should succeed with v1.1 bits masked");
    assert_eq!(session_masked.version, ProtocolVersion::V1_0);
    assert_eq!(session_masked.active_features, v1_0_features);

    // v1.1 client <-> v1.1 host enables v1.1 features
    let session_v1_1 =
        negotiate_session(&v1_1_peer, &v1_1_peer).expect("v1.1 <-> v1.1 must succeed");
    assert_eq!(session_v1_1.version, ProtocolVersion::V1_1);
    assert!(session_v1_1.version.supports_apps());
    assert_eq!(session_v1_1.active_features, v1_1_features);
}

#[test]
fn v1_0_control_tags_1_through_13_wire_bytes_are_strictly_frozen() {
    let golden_cases: Vec<(ControlMessage, Vec<u8>)> = vec![
        (
            ControlMessage::Hello {
                offer: NegotiationOffer {
                    min_version: ProtocolVersion::V1_0,
                    max_version: ProtocolVersion::V1_0,
                    features: FeatureFlags::VIDEO_H264,
                    codecs: vec![Codec::H264],
                    app_version: "0.1".to_string(),
                },
                preferred_width: 1920,
                preferred_height: 1080,
                preferred_fps: 60,
            },
            vec![
                0, 0, 0, 33, // payload len = 33
                1,  // TAG_HELLO
                0, 1, 0, 0, // min 1.0
                0, 1, 0, 0, // max 1.0
                0, 0, 0, 1, // VIDEO_H264
                0, 1, 1, // 1 codec: H264
                0, 3, b'0', b'.', b'1', // "0.1"
                0, 0, 7, 128, // 1920
                0, 0, 4, 56, // 1080
                0, 0, 0, 60, // 60
            ],
        ),
        (
            ControlMessage::Welcome {
                negotiated: NegotiatedSession {
                    version: ProtocolVersion::V1_0,
                    active_features: FeatureFlags::VIDEO_H264,
                    codec: Codec::H264,
                },
                width: 1280,
                height: 720,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            vec![
                0, 0, 0, 24, // payload len = 24
                2,  // TAG_WELCOME
                0, 1, 0, 0, // 1.0
                0, 0, 0, 1, // VIDEO_H264
                1, // H264
                0, 0, 5, 0, // 1280
                0, 0, 2, 208, // 720
                0, 0, 0, 60, // 60
                5,  // Fake
                0,  // hw=false
            ],
        ),
        (
            ControlMessage::VersionMismatch {
                client_needs_update: true,
                required_min: ProtocolVersion::new(2, 0),
                peer_max: ProtocolVersion::V1_0,
                message: "up".to_string(),
            },
            vec![
                0, 0, 0, 14, // len = 14
                3,  // TAG_VERSION_MISMATCH
                1,  // client_needs_update
                0, 2, 0, 0, // 2.0
                0, 1, 0, 0, // 1.0
                0, 2, b'u', b'p',
            ],
        ),
        (
            ControlMessage::KeyframeRequest {
                reason: KeyframeRequestReason::PacketLoss,
                last_good_sequence: Some(9),
            },
            vec![
                0, 0, 0, 11, // len = 11
                4,  // TAG_KEYFRAME_REQUEST
                2,  // PacketLoss
                1,  // Some
                0, 0, 0, 0, 0, 0, 0, 9,
            ],
        ),
        (
            ControlMessage::Ping {
                probe_id: 1,
                sent_at_us: 2,
            },
            vec![
                0, 0, 0, 17, // len = 17
                5,  // TAG_PING
                0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2,
            ],
        ),
        (
            ControlMessage::Pong {
                probe_id: 1,
                echoed_sent_at_us: 2,
            },
            vec![
                0, 0, 0, 17, // len = 17
                6,  // TAG_PONG
                0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2,
            ],
        ),
        (
            ControlMessage::SessionEnd {
                reason: "ok".to_string(),
            },
            vec![0, 0, 0, 5, 7, 0, 2, b'o', b'k'],
        ),
        (
            ControlMessage::SessionCancel {
                reason: "no".to_string(),
            },
            vec![0, 0, 0, 5, 8, 0, 2, b'n', b'o'],
        ),
        (
            ControlMessage::AccessDenied {
                reason: "x".to_string(),
            },
            vec![0, 0, 0, 4, 9, 0, 1, b'x'],
        ),
        (
            ControlMessage::PermissionUpdate {
                permissions_bits: 0x0102_0304,
            },
            vec![0, 0, 0, 5, 10, 1, 2, 3, 4],
        ),
        (
            ControlMessage::PairRequest {
                code: "AB".to_string(),
                client_name: "C".to_string(),
            },
            vec![0, 0, 0, 8, 11, 0, 2, b'A', b'B', 0, 1, b'C'],
        ),
        (
            ControlMessage::PairResponse {
                accepted: true,
                host_device_id: "H".to_string(),
                host_name: "N".to_string(),
                permissions_bits: 7,
                reason: "R".to_string(),
            },
            vec![
                0, 0, 0, 15, 12, 1, 0, 1, b'H', 0, 1, b'N', 0, 0, 0, 7, 0, 1, b'R',
            ],
        ),
        (
            ControlMessage::Nack {
                frame_seq: 5,
                missing_fragments: vec![2],
            },
            vec![0, 0, 0, 13, 13, 0, 0, 0, 0, 0, 0, 0, 5, 0, 1, 0, 2],
        ),
    ];

    for (msg, expected_wire) in golden_cases {
        let encoded = encode_control_message(&msg).expect("encode v1.0 message");
        assert_eq!(encoded, expected_wire, "wire bytes changed for {msg:?}");
        let encoded_v1_0 = encode_control_message_for_version(&msg, ProtocolVersion::V1_0)
            .expect("v1.0 encoder must accept v1.0 tags");
        assert_eq!(encoded_v1_0, expected_wire);
        let decoded_v1_0 = decode_control_message_for_version(&encoded, ProtocolVersion::V1_0)
            .expect("v1.0 decoder must accept v1.0 tags");
        assert_eq!(decoded_v1_0, msg);
    }
}

#[test]
fn v1_1_control_messages_roundtrip_and_are_guarded_against_v1_0_peers() {
    let envelope = ControlMessage::AppsEnvelope {
        version: 1,
        tlvs: vec![
            TlvField {
                tag: 0x0001,
                flags: 0,
                value: vec![1, 2, 3],
            },
            TlvField {
                tag: 0x0042,
                flags: TLV_FLAG_CRITICAL,
                value: vec![0xAA, 0xBB],
            },
        ],
    };
    let win_nack = ControlMessage::WindowNack {
        window_id: 77,
        frame_seq: 9_001,
        missing_fragments: vec![0, 4, 9],
    };
    let win_kf_some = ControlMessage::WindowKeyframeRequest {
        window_id: 77,
        generation: 3,
        reason: KeyframeRequestReason::PacketLoss,
        last_good_sequence: Some(9_000),
    };
    let win_kf_none = ControlMessage::WindowKeyframeRequest {
        window_id: 88,
        generation: 1,
        reason: KeyframeRequestReason::InitialSync,
        last_good_sequence: None,
    };

    let cases = [
        (14u8, envelope),
        (15u8, win_nack),
        (16u8, win_kf_some),
        (16u8, win_kf_none),
    ];

    for (expected_tag, msg) in cases {
        // v1.1 endpoints must never emit v1.1 control messages to v1.0 peers.
        assert!(matches!(
            encode_control_message_for_version(&msg, ProtocolVersion::V1_0),
            Err(ProtocolError::UnsupportedForVersion {
                negotiated: ProtocolVersion::V1_0,
                required: ProtocolVersion::V1_1,
                ..
            })
        ));

        let encoded = encode_control_message_for_version(&msg, ProtocolVersion::V1_1)
            .expect("v1.1 encoder should succeed");
        assert_eq!(encoded[4], expected_tag);
        assert_eq!(
            encode_control_message(&msg).expect("default encoder should match"),
            encoded
        );

        // v1.0 decoders must reject unknown v1.1 tags cleanly.
        assert_eq!(
            decode_control_message_for_version(&encoded, ProtocolVersion::V1_0),
            Err(ProtocolError::InvalidTag {
                kind: "control_message",
                value: expected_tag,
            })
        );
        assert_eq!(
            decode_control_payload_for_version(&encoded[4..], ProtocolVersion::V1_0),
            Err(ProtocolError::InvalidTag {
                kind: "control_message",
                value: expected_tag,
            })
        );

        // v1.1 decoders round-trip cleanly.
        assert_eq!(
            decode_control_message_for_version(&encoded, ProtocolVersion::V1_1)
                .expect("v1.1 frame decode"),
            msg
        );
        assert_eq!(
            decode_control_message(&encoded).expect("default frame decode"),
            msg
        );
        assert_eq!(
            decode_control_payload(&encoded[4..]).expect("default payload decode"),
            msg
        );
    }

    // WindowNack rejects empty and oversized missing_fragments.
    assert_eq!(
        encode_control_message(&ControlMessage::WindowNack {
            window_id: 1,
            frame_seq: 1,
            missing_fragments: Vec::new(),
        }),
        Err(ProtocolError::EmptyPayload)
    );
    assert!(matches!(
        encode_control_message(&ControlMessage::WindowNack {
            window_id: 1,
            frame_seq: 1,
            missing_fragments: (0..=(MAX_NACK_FRAGMENTS as u16)).collect(),
        }),
        Err(ProtocolError::FieldTooLarge {
            field: "missing_fragments",
            max_len: MAX_NACK_FRAGMENTS,
            ..
        })
    ));
}

#[test]
fn apps_envelope_skips_unknown_non_critical_tlvs_and_rejects_unknown_critical_tlvs() {
    let known_a = TlvField {
        tag: 1,
        flags: 0,
        value: b"hello".to_vec(),
    };
    let unknown_skippable = TlvField {
        tag: 0x9999,
        flags: 0, // TLV_FLAG_CRITICAL unset -> skippable
        value: vec![0xDE, 0xAD, 0xBE, 0xEF],
    };
    let known_b = TlvField {
        tag: 2,
        flags: TLV_FLAG_CRITICAL,
        value: vec![42],
    };

    let msg = ControlMessage::AppsEnvelope {
        version: 1,
        tlvs: vec![known_a.clone(), unknown_skippable, known_b.clone()],
    };
    let wire = encode_control_message(&msg).expect("encode AppsEnvelope");
    let ControlMessage::AppsEnvelope { version, tlvs } =
        decode_control_message(&wire).expect("decode AppsEnvelope")
    else {
        panic!("expected AppsEnvelope");
    };
    assert_eq!(version, 1);

    let kept = filter_envelope_tlvs(&tlvs, |tag| tag == 1 || tag == 2)
        .expect("unknown non-critical TLV must be skipped");
    assert_eq!(kept, vec![&known_a, &known_b]);

    // Unknown critical TLV MUST be rejected.
    let unknown_critical = TlvField {
        tag: 0x8888,
        flags: TLV_FLAG_CRITICAL,
        value: vec![1, 2],
    };
    let critical_msg = ControlMessage::AppsEnvelope {
        version: 1,
        tlvs: vec![known_a, unknown_critical],
    };
    let wire_crit = encode_control_message(&critical_msg).expect("encode critical TLV envelope");
    let ControlMessage::AppsEnvelope {
        tlvs: crit_tlvs, ..
    } = decode_control_message(&wire_crit).expect("wire decode critical TLV envelope")
    else {
        panic!("expected AppsEnvelope");
    };
    assert_eq!(
        filter_envelope_tlvs(&crit_tlvs, |tag| tag == 1),
        Err(ProtocolError::UnknownCriticalTlv { tag: 0x8888 })
    );

    // Exceeding MAX_APPS_ENVELOPE_TLVS is rejected on encode and decode.
    let too_many_tlvs: Vec<TlvField> = (0..=MAX_APPS_ENVELOPE_TLVS)
        .map(|i| TlvField {
            tag: i as u16,
            flags: 0,
            value: vec![],
        })
        .collect();
    assert!(matches!(
        encode_control_message(&ControlMessage::AppsEnvelope {
            version: 1,
            tlvs: too_many_tlvs,
        }),
        Err(ProtocolError::FieldTooLarge {
            field: "tlvs",
            max_len: MAX_APPS_ENVELOPE_TLVS,
            ..
        })
    ));
}

#[test]
fn stream_preambles_roundtrip_and_reject_invalid_inputs() {
    assert_eq!(STREAM_PREAMBLE_LEN, 4);

    let cases = [
        (StreamPreamble::Control, *b"QMSC"),
        (StreamPreamble::Input, *b"QMIN"),
        (StreamPreamble::Clipboard, *b"QMCP"),
        (StreamPreamble::AppsControl, *b"QMAP"),
        (StreamPreamble::CatalogLowPriority, *b"QMCT"),
        (StreamPreamble::FileTransfer, *b"QMFT"),
    ];

    for (preamble, expected_bytes) in cases {
        let encoded = encode_stream_preamble(preamble);
        assert_eq!(encoded, expected_bytes);
        assert_eq!(
            decode_stream_preamble(&encoded).expect("decode valid stream preamble"),
            preamble
        );
    }

    // Truncated
    assert_eq!(
        decode_stream_preamble(b"QMS"),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 4,
            actual: 3,
        })
    );
    assert_eq!(
        decode_stream_preamble(b""),
        Err(ProtocolError::TruncatedFrame {
            expected_at_least: 4,
            actual: 0,
        })
    );

    // Trailing bytes
    assert_eq!(
        decode_stream_preamble(b"QMSCX"),
        Err(ProtocolError::TrailingBytes { count: 1 })
    );

    // Unknown preamble bytes
    assert_eq!(
        decode_stream_preamble(b"QMXX"),
        Err(ProtocolError::InvalidStreamPreamble { bytes: *b"QMXX" })
    );
    assert_eq!(
        decode_stream_preamble(b"\x00\x00\x00\x05"),
        Err(ProtocolError::InvalidStreamPreamble {
            bytes: [0, 0, 0, 5],
        })
    );
}

#[test]
fn window_video_datagram_fragmentation_parsing_and_dimension_validation() {
    assert_eq!(WINDOW_VIDEO_DATAGRAM_CHANNEL, 3);
    assert_eq!(WINDOW_VIDEO_DATAGRAM_HEADER_LEN, 70);

    // Valid odd content dimensions with padded even encoded surface (crop rectangle).
    let odd_crop_meta = WindowFrameMeta {
        window_id: 42,
        generation: 7,
        encoded_w: 802,
        encoded_h: 604,
        content_w: 801,
        content_h: 603,
        scale_fp: 512, // 2.0x
        geometry_epoch: 19,
    };
    let packet = h264_keyframe_packet(101, 2_500);
    let max_dgram = 600;
    let datagrams = fragment_window_packet(&odd_crop_meta, &packet, max_dgram)
        .expect("odd cropped window packet should fragment cleanly");

    assert!(datagrams.len() >= 5);
    let mut reconstructed = Vec::new();
    for (idx, dgram) in datagrams.iter().enumerate() {
        assert!(dgram.len() <= max_dgram);
        assert_eq!(dgram[0], WINDOW_VIDEO_DATAGRAM_CHANNEL);

        let (hdr, payload) = parse_window_video_datagram(dgram).expect("parse window datagram");
        assert_eq!(hdr.window_id, 42);
        assert_eq!(hdr.generation, 7);
        assert_eq!(hdr.frame_seq, 101);
        assert_eq!(hdr.frag_idx, idx as u16);
        assert_eq!(hdr.frag_count, datagrams.len() as u16);
        assert_eq!(hdr.flags, FLAG_KEYFRAME | FLAG_HAS_PARAM_SETS);
        assert!(hdr.is_keyframe());
        assert!(hdr.has_param_sets());
        assert!(!hdr.is_fec_parity());
        assert_eq!(hdr.encoded_w, 802);
        assert_eq!(hdr.encoded_h, 604);
        assert_eq!(hdr.content_w, 801);
        assert_eq!(hdr.content_h, 603);
        assert_eq!(hdr.scale_fp, 512);
        assert_eq!(hdr.geometry_epoch, 19);
        assert_eq!(usize::from(hdr.payload_len), payload.len());
        reconstructed.extend_from_slice(payload);
    }
    assert_eq!(reconstructed, packet.payload);

    // FEC fragmentation produces parity datagrams with FLAG_FEC_PARITY.
    let fec_datagrams = fragment_window_packet_with_fec(&odd_crop_meta, &packet, max_dgram)
        .expect("window packet FEC fragmentation");
    assert!(fec_datagrams.len() > datagrams.len());
    assert!(fec_datagrams.iter().all(|d| d.len() <= max_dgram));
    let parity_count = fec_datagrams
        .iter()
        .filter(|d| {
            let (hdr, _) = parse_window_video_datagram(d).expect("parse FEC window datagram");
            (hdr.flags & FLAG_FEC_PARITY) != 0
        })
        .count();
    assert!(parity_count >= 1);

    // Malformed dimensions: zero width/height or content > encoded MUST be rejected on both
    // fragment and parse paths.
    let bad_dims = [
        (0, 720, 1280, 720),
        (1280, 0, 1280, 720),
        (1280, 720, 0, 720),
        (1280, 720, 1280, 0),
        (800, 600, 801, 600),
        (800, 600, 800, 601),
    ];
    for (encoded_w, encoded_h, content_w, content_h) in bad_dims {
        let bad_meta = WindowFrameMeta {
            encoded_w,
            encoded_h,
            content_w,
            content_h,
            ..odd_crop_meta
        };
        assert_eq!(
            fragment_window_packet(&bad_meta, &packet, max_dgram),
            Err(ProtocolError::InvalidWindowDimensions {
                encoded_w,
                encoded_h,
                content_w,
                content_h,
            })
        );

        // Mutate a valid wire datagram to carry the malformed dimensions and verify parse rejects it.
        let mut mutated = datagrams[0].clone();
        mutated[22..24].copy_from_slice(&encoded_w.to_be_bytes());
        mutated[24..26].copy_from_slice(&encoded_h.to_be_bytes());
        mutated[26..28].copy_from_slice(&content_w.to_be_bytes());
        mutated[28..30].copy_from_slice(&content_h.to_be_bytes());
        assert_eq!(
            parse_window_video_datagram(&mutated),
            Err(ProtocolError::InvalidWindowDimensions {
                encoded_w,
                encoded_h,
                content_w,
                content_h,
            })
        );
    }

    // max_datagram_bytes too small is rejected.
    assert!(matches!(
        fragment_window_packet(&odd_crop_meta, &packet, WINDOW_VIDEO_DATAGRAM_HEADER_LEN),
        Err(ProtocolError::InvalidMaxDatagramSize { .. })
    ));
}

#[test]
fn window_pointer_datagram_roundtrip_and_per_window_order_filter() {
    assert_eq!(WINDOW_POINTER_DATAGRAM_CHANNEL, 4);
    assert_eq!(WINDOW_POINTER_DATAGRAM_LEN, 38);

    let abs_ptr = WindowPointerDatagram {
        window_id: 10,
        generation: 2,
        geometry_epoch: 5,
        mode: WindowPointerMode::Absolute,
        x_or_dx: 640,
        y_or_dy: 360,
        sequence: 100,
        client_ts_us: 1_234_567,
    };
    let rel_ptr = WindowPointerDatagram {
        window_id: 10,
        generation: 2,
        geometry_epoch: 5,
        mode: WindowPointerMode::Relative,
        x_or_dx: -18,
        y_or_dy: 27,
        sequence: 101,
        client_ts_us: 1_235_000,
    };

    for ptr in [abs_ptr, rel_ptr] {
        let encoded = encode_window_pointer_datagram(&ptr);
        assert_eq!(encoded.len(), WINDOW_POINTER_DATAGRAM_LEN);
        assert_eq!(encoded[0], WINDOW_POINTER_DATAGRAM_CHANNEL);
        assert_eq!(
            decode_window_pointer_datagram(&encoded).expect("decode pointer datagram"),
            ptr
        );
    }

    // Invalid mode byte rejected.
    let mut bad_mode = encode_window_pointer_datagram(&abs_ptr);
    bad_mode[13] = 2;
    assert_eq!(
        decode_window_pointer_datagram(&bad_mode),
        Err(ProtocolError::InvalidTag {
            kind: "window_pointer_mode",
            value: 2,
        })
    );

    // Wrong channel, truncated, trailing rejected.
    let mut wrong_ch = encode_window_pointer_datagram(&abs_ptr);
    wrong_ch[0] = 1;
    assert_eq!(
        decode_window_pointer_datagram(&wrong_ch),
        Err(ProtocolError::InvalidDatagramChannel {
            expected: WINDOW_POINTER_DATAGRAM_CHANNEL,
            actual: 1,
        })
    );
    assert!(matches!(
        decode_window_pointer_datagram(&wrong_ch[..10]),
        Err(ProtocolError::InvalidDatagramChannel { .. })
    ));
    let valid_bytes = encode_window_pointer_datagram(&abs_ptr);
    assert!(matches!(
        decode_window_pointer_datagram(&valid_bytes[..WINDOW_POINTER_DATAGRAM_LEN - 1]),
        Err(ProtocolError::TruncatedFrame { .. })
    ));
    let mut with_extra = valid_bytes.to_vec();
    with_extra.push(0);
    assert_eq!(
        decode_window_pointer_datagram(&with_extra),
        Err(ProtocolError::TrailingBytes { count: 1 })
    );

    // Per-window ordering filter isolates windows and rejects stale generations.
    let mut filter = WindowPointerOrderFilter::new();
    let w1_s10 = WindowPointerDatagram {
        window_id: 1,
        generation: 1,
        sequence: 10,
        ..abs_ptr
    };
    let w1_s8 = WindowPointerDatagram {
        window_id: 1,
        generation: 1,
        sequence: 8,
        ..abs_ptr
    };
    let w2_s5 = WindowPointerDatagram {
        window_id: 2,
        generation: 1,
        sequence: 5,
        ..rel_ptr
    };

    assert!(filter.accept(&w1_s10));
    assert!(!filter.accept(&w1_s10)); // duplicate
    assert!(!filter.accept(&w1_s8)); // older on window 1
    assert!(filter.accept(&w2_s5)); // lower seq on window 2 is completely independent!
    assert_eq!(filter.last_sequence(1), Some(10));
    assert_eq!(filter.last_sequence(2), Some(5));
    assert_eq!(filter.dropped_for_window(1), 2);
    assert_eq!(filter.dropped_for_window(2), 0);
    assert_eq!(filter.dropped_out_of_order(), 2);

    // Generation bump on window 1 resets sequence and rejects stale generation 1.
    let w1_gen2_s1 = WindowPointerDatagram {
        window_id: 1,
        generation: 2,
        sequence: 1,
        ..abs_ptr
    };
    let w1_stale_gen1 = WindowPointerDatagram {
        window_id: 1,
        generation: 1,
        sequence: 999,
        ..abs_ptr
    };
    assert!(filter.accept(&w1_gen2_s1));
    assert!(!filter.accept(&w1_stale_gen1));
    assert_eq!(filter.last_sequence(1), Some(1));
    assert!(filter.remove_window(1));
    assert_eq!(filter.last_sequence(1), None);
}

#[test]
fn audio_datagram_roundtrip_and_validation() {
    assert_eq!(AUDIO_DATAGRAM_CHANNEL, 5);
    assert_eq!(AUDIO_DATAGRAM_HEADER_LEN, 24);

    let audio = AudioDatagram {
        stream_id: 3,
        window_id: 42,
        sequence: 777,
        sample_rate_hz: 48_000,
        channels: 2,
        payload: vec![0xF8, 0xFF, 0xFE, 0x11, 0x22, 0x33],
    };

    let wire = encode_audio_datagram(&audio).expect("encode valid audio datagram");
    assert_eq!(wire[0], AUDIO_DATAGRAM_CHANNEL);
    assert_eq!(wire.len(), AUDIO_DATAGRAM_HEADER_LEN + audio.payload.len());
    assert_eq!(
        decode_audio_datagram(&wire).expect("decode valid audio datagram"),
        audio
    );

    // Invalid configs and payload bounds
    assert_eq!(
        encode_audio_datagram(&AudioDatagram {
            sample_rate_hz: 0,
            ..audio.clone()
        }),
        Err(ProtocolError::InvalidAudioConfig {
            sample_rate_hz: 0,
            channels: 2,
        })
    );
    assert_eq!(
        encode_audio_datagram(&AudioDatagram {
            channels: 0,
            ..audio.clone()
        }),
        Err(ProtocolError::InvalidAudioConfig {
            sample_rate_hz: 48_000,
            channels: 0,
        })
    );
    assert_eq!(
        encode_audio_datagram(&AudioDatagram {
            channels: 9,
            ..audio.clone()
        }),
        Err(ProtocolError::InvalidAudioConfig {
            sample_rate_hz: 48_000,
            channels: 9,
        })
    );
    assert_eq!(
        encode_audio_datagram(&AudioDatagram {
            payload: Vec::new(),
            ..audio.clone()
        }),
        Err(ProtocolError::EmptyPayload)
    );
    assert!(matches!(
        encode_audio_datagram(&AudioDatagram {
            payload: vec![0u8; MAX_AUDIO_PAYLOAD_BYTES + 1],
            ..audio.clone()
        }),
        Err(ProtocolError::FrameTooLarge {
            max_len: MAX_AUDIO_PAYLOAD_BYTES,
            ..
        })
    ));

    // Payload length mismatch on decode
    let mut bad_len = wire.clone();
    bad_len.push(0x99);
    assert!(matches!(
        decode_audio_datagram(&bad_len),
        Err(ProtocolError::PayloadLengthMismatch { .. })
    ));
}

#[test]
fn datagram_channel_classification_gates_ch3_4_5_behind_v1_1() {
    for ch in [
        WINDOW_VIDEO_DATAGRAM_CHANNEL,
        WINDOW_POINTER_DATAGRAM_CHANNEL,
        AUDIO_DATAGRAM_CHANNEL,
    ] {
        let bytes = [ch, 0, 1, 2];
        // Legacy v1.0 classifier strictly rejects ch=3, 4, 5.
        assert_eq!(
            classify_datagram_channel(&bytes),
            Err(ProtocolError::InvalidTag {
                kind: "datagram_channel",
                value: ch,
            })
        );
        assert_eq!(
            classify_datagram_channel_for_version(&bytes, ProtocolVersion::V1_0),
            Err(ProtocolError::InvalidTag {
                kind: "datagram_channel",
                value: ch,
            })
        );
    }

    assert_eq!(
        classify_datagram_channel_for_version(&[1], ProtocolVersion::V1_1),
        Ok(DatagramChannel::PointerPosition)
    );
    assert_eq!(
        classify_datagram_channel_for_version(&[2], ProtocolVersion::V1_1),
        Ok(DatagramChannel::VideoMedia)
    );
    assert_eq!(
        classify_datagram_channel_for_version(&[3], ProtocolVersion::V1_1),
        Ok(DatagramChannel::WindowVideo)
    );
    assert_eq!(
        classify_datagram_channel_for_version(&[4], ProtocolVersion::V1_1),
        Ok(DatagramChannel::WindowPointer)
    );
    assert_eq!(
        classify_datagram_channel_for_version(&[5], ProtocolVersion::V1_1),
        Ok(DatagramChannel::Audio)
    );
    assert_eq!(
        classify_datagram_channel_for_version(&[6], ProtocolVersion::V1_1),
        Err(ProtocolError::InvalidTag {
            kind: "datagram_channel",
            value: 6,
        })
    );

    assert_eq!(DatagramChannel::WindowVideo.channel_id(), 3);
    assert_eq!(DatagramChannel::WindowPointer.channel_id(), 4);
    assert_eq!(DatagramChannel::Audio.channel_id(), 5);
    assert_eq!(
        DatagramChannel::WindowVideo.traffic_class(),
        TrafficClass::VideoMedia
    );
    assert_eq!(
        DatagramChannel::WindowPointer.traffic_class(),
        TrafficClass::PointerPosition
    );
    assert_eq!(
        DatagramChannel::Audio.traffic_class(),
        TrafficClass::VideoMedia
    );
}

#[test]
fn multi_window_reassembler_isolates_loss_and_drops_stale_generations() {
    let config = FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 50_000,
        keyframe_request_cooldown_us: 100_000,
    };
    let mut mux = MultiWindowReassembler::new(config);

    let meta_a = default_window_meta(1, 1);
    let meta_b = default_window_meta(2, 1);
    let meta_c = default_window_meta(3, 1);

    // Deliver initial keyframes on windows A, B, and C.
    for meta in [meta_a, meta_b, meta_c] {
        let kf = h264_keyframe_packet(1, 400);
        let dgrams = fragment_window_packet(&meta, &kf, 600).expect("fragment keyframe");
        assert_eq!(dgrams.len(), 1);
        let out = mux.push_datagram(&dgrams[0], 1_000).expect("push keyframe");
        assert_eq!(out.window_id, meta.window_id);
        assert_eq!(out.generation, 1);
        assert_eq!(out.ready_frames.len(), 1);
        assert_eq!(out.ready_frames[0].meta, meta);
        assert_eq!(out.ready_frames[0].frame.sequence, 1);
        assert_eq!(mux.is_awaiting_keyframe(meta.window_id), Some(false));
    }
    assert_eq!(mux.active_windows(), vec![(1, 1), (2, 1), (3, 1)]);

    // Simulate packet loss on window A: fragment 0 of a 2-fragment P-frame arrives, fragment 1 lost.
    let p2_a = h264_pframe_packet(2, 900);
    let dgrams_a = fragment_window_packet(&meta_a, &p2_a, 600).expect("fragment P-frame A");
    assert_eq!(dgrams_a.len(), 2);
    let out_a = mux
        .push_datagram(&dgrams_a[0], 10_000)
        .expect("push partial A");
    assert!(out_a.ready_frames.is_empty());

    // Expire window A past max_frame_age_us (10_000 + 50_000 = 60_000).
    let expired = mux.expire_stale(65_000);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].window_id, 1);
    assert_eq!(expired[0].generation, 1);
    assert!(expired[0].request_keyframe);
    assert_eq!(expired[0].dropped, vec![(2, DropReason::IncompleteFrame)]);

    // Window A is now awaiting_keyframe, while windows B and C are completely unaffected!
    assert_eq!(mux.is_awaiting_keyframe(1), Some(true));
    assert_eq!(mux.is_awaiting_keyframe(2), Some(false));
    assert_eq!(mux.is_awaiting_keyframe(3), Some(false));

    // Windows B and C continue decoding P-frames cleanly without interruption.
    for meta in [meta_b, meta_c] {
        let p2 = h264_pframe_packet(2, 300);
        let dgrams = fragment_window_packet(&meta, &p2, 600).expect("fragment P-frame");
        let out = mux
            .push_datagram(&dgrams[0], 70_000)
            .expect("push P-frame on healthy window");
        assert_eq!(out.ready_frames.len(), 1);
        assert_eq!(out.ready_frames[0].frame.sequence, 2);
        assert!(!out.request_keyframe);
        assert_eq!(mux.is_awaiting_keyframe(meta.window_id), Some(false));
    }

    // Register generation 2 for window A (e.g. after window resize).
    assert!(mux.register_window(1, 2));
    assert_eq!(mux.active_windows(), vec![(1, 2), (2, 1), (3, 1)]);
    assert!(!mux.register_window(1, 1)); // stale registration ignored

    // Any datagram arriving from stale generation 1 for window A is rejected cleanly.
    let stale_kf = h264_keyframe_packet(50, 200);
    let stale_dgrams = fragment_window_packet(&meta_a, &stale_kf, 600).expect("fragment stale");
    let stale_out = mux
        .push_datagram(&stale_dgrams[0], 80_000)
        .expect("stale generation drop should not error");
    assert!(stale_out.stale_generation_dropped);
    assert!(stale_out.ready_frames.is_empty());
    assert_eq!(stale_out.dropped, vec![(50, DropReason::DuplicateOrLate)]);

    // Fresh generation 2 keyframe for window A decodes cleanly.
    let meta_a_gen2 = WindowFrameMeta {
        generation: 2,
        encoded_w: 1600,
        encoded_h: 900,
        content_w: 1599,
        content_h: 899,
        geometry_epoch: 2,
        ..meta_a
    };
    let gen2_kf = h264_keyframe_packet(1, 300);
    let gen2_dgrams =
        fragment_window_packet(&meta_a_gen2, &gen2_kf, 600).expect("fragment gen2 keyframe");
    let gen2_out = mux
        .push_datagram(&gen2_dgrams[0], 85_000)
        .expect("push gen2 keyframe");
    assert!(!gen2_out.stale_generation_dropped);
    assert_eq!(gen2_out.ready_frames.len(), 1);
    assert_eq!(gen2_out.ready_frames[0].meta, meta_a_gen2);
    assert_eq!(mux.is_awaiting_keyframe(1), Some(false));

    // Removing a window cleans up its state cleanly.
    assert!(mux.remove_window(2));
    assert!(!mux.remove_window(2));
    assert_eq!(mux.active_windows(), vec![(1, 2), (3, 1)]);
    assert_eq!(mux.is_awaiting_keyframe(2), None);
}

#[test]
fn multi_window_reassembler_fec_nack_inconsistent_meta_and_implicit_generation_bump() {
    let config = FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 100_000,
        keyframe_request_cooldown_us: 100_000,
    };
    let mut mux = MultiWindowReassembler::new(config);
    let meta = default_window_meta(10, 1);

    // 1. FEC recovery on window 10 recovers a dropped data fragment cleanly.
    let kf = h264_keyframe_packet(1, 1_500);
    let fec_dgrams = fragment_window_packet_with_fec(&meta, &kf, 600).expect("fragment with FEC");
    assert!(fec_dgrams.len() >= 4);
    // Drop data fragment 1 and deliver all remaining data + parity datagrams.
    let mut delivered = None;
    for (i, dgram) in fec_dgrams.iter().enumerate() {
        if i == 1 {
            continue;
        }
        let out = mux
            .push_datagram(dgram, 1_000 + i as u64 * 100)
            .expect("push FEC dgram");
        if let Some(frame) = out.ready_frames.into_iter().next() {
            delivered = Some(frame);
        }
    }
    let recovered = delivered.expect("FEC should recover missing fragment on window 10");
    assert_eq!(recovered.meta, meta);
    assert_eq!(recovered.frame.payload, kf.payload);
    assert_eq!(
        mux.window_reassembler(10).map(|r| r.fec_recovered_frames()),
        Some(1)
    );

    // 2. Per-window NACK collection reports exact (window_id, generation, frame_seq, missing).
    let p2 = h264_pframe_packet(2, 1_500);
    let p2_dgrams = fragment_window_packet(&meta, &p2, 600).expect("fragment P2");
    assert!(p2_dgrams.len() >= 3);
    // Deliver frag 0 and frag 2, creating an interior gap at frag 1.
    mux.push_datagram(&p2_dgrams[0], 10_000)
        .expect("push frag 0");
    mux.push_datagram(&p2_dgrams[2], 10_500)
        .expect("push frag 2");
    let nacks = mux.collect_nacks(25_000, 10_000);
    assert_eq!(nacks.len(), 1);
    assert_eq!(nacks[0].window_id, 10);
    assert_eq!(nacks[0].generation, 1);
    assert_eq!(nacks[0].nack.frame_seq, 2);
    assert_eq!(nacks[0].nack.missing_fragments, vec![1]);

    // 3. Inconsistent WindowFrameMeta across fragments of the same frame is rejected.
    let mut conflicting_meta = meta;
    conflicting_meta.geometry_epoch = 999;
    let conflicting_dgrams =
        fragment_window_packet(&conflicting_meta, &p2, 600).expect("fragment conflicting P2");
    assert!(matches!(
        mux.push_datagram(&conflicting_dgrams[1], 11_000),
        Err(ProtocolError::InconsistentFragmentMetadata { frame_seq: 2, .. })
    ));

    // 4. Implicit generation bump via incoming datagram discards generation 1 and rejects
    //    subsequent stale generation 1 datagrams.
    let gen3_meta = WindowFrameMeta {
        generation: 3,
        ..meta
    };
    let gen3_kf = h264_keyframe_packet(1, 300);
    let gen3_dgrams = fragment_window_packet(&gen3_meta, &gen3_kf, 600).expect("fragment gen3");
    let gen3_out = mux
        .push_datagram(&gen3_dgrams[0], 30_000)
        .expect("push gen3");
    assert_eq!(gen3_out.generation, 3);
    assert_eq!(gen3_out.ready_frames.len(), 1);
    assert_eq!(mux.active_generation(10), Some(3));

    let stale_out = mux
        .push_datagram(&p2_dgrams[1], 31_000)
        .expect("stale drop");
    assert!(stale_out.stale_generation_dropped);
    assert!(stale_out.ready_frames.is_empty());
}

#[test]
fn v1_1_control_messages_reject_truncation_and_trailing_bytes() {
    let msgs = [
        ControlMessage::AppsEnvelope {
            version: 2,
            tlvs: vec![TlvField {
                tag: 7,
                flags: 0,
                value: vec![1, 2, 3, 4],
            }],
        },
        ControlMessage::WindowNack {
            window_id: 5,
            frame_seq: 99,
            missing_fragments: vec![0, 2],
        },
        ControlMessage::WindowKeyframeRequest {
            window_id: 5,
            generation: 2,
            reason: KeyframeRequestReason::ClientBackpressure,
            last_good_sequence: Some(98),
        },
    ];

    for msg in msgs {
        let encoded = encode_control_message(&msg).expect("encode v1.1 control msg");
        for prefix in 0..encoded.len() {
            assert!(
                decode_control_message(&encoded[..prefix]).is_err(),
                "prefix len {prefix} must fail for {msg:?}"
            );
        }
        let mut with_trailing = encoded.clone();
        with_trailing.push(0xAA);
        assert_eq!(
            decode_control_message(&with_trailing),
            Err(ProtocolError::TrailingBytes { count: 1 })
        );
    }
}
