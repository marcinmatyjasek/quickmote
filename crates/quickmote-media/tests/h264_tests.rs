use quickmote_media::{
    contains_hevc_keyframe, contains_hevc_parameter_sets, contains_keyframe,
    contains_parameter_sets, parse_annex_b_hevc_nals, parse_annex_b_nals, AnnexBAccessUnitSplitter,
    HevcNalUnit, HevcNalUnitType, NalUnit, NalUnitType,
};

#[test]
fn parse_annex_b_nals_handles_3_and_4_byte_start_codes_and_leading_garbage() {
    // Leading garbage: [0xFF, 0x00, 0xAB]
    // 4-byte start code + SPS (0x67 -> type 7): [0x67, 0x42, 0x00, 0x1E]
    // 3-byte start code + PPS (0x68 -> type 8): [0x68, 0xCE, 0x3C]
    // 4-byte start code + SEI (0x06 -> type 6): [0x06, 0x05, 0x01]
    // 3-byte start code + IDR (0x65 -> type 5): [0x65, 0x88, 0x84]
    // 4-byte start code + Non-IDR (0x41 -> type 1): [0x41, 0x9A]
    // 3-byte start code + AUD (0x09 -> type 9): [0x09, 0xF0]
    // 4-byte start code + Filler/Other (0x0C -> type 12): [0x0C, 0xFF]
    let stream: Vec<u8> = vec![
        0xFF, 0x00, 0xAB, // leading garbage
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // PPS
        0x00, 0x00, 0x00, 0x01, 0x06, 0x05, 0x01, // SEI
        0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
        0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, // Non-IDR
        0x00, 0x00, 0x01, 0x09, 0xF0, // AUD
        0x00, 0x00, 0x00, 0x01, 0x0C, 0xFF, // Other(12)
    ];

    let nals = parse_annex_b_nals(&stream);
    assert_eq!(
        nals,
        vec![
            NalUnit {
                nal_type: NalUnitType::Sps,
                payload: &[0x67, 0x42, 0x00, 0x1E],
            },
            NalUnit {
                nal_type: NalUnitType::Pps,
                payload: &[0x68, 0xCE, 0x3C],
            },
            NalUnit {
                nal_type: NalUnitType::Sei,
                payload: &[0x06, 0x05, 0x01],
            },
            NalUnit {
                nal_type: NalUnitType::IdrSlice,
                payload: &[0x65, 0x88, 0x84],
            },
            NalUnit {
                nal_type: NalUnitType::NonIdrSlice,
                payload: &[0x41, 0x9A],
            },
            NalUnit {
                nal_type: NalUnitType::Aud,
                payload: &[0x09, 0xF0],
            },
            NalUnit {
                nal_type: NalUnitType::Other(12),
                payload: &[0x0C, 0xFF],
            },
        ]
    );
}

#[test]
fn contains_keyframe_and_parameter_sets_detect_idr_sps_and_pps() {
    let keyframe_with_params = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // PPS
        0x00, 0x00, 0x01, 0x65, 0x88, // IDR
    ];
    assert!(contains_keyframe(&keyframe_with_params));
    assert!(contains_parameter_sets(&keyframe_with_params));

    let idr_without_pps = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, // SPS only
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR
    ];
    assert!(contains_keyframe(&idr_without_pps));
    assert!(!contains_parameter_sets(&idr_without_pps));

    let p_frame = [0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x01];
    assert!(!contains_keyframe(&p_frame));
    assert!(!contains_parameter_sets(&p_frame));

    assert!(!contains_keyframe(&[]));
    assert!(!contains_parameter_sets(&[0xDE, 0xAD, 0xBE, 0xEF]));
}

#[test]
fn access_unit_splitter_splits_gop_frames_in_bulk_and_byte_by_byte() {
    let au1 = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // PPS
        0x00, 0x00, 0x01, 0x65, 0x88, 0x01, // IDR
    ];
    let au2 = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x02];
    let au3 = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // next GOP SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x03, // IDR
    ];

    let mut combined = Vec::new();
    combined.extend_from_slice(&[0xAA, 0xBB]); // leading garbage
    combined.extend_from_slice(&au1);
    combined.extend_from_slice(&au2);
    combined.extend_from_slice(&au3);

    // Bulk push
    let mut bulk_splitter = AnnexBAccessUnitSplitter::new();
    let mut bulk_aus = bulk_splitter.push(&combined);
    if let Some(last) = bulk_splitter.flush() {
        bulk_aus.push(last);
    }
    assert_eq!(bulk_aus, vec![au1.clone(), au2.clone(), au3.clone()]);

    // Byte-by-byte streaming push (splits right through start codes)
    let mut stream_splitter = AnnexBAccessUnitSplitter::new();
    let mut stream_aus = Vec::new();
    for byte in &combined {
        stream_aus.extend(stream_splitter.push(&[*byte]));
    }
    if let Some(last) = stream_splitter.flush() {
        stream_aus.push(last);
    }
    assert_eq!(stream_aus, vec![au1, au2, au3]);
}

