use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    fragment_encoded_packet, fragment_encoded_packet_with_fec, parse_video_datagram, ProtocolError,
    TrafficClass, VideoDatagramHeader, FLAG_FEC_PARITY, FLAG_HAS_PARAM_SETS, FLAG_KEYFRAME,
    VIDEO_DATAGRAM_CHANNEL, VIDEO_DATAGRAM_HEADER_LEN,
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

#[test]
fn fragment_with_fec_emits_zero_one_or_two_parity_datagrams_within_mtu() {
    let max_datagram_bytes = 600;

    // 1-fragment frame: no FEC parity emitted.
    let single = sample_p_frame(1, 200);
    let single_dgrams = fragment_encoded_packet_with_fec(&single, max_datagram_bytes).unwrap();
    assert_eq!(single_dgrams.len(), 1);
    let (hdr, slice) = parse_video_datagram(&single_dgrams[0]).unwrap();
    assert!(!hdr.is_fec_parity());
    assert_eq!(hdr.frag_idx, 0);
    assert_eq!(hdr.frag_count, 1);
    assert_eq!(slice, single.payload.as_slice());

    // 3-fragment frame (2..6): 3 data fragments + 1 XOR parity datagram.
    let medium = sample_h264_idr_with_param_sets(2, 1_300);
    let med_dgrams = fragment_encoded_packet_with_fec(&medium, max_datagram_bytes).unwrap();
    assert_eq!(med_dgrams.len(), 4);
    for (idx, dgram) in med_dgrams.iter().enumerate() {
        assert!(dgram.len() <= max_datagram_bytes);
        let (h, payload) = parse_video_datagram(dgram).unwrap();
        assert_eq!(h.frame_seq, 2);
        assert_eq!(h.frag_count, 3);
        assert!(h.is_keyframe());
        assert!(h.has_param_sets());
        if idx < 3 {
            assert!(!h.is_fec_parity());
            assert_eq!(h.frag_idx, idx as u16);
        } else {
            assert!(h.is_fec_parity());
            assert_eq!(h.frag_idx, 0);
            assert_eq!(
                h.flags,
                FLAG_KEYFRAME | FLAG_HAS_PARAM_SETS | FLAG_FEC_PARITY
            );
            assert!(payload.len() >= 3);
        }
    }

    // 10-fragment frame (>= 6): 10 data fragments + 2 interleaved XOR parity datagrams.
    let large = sample_h264_idr_with_param_sets(3, 5_100);
    let large_dgrams = fragment_encoded_packet_with_fec(&large, max_datagram_bytes).unwrap();
    assert_eq!(large_dgrams.len(), 12);
    for (idx, dgram) in large_dgrams.iter().enumerate() {
        assert!(dgram.len() <= max_datagram_bytes);
        let (h, payload) = parse_video_datagram(dgram).unwrap();
        assert_eq!(h.frame_seq, 3);
        assert_eq!(h.frag_count, 10);
        if idx < 10 {
            assert!(!h.is_fec_parity());
            assert_eq!(h.frag_idx, idx as u16);
        } else {
            assert!(h.is_fec_parity());
            assert_eq!(h.frag_idx, (idx - 10) as u16);
            assert!(payload.len() >= 3);
        }
    }
}

