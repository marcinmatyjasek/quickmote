use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    fragment_encoded_packet, parse_video_datagram, ProtocolError, TrafficClass,
    VideoDatagramHeader, FLAG_HAS_PARAM_SETS, FLAG_KEYFRAME, VIDEO_DATAGRAM_CHANNEL,
    VIDEO_DATAGRAM_HEADER_LEN,
};

fn sample_h264_idr_with_param_sets(seq: u64, extra_bytes: usize) -> EncodedPacket {
    // Annex-B SPS (type 7) + PPS (type 8) + IDR (type 5) + filler
    let mut payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
    ];
    payload.extend((0..extra_bytes).map(|i| (i % 251) as u8));
    EncodedPacket {
        sequence: seq,
        codec: Codec::H264,
        backend: EncoderBackendKind::VaApi,
        is_keyframe: true,
        capture_start_us: 10_000,
        capture_done_us: 12_500,
        encode_start_us: 12_700,
        encode_done_us: 16_900,
        payload,
    }
}

fn sample_p_frame(seq: u64, size: usize) -> EncodedPacket {
    let mut payload = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A];
    while payload.len() < size {
        payload.push((payload.len() % 199) as u8);
    }
    payload.truncate(size);
    EncodedPacket {
        sequence: seq,
        codec: Codec::H264,
        backend: EncoderBackendKind::SoftwareX264,
        is_keyframe: false,
        capture_start_us: 20_000,
        capture_done_us: 22_000,
        encode_start_us: 22_100,
        encode_done_us: 25_000,
        payload,
    }
}

#[test]
fn video_datagram_channel_matches_traffic_class() {
    assert_eq!(VIDEO_DATAGRAM_CHANNEL, 2);
    assert_eq!(
        TrafficClass::VideoMedia.datagram_channel_id(),
        Some(VIDEO_DATAGRAM_CHANNEL)
    );
}

#[test]
fn fragment_and_parse_multi_fragment_keyframe_preserves_metadata_and_payload() {
    let packet = sample_h264_idr_with_param_sets(99, 3_000);
    let max_datagram_bytes = 1_200;

    let datagrams =
        fragment_encoded_packet(&packet, max_datagram_bytes).expect("fragmentation should succeed");
    assert_eq!(datagrams.len(), 3);

    let mut reassembled = Vec::new();
    for (idx, dgram) in datagrams.iter().enumerate() {
        assert!(dgram.len() <= max_datagram_bytes);
        assert_eq!(dgram[0], VIDEO_DATAGRAM_CHANNEL);

        let (header, slice) = parse_video_datagram(dgram).expect("datagram should parse");
        assert_eq!(
            header,
            VideoDatagramHeader {
                frame_seq: 99,
                frag_idx: idx as u16,
                frag_count: 3,
                flags: FLAG_KEYFRAME | FLAG_HAS_PARAM_SETS,
                capture_start_us: 10_000,
                capture_done_us: 12_500,
                encode_start_us: 12_700,
                encode_done_us: 16_900,
                payload_len: slice.len() as u16,
            }
        );
        assert!(header.is_keyframe());
        assert!(header.has_param_sets());
        assert_eq!(dgram.len(), VIDEO_DATAGRAM_HEADER_LEN + slice.len());
        reassembled.extend_from_slice(slice);
    }

    assert_eq!(reassembled, packet.payload);
}

#[test]
fn fragment_p_frame_clears_keyframe_and_param_set_flags() {
    let packet = sample_p_frame(7, 256);
    let datagrams = fragment_encoded_packet(&packet, 1_200).expect("fragmentation should succeed");
    assert_eq!(datagrams.len(), 1);

    let (header, slice) = parse_video_datagram(&datagrams[0]).expect("datagram should parse");
    assert!(!header.is_keyframe());
    assert!(!header.has_param_sets());
    assert_eq!(header.flags, 0);
    assert_eq!(header.frag_idx, 0);
    assert_eq!(header.frag_count, 1);
    assert_eq!(slice, packet.payload.as_slice());
}

#[test]
fn fragment_rejects_empty_payload_tiny_mtu_and_excessive_fragments() {
    let mut empty = sample_p_frame(1, 10);
    empty.payload.clear();
    assert!(matches!(
        fragment_encoded_packet(&empty, 1_200),
        Err(ProtocolError::EmptyPayload)
    ));

    let valid = sample_p_frame(2, 64);
    assert!(matches!(
        fragment_encoded_packet(&valid, VIDEO_DATAGRAM_HEADER_LEN),
        Err(ProtocolError::InvalidMaxDatagramSize { .. })
    ));
    assert!(matches!(
        fragment_encoded_packet(&valid, 0),
        Err(ProtocolError::InvalidMaxDatagramSize { .. })
    ));

    // With 1-byte payload chunks, 65_536 bytes requires 65_536 > u16::MAX fragments.
    let huge = sample_p_frame(3, usize::from(u16::MAX) + 1);
    assert!(matches!(
        fragment_encoded_packet(&huge, VIDEO_DATAGRAM_HEADER_LEN + 1),
        Err(ProtocolError::TooManyFragments { .. })
    ));
}

#[test]
fn parse_video_datagram_validates_channel_length_indices_and_payload_len() {
    let packet = sample_p_frame(5, 100);
    let valid = fragment_encoded_packet(&packet, 1_200)
        .expect("fragmentation should succeed")
        .pop()
        .expect("single fragment");

    // Empty input
    assert!(matches!(
        parse_video_datagram(&[]),
        Err(ProtocolError::TruncatedFrame { .. })
    ));

    // Wrong channel byte
    let mut wrong_channel = valid.clone();
    wrong_channel[0] = 1;
    assert!(matches!(
        parse_video_datagram(&wrong_channel),
        Err(ProtocolError::InvalidDatagramChannel {
            expected: 2,
            actual: 1
        })
    ));

    // Truncated header
    assert!(matches!(
        parse_video_datagram(&valid[..VIDEO_DATAGRAM_HEADER_LEN - 1]),
        Err(ProtocolError::TruncatedFrame { .. })
    ));

    // frag_count == 0 (bytes 11..13)
    let mut zero_count = valid.clone();
    zero_count[11] = 0;
    zero_count[12] = 0;
    assert!(matches!(
        parse_video_datagram(&zero_count),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 0,
            frag_count: 0
        })
    ));

    // frag_idx >= frag_count (bytes 9..11)
    let mut bad_idx = valid.clone();
    bad_idx[9] = 0;
    bad_idx[10] = 1; // frag_idx = 1, frag_count = 1
    assert!(matches!(
        parse_video_datagram(&bad_idx),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 1,
            frag_count: 1
        })
    ));

    // Declared payload_len mismatch (extra trailing byte)
    let mut extra_byte = valid.clone();
    extra_byte.push(0xAA);
    assert!(matches!(
        parse_video_datagram(&extra_byte),
        Err(ProtocolError::PayloadLengthMismatch {
            declared: 100,
            actual: 101
        })
    ));

    // Declared payload_len mismatch (truncated payload)
    let truncated_payload = &valid[..valid.len() - 1];
    assert!(matches!(
        parse_video_datagram(truncated_payload),
        Err(ProtocolError::PayloadLengthMismatch {
            declared: 100,
            actual: 99
        })
    ));
}