#[test]
fn access_unit_splitter_splits_on_aud_and_handles_empty_flush() {
    let au1 = vec![
        0x00, 0x00, 0x00, 0x01, 0x09, 0x10, // AUD
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR
    ];
    let au2 = vec![
        0x00, 0x00, 0x00, 0x01, 0x09, 0x30, // AUD
        0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, // Non-IDR
    ];

    let mut splitter = AnnexBAccessUnitSplitter::new();
    assert_eq!(splitter.flush(), None);

    let mut out = splitter.push(&au1);
    assert!(
        out.is_empty(),
        "single AU waits until next AU start or flush"
    );

    out.extend(splitter.push(&au2));
    assert_eq!(out, vec![au1]);

    let final_au = splitter.flush().expect("second AU emitted on flush");
    assert_eq!(final_au, au2);
    assert_eq!(splitter.flush(), None);
}

#[test]
fn access_unit_splitter_keeps_multi_slice_frame_together_using_first_mb_in_slice() {
    // Frame 1: SPS + PPS + 2 IDR slices (slice 0 has first_mb_in_slice=0 -> 0x88,
    // slice 1 has first_mb_in_slice>0 -> 0x09 where MSB is 0).
    let frame1 = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x11, // IDR slice 0 (first_mb == 0)
        0x00, 0x00, 0x00, 0x01, 0x65, 0x09, 0x22, // IDR slice 1 (first_mb > 0)
    ];
    // Frame 2: 2 P-frame slices (slice 0 has first_mb=0 -> 0x9A, slice 1 has first_mb>0 -> 0x0B)
    let frame2 = vec![
        0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x33, // Non-IDR slice 0 (first_mb == 0)
        0x00, 0x00, 0x00, 0x01, 0x41, 0x0B, 0x44, // Non-IDR slice 1 (first_mb > 0)
    ];

    let mut combined = Vec::new();
    combined.extend_from_slice(&frame1);
    combined.extend_from_slice(&frame2);

    let mut splitter = AnnexBAccessUnitSplitter::new();
    let mut aus = Vec::new();
    for b in &combined {
        aus.extend(splitter.push(&[*b]));
    }
    if let Some(last) = splitter.flush() {
        aus.push(last);
    }

    assert_eq!(aus, vec![frame1, frame2]);
}

#[test]
fn hevc_annex_b_parsing_and_parameter_set_keyframe_detection() {
    // HEVC NAL header byte 0 = (nal_type << 1):
    // VPS(32) = 0x40, SPS(33) = 0x42, PPS(34) = 0x44, IDR_W_RADL(19) = 0x26, TRAIL_R(1) = 0x02
    let keyframe = [
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0xAA, // VPS
        0x00, 0x00, 0x01, 0x42, 0x01, 0xBB, 0xCC, // SPS
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xDD, // PPS
        0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xEE, 0xFF, // IDR_W_RADL
    ];
    let nals = parse_annex_b_hevc_nals(&keyframe);
    assert_eq!(
        nals,
        vec![
            HevcNalUnit {
                nal_type: HevcNalUnitType::Vps,
                payload: &[0x40, 0x01, 0xAA],
            },
            HevcNalUnit {
                nal_type: HevcNalUnitType::Sps,
                payload: &[0x42, 0x01, 0xBB, 0xCC],
            },
            HevcNalUnit {
                nal_type: HevcNalUnitType::Pps,
                payload: &[0x44, 0x01, 0xDD],
            },
            HevcNalUnit {
                nal_type: HevcNalUnitType::IrapSlice(19),
                payload: &[0x26, 0x01, 0xEE, 0xFF],
            },
        ]
    );
    assert!(contains_hevc_keyframe(&keyframe));
    assert!(contains_hevc_parameter_sets(&keyframe));

    let p_frame = [0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0x11, 0x22];
    assert!(!contains_hevc_keyframe(&p_frame));
    assert!(!contains_hevc_parameter_sets(&p_frame));

    let missing_vps = [
        0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0xBB, // SPS
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xDD, // PPS
        0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xEE, // IDR
    ];
    assert!(contains_hevc_keyframe(&missing_vps));
    assert!(!contains_hevc_parameter_sets(&missing_vps));
}