#[test]
fn fragment_with_fec_and_parse_validate_fec_bounds() {
    let valid = sample_p_frame(4, 128);
    assert!(matches!(
        fragment_encoded_packet_with_fec(&valid, VIDEO_DATAGRAM_HEADER_LEN + 2),
        Err(ProtocolError::InvalidMaxDatagramSize {
            min_required,
            ..
        }) if min_required == VIDEO_DATAGRAM_HEADER_LEN + 3
    ));

    let mut empty = sample_p_frame(4, 16);
    empty.payload.clear();
    assert!(matches!(
        fragment_encoded_packet_with_fec(&empty, 1_200),
        Err(ProtocolError::EmptyPayload)
    ));

    // Build a valid 3-fragment FEC parity datagram and mutate invalid combinations.
    let dgrams = fragment_encoded_packet_with_fec(&sample_p_frame(5, 1_300), 600).unwrap();
    let parity = dgrams.last().unwrap().clone();

    // frag_count < 2 for parity must fail.
    let mut count_one = parity.clone();
    count_one[11] = 0;
    count_one[12] = 1;
    assert!(matches!(
        parse_video_datagram(&count_one),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 0,
            frag_count: 1
        })
    ));

    // frag_idx == 1 when frag_count == 3 (< 6) must fail (only 1 parity packet allowed).
    let mut bad_idx_small = parity.clone();
    bad_idx_small[9] = 0;
    bad_idx_small[10] = 1;
    assert!(matches!(
        parse_video_datagram(&bad_idx_small),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 1,
            frag_count: 3
        })
    ));

    // frag_idx == 2 when frag_count == 10 (>= 6) must fail (only 2 parity packets allowed).
    let mut bad_idx_large = parity.clone();
    bad_idx_large[9] = 0;
    bad_idx_large[10] = 2;
    bad_idx_large[11] = 0;
    bad_idx_large[12] = 10;
    assert!(matches!(
        parse_video_datagram(&bad_idx_large),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 2,
            frag_count: 10
        })
    ));

    // Parity payload shorter than 3 bytes (only 2-byte xor_len, 0 bytes of data) must fail.
    let mut short_parity = parity[..VIDEO_DATAGRAM_HEADER_LEN + 2].to_vec();
    short_parity[46] = 0;
    short_parity[47] = 2;
    assert!(matches!(
        parse_video_datagram(&short_parity),
        Err(ProtocolError::TruncatedFrame { .. })
    ));
}

#[test]
fn block_fec_interleaves_parity_across_large_multi_block_frames() {
    let max_datagram_bytes = 600;
    // max_chunk_bytes = 600 - 48 - 2 = 550 bytes.
    // 33 data fragments = 2 full blocks of 16 (4 parity) + 1 trailing fragment (1 parity) = 38 total.
    let payload_len = 32 * 550 + 123;
    let idr = sample_h264_idr_with_param_sets(10, payload_len);
    let dgrams = fragment_encoded_packet_with_fec(&idr, max_datagram_bytes).unwrap();
    assert_eq!(dgrams.len(), 33 + 5);

    let mut data_count = 0usize;
    let mut parity_indices = Vec::new();
    for dgram in &dgrams {
        assert!(dgram.len() <= max_datagram_bytes);
        let (hdr, _) = parse_video_datagram(dgram).unwrap();
        assert_eq!(hdr.frag_count, 33);
        if hdr.is_fec_parity() {
            parity_indices.push(hdr.frag_idx);
        } else {
            data_count += 1;
        }
    }
    assert_eq!(data_count, 33);
    assert_eq!(parity_indices, vec![0, 1, 2, 3, 4]);

    // Parity index 5 for frag_count=33 (trailing block has len 1, so only parity 0..=4 exist) fails.
    let mut invalid_tail = dgrams.last().unwrap().clone();
    invalid_tail[9] = 0;
    invalid_tail[10] = 5;
    assert!(matches!(
        parse_video_datagram(&invalid_tail),
        Err(ProtocolError::InvalidFragmentIndex {
            frag_idx: 5,
            frag_count: 33
        })
    ));
}

#[test]
fn fragment_encoded_packet_with_fec_marks_hevc_parameter_sets() {
    let mut payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0xAA, // HEVC VPS
        0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0xBB, // HEVC SPS
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xCC, // HEVC PPS
        0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xDD, // HEVC IDR
    ];
    payload.resize(10_000, 0x5A);

    let pkt = EncodedPacket {
        sequence: 11,
        codec: Codec::Hevc,
        backend: EncoderBackendKind::VideoToolbox,
        is_keyframe: true,
        capture_start_us: 100,
        capture_done_us: 200,
        encode_start_us: 200,
        encode_done_us: 1_200,
        payload,
    };

    let dgrams = fragment_encoded_packet_with_fec(&pkt, 1_150).unwrap();
    assert!(dgrams.len() > 10);
    for dgram in &dgrams {
        let (hdr, _) = parse_video_datagram(dgram).unwrap();
        assert!(hdr.is_keyframe());
        assert!(hdr.has_param_sets());
    }
}
