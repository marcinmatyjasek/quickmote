use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    fragment_encoded_packet, fragment_encoded_packet_with_fec, DropReason, FrameReassembler,
    FrameReassemblerConfig, NackRequest, ProtocolError,
};

fn make_idr(sequence: u64, size: usize) -> EncodedPacket {
    let mut payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
    ];
    while payload.len() < size {
        payload.push(((payload.len() + sequence as usize) % 251) as u8);
    }
    payload.truncate(size);
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: sequence * 16_000,
        capture_done_us: sequence * 16_000 + 2_000,
        encode_start_us: sequence * 16_000 + 2_200,
        encode_done_us: sequence * 16_000 + 5_000,
        payload,
    }
}

fn make_p_frame(sequence: u64, size: usize) -> EncodedPacket {
    let mut payload = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A];
    while payload.len() < size {
        payload.push(((payload.len() + sequence as usize) % 241) as u8);
    }
    payload.truncate(size);
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: false,
        capture_start_us: sequence * 16_000,
        capture_done_us: sequence * 16_000 + 1_500,
        encode_start_us: sequence * 16_000 + 1_700,
        encode_done_us: sequence * 16_000 + 4_000,
        payload,
    }
}

#[test]
fn starts_awaiting_keyframe_drops_p_frames_and_throttles_keyframe_requests() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    assert!(reassembler.is_awaiting_keyframe());
    assert_eq!(reassembler.last_delivered_sequence(), None);

    let p1 = fragment_encoded_packet(&make_p_frame(1, 200), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&p1[0], 1_000).unwrap();
    assert!(out1.ready_frames.is_empty());
    assert_eq!(out1.dropped, vec![(1, DropReason::AwaitingKeyframe)]);
    assert!(out1.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());

    // Second P-frame while still awaiting keyframe is dropped without spamming request_keyframe.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 200), 1_200).unwrap();
    let out2 = reassembler.push_datagram(&p2[0], 17_000).unwrap();
    assert!(out2.ready_frames.is_empty());
    assert_eq!(out2.dropped, vec![(2, DropReason::AwaitingKeyframe)]);
    assert!(!out2.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
}

#[test]
fn out_of_order_and_duplicate_fragments_reassemble_and_convert_to_encoded_packet() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    let idr = make_idr(10, 2_500);
    let frags = fragment_encoded_packet(&idr, 900).unwrap();
    assert_eq!(frags.len(), 3);

    // Deliver frag 2, then duplicate frag 2, then frag 0, then frag 1.
    let out = reassembler.push_datagram(&frags[2], 10_000).unwrap();
    assert!(out.ready_frames.is_empty());
    assert!(out.dropped.is_empty());
    assert!(!out.request_keyframe);

    let out_dup = reassembler.push_datagram(&frags[2], 10_100).unwrap();
    assert!(out_dup.ready_frames.is_empty());
    assert!(out_dup.dropped.is_empty());

    let out0 = reassembler.push_datagram(&frags[0], 10_200).unwrap();
    assert!(out0.ready_frames.is_empty());

    let out1 = reassembler.push_datagram(&frags[1], 10_500).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());
    assert_eq!(reassembler.last_delivered_sequence(), Some(10));
    assert!(!out1.request_keyframe);
    assert!(out1.dropped.is_empty());
    assert_eq!(out1.ready_frames.len(), 1);

    let frame = out1.ready_frames.into_iter().next().unwrap();
    assert_eq!(frame.sequence, 10);
    assert!(frame.is_keyframe);
    assert!(frame.has_param_sets);
    assert_eq!(frame.received_at_us, 10_500);
    assert_eq!(frame.payload, idr.payload);

    let reconstructed = frame.into_encoded_packet(Codec::H264, EncoderBackendKind::Fake);
    assert_eq!(reconstructed, idr);
}

#[test]
fn consecutive_and_slightly_reordered_p_frames_deliver_in_decode_order() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());

    let idr10 = fragment_encoded_packet(&make_idr(10, 400), 1_200).unwrap();
    let p11 = fragment_encoded_packet(&make_p_frame(11, 1_500), 900).unwrap();
    let p12 = fragment_encoded_packet(&make_p_frame(12, 400), 1_200).unwrap();
    assert_eq!(p11.len(), 2);

    let out10 = reassembler.push_datagram(&idr10[0], 1_000).unwrap();
    assert_eq!(out10.ready_frames.len(), 1);
    assert_eq!(out10.ready_frames[0].sequence, 10);

    // Frame 11 arrives partially, then frame 12 arrives complete before frame 11 completes.
    let out11_a = reassembler.push_datagram(&p11[0], 17_000).unwrap();
    assert!(out11_a.ready_frames.is_empty());

    let out12 = reassembler.push_datagram(&p12[0], 18_000).unwrap();
    assert!(out12.ready_frames.is_empty());
    assert!(out12.dropped.is_empty());

    // Now frame 11 finishes -> both 11 and 12 are released in decode order.
    let out11_b = reassembler.push_datagram(&p11[1], 19_000).unwrap();
    assert!(out11_b.dropped.is_empty());
    assert!(!out11_b.request_keyframe);
    let seqs: Vec<u64> = out11_b.ready_frames.iter().map(|f| f.sequence).collect();
    assert_eq!(seqs, vec![11, 12]);
    assert_eq!(reassembler.last_delivered_sequence(), Some(12));
}

#[test]
fn newer_complete_keyframe_jumps_stale_gop_and_drops_older_inflight_frames() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Frame 2 is incomplete; frame 3 is complete and queued behind frame 2.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    reassembler.push_datagram(&p2[0], 17_000).unwrap();
    reassembler.push_datagram(&p3[0], 33_000).unwrap();

    // Newer complete IDR 4 arrives -> drops 2 and 3 as StaleGopJump, delivers 4 immediately.
    let idr4 = fragment_encoded_packet(&make_idr(4, 300), 1_200).unwrap();
    let out4 = reassembler.push_datagram(&idr4[0], 49_000).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());
    assert!(!out4.request_keyframe);
    assert_eq!(
        out4.dropped,
        vec![(2, DropReason::StaleGopJump), (3, DropReason::StaleGopJump)]
    );
    assert_eq!(out4.ready_frames.len(), 1);
    assert_eq!(out4.ready_frames[0].sequence, 4);
    assert_eq!(reassembler.last_delivered_sequence(), Some(4));
}

#[test]
fn expired_incomplete_frame_drops_dependent_p_frames_and_requests_keyframe() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 150_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Frame 2 arrives incomplete at t=10_000; frame 3 arrives complete at t=26_000.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    reassembler.push_datagram(&p2[0], 10_000).unwrap();
    reassembler.push_datagram(&p3[0], 26_000).unwrap();

    // Before expiry: nothing dropped.
    let not_yet = reassembler.expire_stale(159_999);
    assert!(not_yet.dropped.is_empty());
    assert!(!not_yet.request_keyframe);
    assert!(!reassembler.is_awaiting_keyframe());

    // At expiry (10_000 + 150_000 = 160_000): frame 2 expires incomplete, frame 3 dropped as dependent.
    let expired = reassembler.expire_stale(160_000);
    assert!(expired.ready_frames.is_empty());
    assert_eq!(
        expired.dropped,
        vec![
            (2, DropReason::IncompleteFrame),
            (3, DropReason::AwaitingKeyframe),
        ]
    );
    assert!(expired.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
    assert_eq!(reassembler.last_delivered_sequence(), Some(1));

    // Subsequent P-frame is dropped without spamming keyframe requests.
    let p4 = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    let out4 = reassembler.push_datagram(&p4[0], 176_000).unwrap();
    assert_eq!(out4.dropped, vec![(4, DropReason::AwaitingKeyframe)]);
    assert!(!out4.request_keyframe);

    // Fresh IDR 5 recovers cleanly.
    let idr5 = fragment_encoded_packet(&make_idr(5, 300), 1_200).unwrap();
    let out5 = reassembler.push_datagram(&idr5[0], 192_000).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());
    assert!(!out5.request_keyframe);
    assert_eq!(out5.ready_frames.len(), 1);
    assert_eq!(out5.ready_frames[0].sequence, 5);
}

#[test]
fn inflight_capacity_eviction_drops_incomplete_and_dependent_p_frames() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 3,
        max_frame_age_us: 150_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Frame 2 incomplete, frames 3 and 4 complete (3 inflight frames total).
    let p2 = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    let p4 = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    let p5 = fragment_encoded_packet(&make_p_frame(5, 300), 1_200).unwrap();

    reassembler.push_datagram(&p2[0], 10_000).unwrap();
    reassembler.push_datagram(&p3[0], 20_000).unwrap();
    reassembler.push_datagram(&p4[0], 30_000).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());

    // Frame 5 overflows max_inflight_frames (3) -> evicts incomplete frame 2 and dependent P-frames.
    let out5 = reassembler.push_datagram(&p5[0], 40_000).unwrap();
    assert!(out5.ready_frames.is_empty());
    assert!(out5.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
    assert_eq!(
        out5.dropped,
        vec![
            (2, DropReason::IncompleteFrame),
            (3, DropReason::AwaitingKeyframe),
            (4, DropReason::AwaitingKeyframe),
            (5, DropReason::AwaitingKeyframe),
        ]
    );
}

#[test]
fn sequence_gap_before_completed_p_frame_transitions_to_awaiting_keyframe_on_expiry() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 100_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Frame 2 is completely lost on the wire; frame 3 arrives complete.
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    let out3 = reassembler.push_datagram(&p3[0], 20_000).unwrap();
    assert!(out3.ready_frames.is_empty());
    assert!(out3.dropped.is_empty());

    // Once frame 3 ages out waiting for missing frame 2, it is dropped and a keyframe is requested.
    let expired = reassembler.expire_stale(120_000);
    assert_eq!(expired.dropped, vec![(3, DropReason::AwaitingKeyframe)]);
    assert!(expired.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
}

#[test]
fn late_datagrams_at_or_before_last_delivered_are_ignored_as_duplicate_or_late() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());

    let idr5 = fragment_encoded_packet(&make_idr(5, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr5[0], 1_000).unwrap();
    assert_eq!(reassembler.last_delivered_sequence(), Some(5));

    let late_same = reassembler.push_datagram(&idr5[0], 2_000).unwrap();
    assert!(late_same.ready_frames.is_empty());
    assert!(!late_same.request_keyframe);
    assert_eq!(late_same.dropped, vec![(5, DropReason::DuplicateOrLate)]);

    let older = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    let late_older = reassembler.push_datagram(&older[0], 3_000).unwrap();
    assert!(late_older.ready_frames.is_empty());
    assert!(!late_older.request_keyframe);
    assert_eq!(late_older.dropped, vec![(4, DropReason::DuplicateOrLate)]);
}

#[test]
fn inconsistent_fragment_metadata_is_rejected() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    let idr = make_idr(10, 1_600);
    let frags = fragment_encoded_packet(&idr, 900).unwrap();
    assert_eq!(frags.len(), 2);

    reassembler.push_datagram(&frags[0], 1_000).unwrap();

    // Flip FLAG_KEYFRAME off on the second fragment of the same frame_seq.
    let mut tampered = frags[1].clone();
    tampered[13] = 0;
    assert!(matches!(
        reassembler.push_datagram(&tampered, 1_100),
        Err(ProtocolError::InconsistentFragmentMetadata { frame_seq: 10, .. })
    ));
}

#[test]
fn expired_incomplete_recovery_keyframe_reemits_keyframe_request() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 100_000,
        ..FrameReassemblerConfig::default()
    });

    // Trigger initial keyframe request via P-frame while awaiting keyframe.
    let p1 = fragment_encoded_packet(&make_p_frame(1, 200), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&p1[0], 1_000).unwrap();
    assert!(out1.request_keyframe);

    // Recovery IDR 2 loses its second fragment and expires.
    let idr2 = fragment_encoded_packet(&make_idr(2, 1_600), 900).unwrap();
    assert_eq!(idr2.len(), 2);
    let out2 = reassembler.push_datagram(&idr2[0], 10_000).unwrap();
    assert!(!out2.request_keyframe);

    let expired = reassembler.expire_stale(110_000);
    assert_eq!(expired.dropped, vec![(2, DropReason::IncompleteFrame)]);
    assert!(expired.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
}

#[test]
fn multi_fragment_p_frame_while_awaiting_keyframe_is_counted_once() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    assert!(reassembler.is_awaiting_keyframe());

    let p_frags = fragment_encoded_packet(&make_p_frame(1, 3_000), 800).unwrap();
    assert_eq!(p_frags.len(), 4);

    // Fragment 0 triggers AwaitingKeyframe and requests a keyframe once.
    let out0 = reassembler.push_datagram(&p_frags[0], 1_000).unwrap();
    assert!(out0.ready_frames.is_empty());
    assert_eq!(out0.dropped, vec![(1, DropReason::AwaitingKeyframe)]);
    assert!(out0.request_keyframe);

    // Remaining fragments of the same P-frame must be classified as DuplicateOrLate
    // so the frame is counted as dropped only once, not once per fragment.
    for (idx, frag) in p_frags.iter().enumerate().skip(1) {
        let out = reassembler
            .push_datagram(frag, 1_000 + (idx as u64) * 100)
            .unwrap();
        assert!(out.ready_frames.is_empty());
        assert_eq!(out.dropped, vec![(1, DropReason::DuplicateOrLate)]);
        assert!(!out.request_keyframe);
    }

    // A later keyframe with higher sequence number is still accepted cleanly.
    let idr = make_idr(2, 600);
    let idr_frags = fragment_encoded_packet(&idr, 1_200).unwrap();
    let out_idr = reassembler.push_datagram(&idr_frags[0], 17_000).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());
    assert!(out_idr.dropped.is_empty());
    assert!(!out_idr.request_keyframe);
    assert_eq!(out_idr.ready_frames.len(), 1);
    assert_eq!(out_idr.ready_frames[0].sequence, 2);
    assert_eq!(out_idr.ready_frames[0].payload, idr.payload);
}

#[test]
fn default_config_uses_wifi_jitter_tolerant_bounds() {
    let cfg = FrameReassemblerConfig::default();
    assert_eq!(cfg.max_inflight_frames, 16);
    assert_eq!(cfg.max_frame_age_us, 250_000);
}

#[test]
fn low_latency_config_sets_tight_interactive_bounds() {
    let cfg = FrameReassemblerConfig::low_latency();
    assert_eq!(cfg.max_inflight_frames, 8);
    assert_eq!(cfg.max_frame_age_us, 60_000);
}

#[test]
fn has_inflight_and_next_expiry_delay_track_earliest_pending_frame() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    assert!(!reassembler.has_inflight());
    assert_eq!(reassembler.next_expiry_delay_us(0), None);

    // Complete single-fragment IDR delivers immediately, leaving nothing in flight.
    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 5_000).unwrap();
    assert!(!reassembler.has_inflight());
    assert_eq!(reassembler.next_expiry_delay_us(5_000), None);

    // Incomplete frame 2 arrives at t=10_000 (expires at 70_000), followed by frame 3 at t=25_000.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    reassembler.push_datagram(&p2[0], 10_000).unwrap();
    assert!(reassembler.has_inflight());
    assert_eq!(reassembler.next_expiry_delay_us(10_000), Some(60_000));
    assert_eq!(reassembler.next_expiry_delay_us(25_000), Some(45_000));

    reassembler.push_datagram(&p3[0], 25_000).unwrap();
    assert!(reassembler.has_inflight());
    // Earliest frame is still frame 2 (expires at 70_000).
    assert_eq!(reassembler.next_expiry_delay_us(50_000), Some(20_000));
    assert_eq!(reassembler.next_expiry_delay_us(70_000), Some(0));
    assert_eq!(reassembler.next_expiry_delay_us(95_000), Some(0));

    // Expiring stale frames empties the in-flight map.
    let expired = reassembler.expire_stale(70_000);
    assert!(expired.request_keyframe);
    assert!(!reassembler.has_inflight());
    assert_eq!(reassembler.next_expiry_delay_us(70_000), None);
}

#[test]
fn awaiting_keyframe_retries_keyframe_request_after_cooldown_if_recovery_idr_is_lost() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());

    // Initial P-frame while awaiting keyframe triggers first KeyframeRequest at t=10_000.
    let p1 = fragment_encoded_packet(&make_p_frame(1, 300), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&p1[0], 10_000).unwrap();
    assert!(out1.request_keyframe);
    assert_eq!(out1.dropped, vec![(1, DropReason::AwaitingKeyframe)]);

    // Within 100ms initial cooldown (t=90_000), subsequent P-frames do not spam KeyframeRequest.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 300), 1_200).unwrap();
    let out2 = reassembler.push_datagram(&p2[0], 90_000).unwrap();
    assert!(!out2.request_keyframe);

    // Once 100ms initial cooldown elapses without an IDR (t=110_000), KeyframeRequest retries automatically.
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    let out3 = reassembler.push_datagram(&p3[0], 110_000).unwrap();
    assert!(out3.request_keyframe);
    assert_eq!(out3.dropped, vec![(3, DropReason::AwaitingKeyframe)]);
}

#[test]
fn fec_recovers_single_lost_middle_or_last_shorter_fragment_on_three_fragment_frame() {
    let max_dgram = 600;
    // Choose payload size so fragment 2 is strictly shorter than fragments 0 and 1.
    // max_chunk_bytes = 600 - 48 - 2 = 550 -> 550 + 550 + 137 = 1237 bytes (3 fragments + 1 parity).
    let idr = make_idr(1, 1_237);
    let idr_dgrams = fragment_encoded_packet_with_fec(&idr, max_dgram).unwrap();
    assert_eq!(idr_dgrams.len(), 4);

    // Case 1: middle fragment (idx 1) is lost on the wire.
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    let out0 = reassembler.push_datagram(&idr_dgrams[0], 1_000).unwrap();
    assert!(out0.ready_frames.is_empty());
    let out2 = reassembler.push_datagram(&idr_dgrams[2], 1_100).unwrap();
    assert!(out2.ready_frames.is_empty());
    let out_parity = reassembler.push_datagram(&idr_dgrams[3], 1_200).unwrap();
    assert!(out_parity.dropped.is_empty());
    assert!(!out_parity.request_keyframe);
    assert_eq!(out_parity.ready_frames.len(), 1);
    assert_eq!(out_parity.ready_frames[0].sequence, 1);
    assert!(out_parity.ready_frames[0].is_keyframe);
    assert!(out_parity.ready_frames[0].has_param_sets);
    assert_eq!(out_parity.ready_frames[0].payload, idr.payload);

    // Case 2: last shorter fragment (idx 2) is lost on the wire on a subsequent P-frame.
    let p2 = make_p_frame(2, 1_237);
    let p2_dgrams = fragment_encoded_packet_with_fec(&p2, max_dgram).unwrap();
    assert_eq!(p2_dgrams.len(), 4);

    assert!(reassembler
        .push_datagram(&p2_dgrams[0], 17_000)
        .unwrap()
        .ready_frames
        .is_empty());
    // Also test out-of-order arrival where parity arrives before fragment 1.
    assert!(reassembler
        .push_datagram(&p2_dgrams[3], 17_100)
        .unwrap()
        .ready_frames
        .is_empty());
    let out_p2 = reassembler.push_datagram(&p2_dgrams[1], 17_200).unwrap();
    assert!(out_p2.dropped.is_empty());
    assert!(!out_p2.request_keyframe);
    assert_eq!(out_p2.ready_frames.len(), 1);
    assert_eq!(out_p2.ready_frames[0].sequence, 2);
    assert_eq!(out_p2.ready_frames[0].payload, p2.payload);
}

#[test]
fn fec_recovers_two_consecutive_lost_fragments_on_ten_fragment_frame() {
    let max_dgram = 600;
    // max_chunk_bytes = 550 -> 9 * 550 + 213 = 5163 bytes (10 data fragments + 2 parity datagrams).
    let idr = make_idr(10, 5_163);
    let dgrams = fragment_encoded_packet_with_fec(&idr, max_dgram).unwrap();
    assert_eq!(dgrams.len(), 12);

    // Case 1: drop consecutive middle fragments 4 (even) and 5 (odd).
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    let mut recovered_frame = None;
    for (idx, dgram) in dgrams.iter().enumerate() {
        if idx == 4 || idx == 5 {
            continue;
        }
        let out = reassembler
            .push_datagram(dgram, 10_000 + (idx as u64) * 50)
            .unwrap();
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        if let Some(frame) = out.ready_frames.into_iter().next() {
            recovered_frame = Some(frame);
        }
    }
    let frame = recovered_frame.expect("even + odd parity must recover fragments 4 and 5");
    assert_eq!(frame.sequence, 10);
    assert!(frame.is_keyframe);
    assert_eq!(frame.payload, idr.payload);

    // Case 2: drop consecutive tail fragments 8 (even) and 9 (shorter odd last fragment).
    let p11 = make_p_frame(11, 5_163);
    let p11_dgrams = fragment_encoded_packet_with_fec(&p11, max_dgram).unwrap();
    assert_eq!(p11_dgrams.len(), 12);

    let mut recovered_p11 = None;
    for (idx, dgram) in p11_dgrams.iter().enumerate() {
        if idx == 8 || idx == 9 {
            continue;
        }
        let out = reassembler
            .push_datagram(dgram, 26_000 + (idx as u64) * 50)
            .unwrap();
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        if let Some(frame) = out.ready_frames.into_iter().next() {
            recovered_p11 = Some(frame);
        }
    }
    let frame11 = recovered_p11.expect("even + odd parity must recover tail fragments 8 and 9");
    assert_eq!(frame11.sequence, 11);
    assert_eq!(frame11.payload, p11.payload);
}

#[test]
fn fec_lossless_delivery_ignores_trailing_parity_without_reporting_drops() {
    let max_dgram = 600;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());

    // Parity packet for a P-frame while awaiting keyframe is silently ignored (no drops).
    let early_p = make_p_frame(1, 1_300);
    let early_p_dgrams = fragment_encoded_packet_with_fec(&early_p, max_dgram).unwrap();
    let out_early_parity = reassembler
        .push_datagram(early_p_dgrams.last().unwrap(), 500)
        .unwrap();
    assert!(out_early_parity.ready_frames.is_empty());
    assert!(out_early_parity.dropped.is_empty());
    assert!(!out_early_parity.request_keyframe);

    // Lossless 10-fragment IDR delivers on the 10th data fragment; both trailing parity packets
    // must be ignored silently with zero reported drops.
    let idr = make_idr(2, 5_163);
    let dgrams = fragment_encoded_packet_with_fec(&idr, max_dgram).unwrap();
    assert_eq!(dgrams.len(), 12);

    for (idx, dgram) in dgrams[..10].iter().enumerate() {
        let out = reassembler
            .push_datagram(dgram, 1_000 + (idx as u64) * 50)
            .unwrap();
        assert!(out.dropped.is_empty());
        if idx < 9 {
            assert!(out.ready_frames.is_empty());
        } else {
            assert_eq!(out.ready_frames.len(), 1);
            assert_eq!(out.ready_frames[0].payload, idr.payload);
        }
    }

    for (p_idx, parity) in dgrams[10..].iter().enumerate() {
        let out = reassembler
            .push_datagram(parity, 2_000 + (p_idx as u64) * 50)
            .unwrap();
        assert!(out.ready_frames.is_empty());
        assert!(
            out.dropped.is_empty(),
            "trailing unused parity packet must not report drops, got {:?}",
            out.dropped
        );
        assert!(!out.request_keyframe);
    }
}

#[test]
fn fec_unrecoverable_two_even_fragment_loss_expires_and_requests_keyframe() {
    let max_dgram = 600;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = make_idr(1, 300);
    let idr1_dgrams = fragment_encoded_packet_with_fec(&idr1, max_dgram).unwrap();
    assert_eq!(
        reassembler
            .push_datagram(&idr1_dgrams[0], 1_000)
            .unwrap()
            .ready_frames
            .len(),
        1
    );

    // 10-fragment P-frame loses TWO even fragments (idx 2 and idx 4) -> unrecoverable.
    let p2 = make_p_frame(2, 5_163);
    let p2_dgrams = fragment_encoded_packet_with_fec(&p2, max_dgram).unwrap();
    assert_eq!(p2_dgrams.len(), 12);

    for (idx, dgram) in p2_dgrams.iter().enumerate() {
        if idx == 2 || idx == 4 {
            continue;
        }
        let out = reassembler
            .push_datagram(dgram, 10_000 + (idx as u64) * 50)
            .unwrap();
        assert!(out.ready_frames.is_empty());
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
    }

    let expired = reassembler.expire_stale(70_000);
    assert!(expired.ready_frames.is_empty());
    assert_eq!(expired.dropped, vec![(2, DropReason::IncompleteFrame)]);
    assert!(expired.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());
}

#[test]
fn fec_parity_completing_fresh_idr_triggers_stale_gop_jump_without_keyframe_request() {
    let max_dgram = 600;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = make_idr(1, 300);
    reassembler
        .push_datagram(
            &fragment_encoded_packet_with_fec(&idr1, max_dgram).unwrap()[0],
            1_000,
        )
        .unwrap();

    // Incomplete P-frame 2 arrives at t=10_000 (would expire at t=70_000).
    let p2 = make_p_frame(2, 1_300);
    let p2_dgrams = fragment_encoded_packet_with_fec(&p2, max_dgram).unwrap();
    reassembler.push_datagram(&p2_dgrams[0], 10_000).unwrap();

    // Fresh 3-fragment IDR 3 arrives partially at t=65_000 (missing fragment 1).
    let idr3 = make_idr(3, 1_237);
    let idr3_dgrams = fragment_encoded_packet_with_fec(&idr3, max_dgram).unwrap();
    assert_eq!(idr3_dgrams.len(), 4);
    reassembler.push_datagram(&idr3_dgrams[0], 65_000).unwrap();
    reassembler.push_datagram(&idr3_dgrams[2], 66_000).unwrap();

    // At t=75_000, frame 2 is past max_frame_age_us, but parity packet immediately completes IDR 3
    // (still fresh: 75_000 - 65_000 = 10_000 < 60_000) -> StaleGopJump without KeyframeRequest!
    let out = reassembler.push_datagram(&idr3_dgrams[3], 75_000).unwrap();
    assert!(!reassembler.is_awaiting_keyframe());
    assert!(!out.request_keyframe);
    assert_eq!(out.dropped, vec![(2, DropReason::StaleGopJump)]);
    assert_eq!(out.ready_frames.len(), 1);
    assert_eq!(out.ready_frames[0].sequence, 3);
    assert_eq!(out.ready_frames[0].payload, idr3.payload);
}

#[test]
fn block_fec_recovers_multiple_consecutive_losses_across_blocks_on_large_keyframe() {
    let max_dgram = 600;
    // max_chunk_bytes = 550 -> 50 data fragments = 3 full blocks of 16 + 1 trailing block of 2 (8 parity).
    let idr = make_idr(1, 49 * 550 + 211);
    let dgrams = fragment_encoded_packet_with_fec(&idr, max_dgram).unwrap();
    assert_eq!(dgrams.len(), 50 + 8);

    // Drop 2 consecutive fragments in block 0 (3, 4), 2 consecutive in block 1 (20, 21),
    // 2 consecutive in block 2 (38, 39), and the shorter final fragment (49) in block 3 = 7 drops total!
    let drop_data_indices = [3u16, 4, 20, 21, 38, 39, 49];
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut now_us = 1_000u64;
    let mut delivered = None;

    for dgram in &dgrams {
        let (hdr, _) = quickmote_protocol::parse_video_datagram(dgram).unwrap();
        if !hdr.is_fec_parity() && drop_data_indices.contains(&hdr.frag_idx) {
            continue;
        }
        let out = reassembler.push_datagram(dgram, now_us).unwrap();
        now_us += 200;
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        if let Some(frame) = out.ready_frames.into_iter().next() {
            delivered = Some(frame);
        }
    }

    let frame = delivered.expect("block FEC must recover all 7 lost fragments across 4 blocks");
    assert_eq!(frame.sequence, 1);
    assert!(frame.is_keyframe);
    assert_eq!(frame.payload, idr.payload);
}

#[test]
fn active_large_keyframe_does_not_expire_while_fragments_arrive_steadily_but_expires_on_stall() {
    let max_dgram = 600;
    // 40 data fragments (> 16 -> large frame).
    let idr = make_idr(1, 39 * 550 + 100);
    let dgrams = fragment_encoded_packet(&idr, max_dgram).unwrap();
    assert_eq!(dgrams.len(), 40);

    // 60ms base age, fragments arrive every 2.5ms -> total arrival span = 97.5ms (> 60ms, < 250ms).
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut delivered = None;
    for (idx, dgram) in dgrams.iter().enumerate() {
        let ts = 1_000 + (idx as u64) * 2_500;
        let out = reassembler.push_datagram(dgram, ts).unwrap();
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        if let Some(frame) = out.ready_frames.into_iter().next() {
            delivered = Some(frame);
        }
    }
    let frame = delivered.expect("actively streaming large IDR must complete across 97.5ms");
    assert_eq!(frame.payload, idr.payload);

    // If a large frame stalls (no new fragments for max_frame_age_us), it still expires promptly.
    let idr2 = make_idr(2, 39 * 550 + 100);
    let dgrams2 = fragment_encoded_packet(&idr2, max_dgram).unwrap();
    reassembler.push_datagram(&dgrams2[0], 200_000).unwrap();
    reassembler.push_datagram(&dgrams2[1], 210_000).unwrap();
    assert_eq!(reassembler.next_expiry_delay_us(220_000), Some(50_000));
    let expired = reassembler.expire_stale(270_000);
    assert_eq!(expired.dropped, vec![(2, DropReason::IncompleteFrame)]);
    assert!(expired.request_keyframe);
}

#[test]
fn adaptive_reassembly_config_scales_deadlines_across_lan_wifi_wan_and_derp() {
    // LAN (< 10 ms RTT, direct): tight 25-40 ms deadline and strict in-flight bound.
    for rtt_ms in [0.0, 0.5, 2.0, 5.0, 9.9] {
        let cfg = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, false);
        assert!(
            (25_000..=40_000).contains(&cfg.max_frame_age_us),
            "LAN rtt={rtt_ms}ms produced unexpected deadline {}us",
            cfg.max_frame_age_us
        );
        assert_eq!(cfg.max_inflight_frames, 6);
    }

    // Wi-Fi (10-35 ms RTT, direct): 60-90 ms deadline.
    for rtt_ms in [10.0, 15.0, 22.5, 34.9] {
        let cfg = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, false);
        assert!(
            (60_000..=90_000).contains(&cfg.max_frame_age_us),
            "Wi-Fi rtt={rtt_ms}ms produced unexpected deadline {}us",
            cfg.max_frame_age_us
        );
        assert_eq!(cfg.max_inflight_frames, 8);
    }

    // WAN (>= 35 ms RTT, direct): bounded 120-200 ms deadline.
    for rtt_ms in [35.0, 50.0, 80.0, 120.0, 400.0] {
        let cfg = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, false);
        assert!(
            (120_000..=200_000).contains(&cfg.max_frame_age_us),
            "WAN rtt={rtt_ms}ms produced unexpected deadline {}us",
            cfg.max_frame_age_us
        );
        assert_eq!(cfg.max_inflight_frames, 10);
    }

    // DERP relay (is_relayed = true): always bounded 120-200 ms regardless of low RTT.
    for rtt_ms in [2.0, 15.0, 40.0, 90.0, 300.0] {
        let relayed = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, true);
        let direct = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, false);
        assert!(
            (120_000..=200_000).contains(&relayed.max_frame_age_us),
            "DERP rtt={rtt_ms}ms produced unexpected deadline {}us",
            relayed.max_frame_age_us
        );
        assert!(
            relayed.max_frame_age_us >= direct.max_frame_age_us,
            "DERP deadline ({}) must be >= direct deadline ({}) at rtt={rtt_ms}ms",
            relayed.max_frame_age_us,
            direct.max_frame_age_us
        );
        assert_eq!(relayed.max_inflight_frames, 10);
    }
}

#[test]
fn adaptive_reassembly_config_is_monotonic_and_handles_edge_rtts() {
    let samples = [
        0.0, 1.0, 5.0, 9.9, 10.0, 20.0, 34.9, 35.0, 60.0, 150.0, 500.0,
    ];
    for is_relayed in [false, true] {
        let mut prev_age = 0u64;
        for &rtt_ms in &samples {
            let cfg = FrameReassemblerConfig::adaptive_for_rtt_ms(rtt_ms, is_relayed);
            assert!(
                cfg.max_frame_age_us >= prev_age,
                "expected monotonic deadlines for is_relayed={is_relayed} at rtt={rtt_ms}ms"
            );
            prev_age = cfg.max_frame_age_us;
        }
    }

    // Edge inputs: NaN, negative, and +inf must never panic or escape bounds.
    let nan_direct = FrameReassemblerConfig::adaptive_for_rtt_ms(f64::NAN, false);
    assert_eq!(nan_direct.max_frame_age_us, 25_000);
    let neg_direct = FrameReassemblerConfig::adaptive_for_rtt_ms(-12.5, false);
    assert_eq!(neg_direct.max_frame_age_us, 25_000);
    let inf_direct = FrameReassemblerConfig::adaptive_for_rtt_ms(f64::INFINITY, false);
    assert_eq!(inf_direct.max_frame_age_us, 200_000);
    let inf_relayed = FrameReassemblerConfig::adaptive_for_rtt_ms(f64::INFINITY, true);
    assert_eq!(inf_relayed.max_frame_age_us, 200_000);
}

#[test]
fn adaptive_lan_config_strictly_evicts_stale_incomplete_frame() {
    let cfg = FrameReassemblerConfig::adaptive_for_rtt_ms(2.0, false);
    assert_eq!(cfg.max_frame_age_us, 28_000);

    let mut reassembler = FrameReassembler::new(cfg);
    let idr = make_idr(1, 2000);
    let dgrams = fragment_encoded_packet(&idr, 600).unwrap();
    assert!(dgrams.len() >= 3);

    // Deliver only the first fragment at t = 1_000 us.
    reassembler.push_datagram(&dgrams[0], 1_000).unwrap();
    // Not expired at t = 28_999 us.
    assert!(reassembler.expire_stale(28_999).dropped.is_empty());
    // Strictly expired at t = 29_000 us (1_000 + 28_000).
    let expired = reassembler.expire_stale(29_000);
    assert_eq!(expired.dropped, vec![(1, DropReason::IncompleteFrame)]);
    assert!(expired.request_keyframe);
}

#[test]
fn dependency_drops_counts_awaiting_keyframe_and_stale_gop_jump_only() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    assert_eq!(reassembler.dependency_drops(), 0);

    // P-frame while awaiting keyframe -> AwaitingKeyframe (+1).
    let p1 = fragment_encoded_packet(&make_p_frame(1, 300), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&p1[0], 1_000).unwrap();
    assert_eq!(out1.dropped, vec![(1, DropReason::AwaitingKeyframe)]);
    assert_eq!(reassembler.dependency_drops(), 1);

    // Duplicate/late datagram does NOT increment dependency_drops.
    let out_dup = reassembler.push_datagram(&p1[0], 2_000).unwrap();
    assert_eq!(out_dup.dropped, vec![(1, DropReason::DuplicateOrLate)]);
    assert_eq!(reassembler.dependency_drops(), 1);

    // Deliver IDR 2, then partial P-frame 3 and queued P-frame 4.
    let idr2 = fragment_encoded_packet(&make_idr(2, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr2[0], 10_000).unwrap();

    let p3 = fragment_encoded_packet(&make_p_frame(3, 1_600), 900).unwrap();
    let p4 = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    reassembler.push_datagram(&p3[0], 26_000).unwrap();
    reassembler.push_datagram(&p4[0], 42_000).unwrap();

    // Newer complete IDR 5 jumps over 3 and 4 -> 2x StaleGopJump (+2 -> total 3).
    let idr5 = fragment_encoded_packet(&make_idr(5, 300), 1_200).unwrap();
    let out5 = reassembler.push_datagram(&idr5[0], 58_000).unwrap();
    assert_eq!(
        out5.dropped,
        vec![(3, DropReason::StaleGopJump), (4, DropReason::StaleGopJump)]
    );
    assert_eq!(reassembler.dependency_drops(), 3);

    // Expiring an incomplete P-frame 6 alone -> IncompleteFrame (does NOT increment dependency_drops).
    let p6 = fragment_encoded_packet(&make_p_frame(6, 1_600), 900).unwrap();
    reassembler.push_datagram(&p6[0], 70_000).unwrap();
    let expired = reassembler.expire_stale(320_000);
    assert_eq!(expired.dropped, vec![(6, DropReason::IncompleteFrame)]);
    assert_eq!(reassembler.dependency_drops(), 3);
}

#[test]
fn keyframe_storm_guard_backs_off_cooldown_and_resets_on_clean_recovery() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        keyframe_request_cooldown_us: 100_000,
    });
    assert!(!reassembler.is_in_recovery_storm());

    // Request #1 at t = 10_000 (immediate).
    let p1 = fragment_encoded_packet(&make_p_frame(1, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p1[0], 10_000)
            .unwrap()
            .request_keyframe
    );
    assert!(!reassembler.is_in_recovery_storm());

    // Request #2: fast initial cooldown (100 ms -> t = 110_000).
    let p2 = fragment_encoded_packet(&make_p_frame(2, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p2[0], 109_999)
            .unwrap()
            .request_keyframe
    );
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p3[0], 110_000)
            .unwrap()
            .request_keyframe
    );
    assert!(!reassembler.is_in_recovery_storm());

    // Request #3: fast initial cooldown (100 ms -> t = 210_000), enters recovery storm.
    let p4 = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p4[0], 209_999)
            .unwrap()
            .request_keyframe
    );
    let p5 = fragment_encoded_packet(&make_p_frame(5, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p5[0], 210_000)
            .unwrap()
            .request_keyframe
    );
    assert!(reassembler.is_in_recovery_storm());

    // Request #4: storm backoff 2x (200 ms -> t = 410_000).
    let p6 = fragment_encoded_packet(&make_p_frame(6, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p6[0], 310_000)
            .unwrap()
            .request_keyframe
    );
    let p7 = fragment_encoded_packet(&make_p_frame(7, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p7[0], 409_999)
            .unwrap()
            .request_keyframe
    );
    let p8 = fragment_encoded_packet(&make_p_frame(8, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p8[0], 410_000)
            .unwrap()
            .request_keyframe
    );
    assert!(reassembler.is_in_recovery_storm());

    // Request #5: storm backoff 4x (400 ms -> t = 810_000).
    let p9 = fragment_encoded_packet(&make_p_frame(9, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p9[0], 809_999)
            .unwrap()
            .request_keyframe
    );
    let p10 = fragment_encoded_packet(&make_p_frame(10, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p10[0], 810_000)
            .unwrap()
            .request_keyframe
    );
    assert!(reassembler.is_in_recovery_storm());

    // Clean IDR recovery resets storm state and restores fast initial recovery cooldown.
    let idr11 = fragment_encoded_packet(&make_idr(11, 300), 1_200).unwrap();
    let out_idr = reassembler.push_datagram(&idr11[0], 820_000).unwrap();
    assert_eq!(out_idr.ready_frames.len(), 1);
    assert!(!reassembler.is_in_recovery_storm());

    // Subsequent loss after clean delivery starts back at 1x cooldown (not 4x).
    let p12 = fragment_encoded_packet(&make_p_frame(12, 1_600), 900).unwrap();
    reassembler.push_datagram(&p12[0], 830_000).unwrap();
    let expired = reassembler.expire_stale(890_000);
    assert!(expired.request_keyframe);
    assert!(!reassembler.is_in_recovery_storm());

    let p13 = fragment_encoded_packet(&make_p_frame(13, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p13[0], 990_000)
            .unwrap()
            .request_keyframe
    );
    assert!(!reassembler.is_in_recovery_storm());
}

#[test]
fn keyframe_storm_backoff_caps_at_500ms() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        keyframe_request_cooldown_us: 200_000,
    });

    // Trigger 4 requests to reach the 4x tier (4 * 200ms = 800ms -> capped at 500ms).
    let p1 = fragment_encoded_packet(&make_p_frame(1, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p1[0], 0)
            .unwrap()
            .request_keyframe
    );
    let p2 = fragment_encoded_packet(&make_p_frame(2, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p2[0], 200_000)
            .unwrap()
            .request_keyframe
    );
    let p3 = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p3[0], 400_000)
            .unwrap()
            .request_keyframe
    );
    assert!(reassembler.is_in_recovery_storm());

    // 2x tier: 400 ms -> t = 800_000.
    let p4 = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p4[0], 800_000)
            .unwrap()
            .request_keyframe
    );

    // 4x tier capped at 500 ms -> rejected at 1_299_999, accepted at 1_300_000.
    let p5 = fragment_encoded_packet(&make_p_frame(5, 300), 1_200).unwrap();
    assert!(
        !reassembler
            .push_datagram(&p5[0], 1_299_999)
            .unwrap()
            .request_keyframe
    );
    let p6 = fragment_encoded_packet(&make_p_frame(6, 300), 1_200).unwrap();
    assert!(
        reassembler
            .push_datagram(&p6[0], 1_300_000)
            .unwrap()
            .request_keyframe
    );
}

#[test]
fn collect_nacks_emits_exact_missing_fragments_once_and_retransmission_completes_without_drops() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        ..FrameReassemblerConfig::default()
    });

    // Establish sync with IDR 1.
    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&idr1[0], 1_000).unwrap();
    assert_eq!(out1.ready_frames.len(), 1);
    assert_eq!(reassembler.dependency_drops(), 0);

    // P-frame 2 has 6 fragments; drop fragments 1 and 4.
    let p2 = make_p_frame(2, 5 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 6);
    for idx in [0usize, 2, 3, 5] {
        let out = reassembler
            .push_datagram(&p2_frags[idx], 10_000 + (idx as u64) * 100)
            .unwrap();
        assert!(out.ready_frames.is_empty());
        assert!(out.dropped.is_empty());
    }

    let min_gap_age_us = 8_000;
    // Frag 1 became missing at 10_200 (due at 18_200); frag 4 became missing at 10_500 (due at 18_500).
    // Before either gap reaches min_gap_age_us (at 18_199 us): no NACK emitted.
    assert!(reassembler.collect_nacks(18_199, min_gap_age_us).is_empty());

    // Once both gaps have persisted for >= min_gap_age_us (at 18_500 us): exact missing indices [1, 4] are emitted.
    let nacks = reassembler.collect_nacks(18_500, min_gap_age_us);
    assert_eq!(
        nacks,
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1, 4],
        }]
    );

    // Subsequent collect_nacks calls do not re-emit for the same frame within retry window.
    assert!(reassembler.collect_nacks(25_000, min_gap_age_us).is_empty());

    // Deliver retransmitted fragments 1 and 4 before expiry -> frame completes cleanly with 0 drops.
    let out_r1 = reassembler.push_datagram(&p2_frags[1], 22_000).unwrap();
    assert!(out_r1.ready_frames.is_empty());
    assert!(out_r1.dropped.is_empty());

    let out_r4 = reassembler.push_datagram(&p2_frags[4], 22_500).unwrap();
    assert!(out_r4.dropped.is_empty());
    assert!(!out_r4.request_keyframe);
    assert_eq!(out_r4.ready_frames.len(), 1);
    assert_eq!(out_r4.ready_frames[0].sequence, 2);
    assert_eq!(out_r4.ready_frames[0].payload, p2.payload);
    assert_eq!(reassembler.dependency_drops(), 0);
    assert_eq!(reassembler.last_delivered_sequence(), Some(2));
}

#[test]
fn collect_nacks_triggers_early_when_newer_frame_is_inflight_with_jitter_safe_floor() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Incomplete P-frame 2 arrives at t = 10_000 (missing fragment 1).
    let p2_frags = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    assert_eq!(p2_frags.len(), 2);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();

    // Newer complete P-frame 3 arrives at t = 12_000 -> highest_inflight_seq (3) > 2.
    let p3_frags = fragment_encoded_packet(&make_p_frame(3, 300), 1_200).unwrap();
    reassembler.push_datagram(&p3_frags[0], 12_000).unwrap();

    // With min_gap_age_us = 14_000 (28 ms RTT), halving is floored at 12_000 us so 10 ms jitter
    // does not trigger premature trailing NACKs, while still firing 2 ms earlier than 14_000 us.
    assert!(reassembler.collect_nacks(21_999, 14_000).is_empty());
    assert_eq!(
        reassembler.collect_nacks(22_000, 14_000),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // Complete frame 2 (flushing queued frame 3) and test a larger explicit min_gap_age_us = 30_000
    // where min_gap_age_us / 2 (15_000) exceeds the 12_000 us floor and triggers at half gap age.
    let out2 = reassembler.push_datagram(&p2_frags[1], 23_000).unwrap();
    assert_eq!(out2.ready_frames.len(), 2);

    let p4_frags = fragment_encoded_packet(&make_p_frame(4, 1_600), 900).unwrap();
    let p5_frags = fragment_encoded_packet(&make_p_frame(5, 300), 1_200).unwrap();
    reassembler.push_datagram(&p4_frags[0], 30_000).unwrap();
    reassembler.push_datagram(&p5_frags[0], 32_000).unwrap();

    assert!(reassembler.collect_nacks(44_999, 30_000).is_empty());
    assert_eq!(
        reassembler.collect_nacks(45_000, 30_000),
        vec![NackRequest {
            frame_seq: 4,
            missing_fragments: vec![1],
        }]
    );

    // Small explicit min_gap_age_us (e.g. 4_000) is never inflated above min_gap_age_us.
    let out4 = reassembler.push_datagram(&p4_frags[1], 46_000).unwrap();
    assert_eq!(out4.ready_frames.len(), 2);

    let p6_frags = fragment_encoded_packet(&make_p_frame(6, 1_600), 900).unwrap();
    let p7_frags = fragment_encoded_packet(&make_p_frame(7, 300), 1_200).unwrap();
    reassembler.push_datagram(&p6_frags[0], 50_000).unwrap();
    reassembler.push_datagram(&p7_frags[0], 51_000).unwrap();

    assert!(reassembler.collect_nacks(53_999, 4_000).is_empty());
    assert_eq!(
        reassembler.collect_nacks(54_000, 4_000),
        vec![NackRequest {
            frame_seq: 6,
            missing_fragments: vec![1],
        }]
    );
}

#[test]
fn collect_nacks_skips_frames_missing_more_than_32_fragments() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());

    // 40-fragment IDR where only fragment 0 arrives (39 missing > 32).
    let idr = make_idr(1, 39 * 550 + 100);
    let frags = fragment_encoded_packet(&idr, 600).unwrap();
    assert_eq!(frags.len(), 40);

    reassembler.push_datagram(&frags[0], 1_000).unwrap();
    assert!(
        reassembler.collect_nacks(20_000, 5_000).is_empty(),
        "frame missing 39 fragments (> 32) must not emit NACK"
    );

    // Once 7 more fragments arrive (32 missing <= 32), trailing fragments are still suppressed
    // while idle_us < min_gap_age_us (25_000 - 21_000 = 4_000 < 5_000), then NACK is emitted once
    // idle_us reaches min_gap_age_us (26_000 - 21_000 = 5_000).
    for frag in &frags[1..8] {
        reassembler.push_datagram(frag, 21_000).unwrap();
    }
    assert!(
        reassembler.collect_nacks(25_000, 5_000).is_empty(),
        "trailing fragments must not trigger NACK while frame is actively receiving"
    );
    let nacks = reassembler.collect_nacks(26_000, 5_000);
    assert_eq!(nacks.len(), 1);
    assert_eq!(nacks[0].frame_seq, 1);
    assert_eq!(nacks[0].missing_fragments.len(), 32);
    assert_eq!(
        nacks[0].missing_fragments,
        (8u16..40u16).collect::<Vec<_>>()
    );
}

#[test]
fn fec_recovered_frames_counts_once_per_completed_fec_recovered_frame() {
    let max_dgram = 600;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::default());
    assert_eq!(reassembler.fec_recovered_frames(), 0);

    // Frame 1: lossless delivery -> counter stays 0.
    let idr1 = make_idr(1, 1_237);
    let idr1_dgrams = fragment_encoded_packet_with_fec(&idr1, max_dgram).unwrap();
    assert_eq!(idr1_dgrams.len(), 4);
    for (idx, dgram) in idr1_dgrams.iter().enumerate() {
        reassembler
            .push_datagram(dgram, 1_000 + (idx as u64) * 50)
            .unwrap();
    }
    assert_eq!(reassembler.fec_recovered_frames(), 0);

    // Frame 2: single lost fragment recovered by XOR FEC -> counter increments to 1.
    let p2 = make_p_frame(2, 1_237);
    let p2_dgrams = fragment_encoded_packet_with_fec(&p2, max_dgram).unwrap();
    reassembler.push_datagram(&p2_dgrams[0], 17_000).unwrap();
    reassembler.push_datagram(&p2_dgrams[2], 17_100).unwrap();
    let out2 = reassembler.push_datagram(&p2_dgrams[3], 17_200).unwrap();
    assert_eq!(out2.ready_frames.len(), 1);
    assert_eq!(out2.ready_frames[0].payload, p2.payload);
    assert_eq!(reassembler.fec_recovered_frames(), 1);

    // Frame 3: large frame with multiple lost fragments across multiple FEC blocks -> counts once (+1 -> 2).
    let p3 = make_p_frame(3, 35 * 550 + 100);
    let p3_dgrams = fragment_encoded_packet_with_fec(&p3, max_dgram).unwrap();
    let drop_indices = [2u16, 3, 20, 21];
    let mut delivered_p3 = false;
    for (i, dgram) in p3_dgrams.iter().enumerate() {
        let (hdr, _) = quickmote_protocol::parse_video_datagram(dgram).unwrap();
        if !hdr.is_fec_parity() && drop_indices.contains(&hdr.frag_idx) {
            continue;
        }
        let out = reassembler
            .push_datagram(dgram, 33_000 + (i as u64) * 50)
            .unwrap();
        if !out.ready_frames.is_empty() {
            delivered_p3 = true;
        }
    }
    assert!(delivered_p3);
    assert_eq!(reassembler.fec_recovered_frames(), 2);
}

#[test]
fn large_frame_arriving_smoothly_over_15ms_emits_zero_nacks_and_nacks_trailing_only_on_idle() {
    let max_dgram = 600;
    // 80 data fragments (max_chunk_bytes = 550 -> 79 * 550 + 200).
    let idr = make_idr(1, 79 * 550 + 200);
    let frags = fragment_encoded_packet(&idr, max_dgram).unwrap();
    assert_eq!(frags.len(), 80);

    let min_gap_age_us = 10_000;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut delivered = None;

    // Deliver all 80 fragments smoothly over ~15.8 ms (200 us apart) with 0% loss.
    // Even after age_us >= 10_000 (frag 50+), zero NACKs must be emitted for still-in-flight
    // trailing fragments.
    for (idx, frag) in frags.iter().enumerate() {
        let now_us = 1_000 + (idx as u64) * 200;
        let out = reassembler.push_datagram(frag, now_us).unwrap();
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        let nacks = reassembler.collect_nacks(now_us, min_gap_age_us);
        assert!(
            nacks.is_empty(),
            "smoothly arriving 80-fragment frame must emit 0 NACKs at frag {idx} (now={now_us}), got {nacks:?}"
        );
        if let Some(frame) = out.ready_frames.into_iter().next() {
            delivered = Some(frame);
        }
    }
    let frame = delivered.expect("80-fragment IDR must complete cleanly");
    assert_eq!(frame.payload, idr.payload);

    // Now simulate a second 80-fragment frame whose final 3 trailing fragments (77, 78, 79) are lost.
    let p2 = make_p_frame(2, 79 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, max_dgram).unwrap();
    assert_eq!(p2_frags.len(), 80);

    let mut last_ts = 0u64;
    for (idx, frag) in p2_frags[..77].iter().enumerate() {
        let now_us = 30_000 + (idx as u64) * 200;
        last_ts = now_us;
        reassembler.push_datagram(frag, now_us).unwrap();
        assert!(
            reassembler.collect_nacks(now_us, min_gap_age_us).is_empty(),
            "no trailing NACK should fire while fragments are still arriving"
        );
    }

    // Still idle for less than min_gap_age_us -> no NACK yet.
    assert!(reassembler
        .collect_nacks(last_ts + min_gap_age_us - 1, min_gap_age_us)
        .is_empty());

    // Once idle for >= min_gap_age_us -> emits trailing NACK for [77, 78, 79] exactly once.
    let trailing_nacks = reassembler.collect_nacks(last_ts + min_gap_age_us, min_gap_age_us);
    assert_eq!(
        trailing_nacks,
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![77, 78, 79],
        }]
    );
    assert!(reassembler
        .collect_nacks(last_ts + min_gap_age_us + 5_000, min_gap_age_us)
        .is_empty());
}

#[test]
fn next_nack_delay_tracks_interior_and_trailing_gaps_and_clears_when_nacked_or_complete() {
    let min_gap_age_us = 10_000;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    assert_eq!(reassembler.next_nack_delay_us(0, min_gap_age_us), None);

    // Complete single-fragment IDR -> no pending NACK.
    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();
    assert_eq!(reassembler.next_nack_delay_us(1_000, min_gap_age_us), None);

    // 4-fragment P-frame 2: fragment 0 arrives at 10_000 (trailing gaps 1, 2, 3 -> due at 20_000).
    let p2 = make_p_frame(2, 3 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 4);

    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();
    assert_eq!(
        reassembler.next_nack_delay_us(12_000, min_gap_age_us),
        Some(8_000)
    );

    // Fragment 2 arrives at 13_000: marks interior gap at idx 1 as missing since 13_000
    // (due at 13_000 + 10_000 = 23_000).
    reassembler.push_datagram(&p2_frags[2], 13_000).unwrap();
    assert_eq!(
        reassembler.next_nack_delay_us(13_000, min_gap_age_us),
        Some(10_000)
    );
    // Fragment 3 arrives at 16_000? Keep 3 missing so trailing gap is due at 16_000 + 10_000 = 26_000;
    // instead, send a duplicate of frag 2 at 16_000 to advance last_seen_us to 16_000 while keeping
    // interior gap 1 missing since 13_000 (due at 23_000) and trailing gap 3 due at 26_000.
    reassembler.push_datagram(&p2_frags[2], 16_000).unwrap();
    assert_eq!(
        reassembler.next_nack_delay_us(16_000, min_gap_age_us),
        Some(7_000)
    );
    assert_eq!(
        reassembler.next_nack_delay_us(23_000, min_gap_age_us),
        Some(0)
    );

    // Emitting the NACK for interior fragment 1 still leaves trailing fragment 3 pending at
    // last_seen (16_000) + min_gap_age_us (10_000) = 26_000 -> delay = 3_000 us at now = 23_000.
    let nacks = reassembler.collect_nacks(23_000, min_gap_age_us);
    assert_eq!(
        nacks,
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );
    assert_eq!(
        reassembler.next_nack_delay_us(23_000, min_gap_age_us),
        Some(3_000)
    );

    // Completing frame 2 keeps next_nack_delay_us at None.
    reassembler.push_datagram(&p2_frags[1], 24_000).unwrap();
    let out = reassembler.push_datagram(&p2_frags[3], 24_500).unwrap();
    assert_eq!(out.ready_frames.len(), 1);
    assert_eq!(reassembler.next_nack_delay_us(24_500, min_gap_age_us), None);

    // Frame 3 with only trailing loss (frags 0, 1 arrived at 30_000 and 34_000):
    // due at last_seen + 10_000 = 44_000 -> delay = 10_000 at 34_000.
    let p3 = make_p_frame(3, 3 * 550 + 200);
    let p3_frags = fragment_encoded_packet(&p3, 600).unwrap();
    reassembler.push_datagram(&p3_frags[0], 30_000).unwrap();
    reassembler.push_datagram(&p3_frags[1], 34_000).unwrap();
    assert_eq!(
        reassembler.next_nack_delay_us(34_000, min_gap_age_us),
        Some(10_000)
    );
    // Completing frame 3 before NACK fires clears next_nack_delay_us back to None.
    reassembler.push_datagram(&p3_frags[2], 35_000).unwrap();
    let out3 = reassembler.push_datagram(&p3_frags[3], 35_500).unwrap();
    assert_eq!(out3.ready_frames.len(), 1);
    assert_eq!(reassembler.next_nack_delay_us(35_500, min_gap_age_us), None);
}

#[test]
fn per_fragment_nack_requests_newly_lost_fragment_after_earlier_nack_on_same_frame() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 120_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // 6-fragment P-frame 2: fragment 0 arrives at 10_000, fragment 2 at 12_000 (interior gap: 1),
    // and fragment 3 at 16_000 (advancing last_seen_us so trailing fragments stay active at t=22_000).
    let p2 = make_p_frame(2, 5 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 6);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();
    reassembler.push_datagram(&p2_frags[2], 12_000).unwrap();
    reassembler.push_datagram(&p2_frags[3], 16_000).unwrap();

    let min_gap_age_us = 10_000;
    let rtt_us = 20_000;

    // At t = 22_000 (gap_since[1] = 12_000, age = 10_000; idle = 6_000 < 10_000): interior gap [1] is NACKed.
    assert_eq!(
        reassembler.collect_nacks_with_rtt(22_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // Fragment 5 arrives at t = 24_000, marking interior fragment [4] as missing since 24_000.
    // It must wait min_gap_age_us (until 34_000) before being NACKed, while fragment 1 is still
    // within its 25 ms (1.25 * 20 ms) retry window (until 47_000).
    reassembler.push_datagram(&p2_frags[5], 24_000).unwrap();
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(24_000, min_gap_age_us, rtt_us),
        Some(10_000)
    );
    assert!(reassembler
        .collect_nacks_with_rtt(33_999, min_gap_age_us, rtt_us)
        .is_empty());
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(34_000, min_gap_age_us, rtt_us),
        Some(0)
    );
    assert_eq!(
        reassembler.collect_nacks_with_rtt(34_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![4],
        }]
    );

    // Delivering retransmitted fragments 1 and 4 (>= rtt_us / 2 after NACK) completes frame 2
    // with zero drops and counts as NACK recovery.
    reassembler.push_datagram(&p2_frags[1], 45_000).unwrap();
    let out = reassembler.push_datagram(&p2_frags[4], 46_000).unwrap();
    assert_eq!(out.ready_frames.len(), 1);
    assert_eq!(out.ready_frames[0].sequence, 2);
    assert_eq!(out.ready_frames[0].payload, p2.payload);
    assert_eq!(reassembler.nack_recovered_frames(), 1);
}

#[test]
fn nack_retries_once_after_rtt_interval_and_stops_after_two_attempts() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 120_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // 4-fragment P-frame 2: drop interior fragment 1.
    let p2 = make_p_frame(2, 3 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 4);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();
    reassembler.push_datagram(&p2_frags[2], 10_500).unwrap();
    reassembler.push_datagram(&p2_frags[3], 11_000).unwrap();

    let min_gap_age_us = 8_000;
    // rtt_us = 18_000 -> retry_interval_us = 18_000 * 1.25 = 22_500 (clamped within 15_000..=120_000).
    let rtt_us = 18_000;

    // Attempt 1 at t = 18_500 (gap_since[1] = 10_500 + 8_000).
    assert_eq!(
        reassembler.collect_nacks_with_rtt(18_500, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // Retry is scheduled for 18_500 + 22_500 = 41_000.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(20_000, min_gap_age_us, rtt_us),
        Some(21_000)
    );
    assert!(reassembler
        .collect_nacks_with_rtt(40_999, min_gap_age_us, rtt_us)
        .is_empty());

    // Attempt 2 at t = 41_000.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(41_000, min_gap_age_us, rtt_us),
        Some(0)
    );
    assert_eq!(
        reassembler.collect_nacks_with_rtt(41_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // After 2 attempts, no further retries are scheduled or emitted even well before expiry.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(41_000, min_gap_age_us, rtt_us),
        None
    );
    assert!(reassembler
        .collect_nacks_with_rtt(80_000, min_gap_age_us, rtt_us)
        .is_empty());
}

#[test]
fn collect_nacks_skips_doomed_frame_close_to_expiry() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // Incomplete P-frame 2 arrives at t = 10_000 -> expires at t = 70_000.
    let p2_frags = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    assert_eq!(p2_frags.len(), 2);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();

    let min_gap_age_us = 8_000;
    let rtt_us = 15_000; // deadline margin = rtt_us.min(20_000) = 15_000 -> cutoff at 55_000.

    // At t = 55_001, remaining = 14_999 < 15_000 -> doomed, must not emit NACK or schedule one.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(55_001, min_gap_age_us, rtt_us),
        None
    );
    assert!(reassembler
        .collect_nacks_with_rtt(55_001, min_gap_age_us, rtt_us)
        .is_empty());

    // At t = 55_000, remaining = 15_000 >= 15_000 -> still within budget, emits NACK.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(55_000, min_gap_age_us, rtt_us),
        Some(0)
    );
    assert_eq!(
        reassembler.collect_nacks_with_rtt(55_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );
}

#[test]
fn nack_recovered_frames_increments_once_per_completed_nack_recovered_frame() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 100_000,
        ..FrameReassemblerConfig::default()
    });
    assert_eq!(reassembler.nack_recovered_frames(), 0);

    // Frame 1: lossless delivery -> counter stays 0.
    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();
    assert_eq!(reassembler.nack_recovered_frames(), 0);

    // Frame 2: two fragments NACKed and retransmitted -> counter increments once (+1).
    let p2 = make_p_frame(2, 5 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 6);
    for idx in [0usize, 2, 3, 5] {
        reassembler
            .push_datagram(&p2_frags[idx], 10_000 + (idx as u64) * 100)
            .unwrap();
    }
    let nacks = reassembler.collect_nacks(18_500, 8_000);
    assert_eq!(
        nacks,
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1, 4],
        }]
    );

    // First retransmitted fragment arrives (>= default RTT / 2 = 12_500 us after NACK; frame still
    // incomplete) -> counter still 0.
    reassembler.push_datagram(&p2_frags[1], 31_500).unwrap();
    assert_eq!(reassembler.nack_recovered_frames(), 0);

    // Second retransmitted fragment completes frame 2 -> counter increments to 1.
    let out2 = reassembler.push_datagram(&p2_frags[4], 32_000).unwrap();
    assert_eq!(out2.ready_frames.len(), 1);
    assert_eq!(out2.ready_frames[0].payload, p2.payload);
    assert_eq!(reassembler.nack_recovered_frames(), 1);

    // Frame 3: lossless multi-fragment delivery -> counter stays 1.
    let p3_frags = fragment_encoded_packet(&make_p_frame(3, 1_600), 900).unwrap();
    reassembler.push_datagram(&p3_frags[0], 40_000).unwrap();
    let out3 = reassembler.push_datagram(&p3_frags[1], 40_500).unwrap();
    assert_eq!(out3.ready_frames.len(), 1);
    assert_eq!(reassembler.nack_recovered_frames(), 1);
}

#[test]
fn out_of_order_delta_ahead_of_rescue_idr_does_not_discard_idr() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 60_000,
        ..FrameReassemblerConfig::default()
    });

    // Frame 1 (IDR) delivered cleanly.
    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    let out1 = reassembler.push_datagram(&idr1[0], 1_000).unwrap();
    assert_eq!(out1.ready_frames.len(), 1);
    assert_eq!(out1.ready_frames[0].sequence, 1);
    assert!(!reassembler.is_awaiting_keyframe());

    // Frame 2 (P-frame) loses its second fragment and expires -> enters awaiting_keyframe.
    let p2 = fragment_encoded_packet(&make_p_frame(2, 1_600), 900).unwrap();
    assert_eq!(p2.len(), 2);
    reassembler.push_datagram(&p2[0], 10_000).unwrap();
    let expired = reassembler.expire_stale(70_000);
    assert_eq!(expired.dropped, vec![(2, DropReason::IncompleteFrame)]);
    assert!(expired.request_keyframe);
    assert!(reassembler.is_awaiting_keyframe());

    // Out-of-order delta frame 4 arrives 1 ms BEFORE rescue IDR frame 3.
    let p4_early = fragment_encoded_packet(&make_p_frame(4, 300), 1_200).unwrap();
    let out4_early = reassembler.push_datagram(&p4_early[0], 80_000).unwrap();
    assert!(out4_early.ready_frames.is_empty());
    assert_eq!(out4_early.dropped, vec![(4, DropReason::AwaitingKeyframe)]);
    assert!(reassembler.is_awaiting_keyframe());

    // Rescue IDR frame 3 arrives 1 ms later -> MUST NOT be discarded as DuplicateOrLate!
    let idr3 = make_idr(3, 600);
    let idr3_frags = fragment_encoded_packet(&idr3, 1_200).unwrap();
    let out3 = reassembler.push_datagram(&idr3_frags[0], 81_000).unwrap();
    assert!(
        out3.dropped.is_empty(),
        "rescue IDR 3 must not be dropped, got {:?}",
        out3.dropped
    );
    assert_eq!(out3.ready_frames.len(), 1);
    assert_eq!(out3.ready_frames[0].sequence, 3);
    assert_eq!(out3.ready_frames[0].payload, idr3.payload);
    assert!(!reassembler.is_awaiting_keyframe());
    assert_eq!(reassembler.last_delivered_sequence(), Some(3));

    // Subsequent frames 4 and 5 deliver cleanly without being blocked by prior AwaitingKeyframe drop.
    let p4 = make_p_frame(4, 300);
    let p4_frags = fragment_encoded_packet(&p4, 1_200).unwrap();
    let out4 = reassembler.push_datagram(&p4_frags[0], 96_000).unwrap();
    assert!(out4.dropped.is_empty());
    assert_eq!(out4.ready_frames.len(), 1);
    assert_eq!(out4.ready_frames[0].sequence, 4);

    let p5 = make_p_frame(5, 300);
    let p5_frags = fragment_encoded_packet(&p5, 1_200).unwrap();
    let out5 = reassembler.push_datagram(&p5_frags[0], 112_000).unwrap();
    assert!(out5.dropped.is_empty());
    assert_eq!(out5.ready_frames.len(), 1);
    assert_eq!(out5.ready_frames[0].sequence, 5);
    assert_eq!(out5.ready_frames[0].payload, p5.payload);
    assert_eq!(reassembler.last_delivered_sequence(), Some(5));
}

#[test]
fn reordered_60kb_frame_with_zero_loss_emits_zero_nacks() {
    let max_dgram = 1_000;
    let idr = make_idr(1, 60_000);
    let frags = fragment_encoded_packet(&idr, max_dgram).unwrap();
    assert!(
        frags.len() >= 60,
        "expected >= 60 fragments for 60 KB frame, got {}",
        frags.len()
    );

    // Build arrival schedule over ~20 ms with 10 swapped adjacent pairs spaced 1 ms apart.
    let swap_starts: [usize; 10] = [4, 10, 16, 22, 28, 34, 40, 46, 52, 58];
    let step_us = 20_000u64 / (frags.len() as u64);
    let mut schedule: Vec<(u64, usize)> = Vec::with_capacity(frags.len());
    let mut idx = 0usize;
    while idx < frags.len() {
        let base_ts = 1_000 + (idx as u64) * step_us;
        if swap_starts.contains(&idx) && idx + 1 < frags.len() {
            // Fragment idx + 1 arrives first, then fragment idx arrives 1 ms later.
            schedule.push((base_ts, idx + 1));
            schedule.push((base_ts + 1_000, idx));
            idx += 2;
        } else {
            schedule.push((base_ts, idx));
            idx += 1;
        }
    }
    schedule.sort_by_key(|&(ts, frag_idx)| (ts, frag_idx));

    let min_gap_age_us = 10_000;
    let rtt_us = 20_000;
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut delivered = None;

    for (now_us, frag_idx) in schedule {
        let out = reassembler.push_datagram(&frags[frag_idx], now_us).unwrap();
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        let nacks = reassembler.collect_nacks_with_rtt(now_us, min_gap_age_us, rtt_us);
        assert!(
            nacks.is_empty(),
            "1 ms reordered 60 KB frame with 0% loss must emit 0 NACKs at t={now_us} (frag {frag_idx}), got {nacks:?}"
        );
        if let Some(frame) = out.ready_frames.into_iter().next() {
            delivered = Some(frame);
        }
    }

    let frame = delivered.expect("reordered 60 KB frame must complete cleanly");
    assert_eq!(frame.sequence, 1);
    assert_eq!(frame.payload, idr.payload);
    assert_eq!(reassembler.nack_recovered_frames(), 0);
}

#[test]
fn doomed_nack_suppressed_and_retry_respects_high_rtt_at_40ms() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 150_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    // P-frame 2: 4 fragments, missing interior fragment 1 (detected at t = 11_000).
    let p2 = make_p_frame(2, 3 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 4);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();
    reassembler.push_datagram(&p2_frags[2], 11_000).unwrap();
    reassembler.push_datagram(&p2_frags[3], 12_000).unwrap();

    let min_gap_age_us = 10_000;
    let rtt_us = 40_000; // retry_interval = 1.25 * 40_000 = 50_000; deadline_margin = 40_000.

    // Attempt 1 fires at t = 21_000 (11_000 + 10_000).
    assert_eq!(
        reassembler.collect_nacks_with_rtt(21_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // Retry must wait >= 50 ms (1.25 * 40 ms -> due at t = 71_000).
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(21_000, min_gap_age_us, rtt_us),
        Some(50_000)
    );
    assert!(reassembler
        .collect_nacks_with_rtt(70_999, min_gap_age_us, rtt_us)
        .is_empty());
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(71_000, min_gap_age_us, rtt_us),
        Some(0)
    );
    assert_eq!(
        reassembler.collect_nacks_with_rtt(71_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    // Complete P-frame 2 so P-frame 3 can be tested cleanly.
    let out2 = reassembler.push_datagram(&p2_frags[1], 95_000).unwrap();
    assert_eq!(out2.ready_frames.len(), 1);

    // P-frame 3: arrives at t = 100_000 -> expires at t = 250_000.
    // At 40 ms RTT, deadline_margin = 40_000 -> cutoff at t = 210_000.
    let p3_frags = fragment_encoded_packet(&make_p_frame(3, 1_600), 900).unwrap();
    assert_eq!(p3_frags.len(), 2);
    reassembler.push_datagram(&p3_frags[0], 100_000).unwrap();

    // At t = 210_001 (39.999 ms < 40 ms remaining): doomed, no NACK scheduled or emitted.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(210_001, min_gap_age_us, rtt_us),
        None
    );
    assert!(reassembler
        .collect_nacks_with_rtt(210_001, min_gap_age_us, rtt_us)
        .is_empty());

    // At t = 210_000 (exactly 40 ms remaining): still eligible, emits NACK.
    assert_eq!(
        reassembler.next_nack_delay_with_rtt_us(210_000, min_gap_age_us, rtt_us),
        Some(0)
    );
    assert_eq!(
        reassembler.collect_nacks_with_rtt(210_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 3,
            missing_fragments: vec![1],
        }]
    );
}

#[test]
fn late_original_arriving_immediately_after_nack_not_counted_as_nack_recovery() {
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 150_000,
        ..FrameReassemblerConfig::default()
    });

    let idr1 = fragment_encoded_packet(&make_idr(1, 300), 1_200).unwrap();
    reassembler.push_datagram(&idr1[0], 1_000).unwrap();

    let min_gap_age_us = 10_000;
    let rtt_us = 40_000; // Half-RTT attribution threshold = 20_000 us.

    // Frame 2: missing fragment 1 is NACKed at t = 21_000, then original arrives 1 ms later (22_000).
    let p2 = make_p_frame(2, 3 * 550 + 200);
    let p2_frags = fragment_encoded_packet(&p2, 600).unwrap();
    assert_eq!(p2_frags.len(), 4);
    reassembler.push_datagram(&p2_frags[0], 10_000).unwrap();
    reassembler.push_datagram(&p2_frags[2], 11_000).unwrap();
    reassembler.push_datagram(&p2_frags[3], 12_000).unwrap();
    assert_eq!(
        reassembler.collect_nacks_with_rtt(21_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 2,
            missing_fragments: vec![1],
        }]
    );

    let out2 = reassembler.push_datagram(&p2_frags[1], 22_000).unwrap();
    assert_eq!(out2.ready_frames.len(), 1);
    assert_eq!(out2.ready_frames[0].payload, p2.payload);
    assert_eq!(
        reassembler.nack_recovered_frames(),
        0,
        "fragment arriving 1 ms after NACK at 40 ms RTT must not be counted as NACK recovery"
    );

    // Frame 3: missing fragment 1 is NACKed at t = 61_000, then retransmission arrives 35 ms later (96_000).
    let p3 = make_p_frame(3, 3 * 550 + 200);
    let p3_frags = fragment_encoded_packet(&p3, 600).unwrap();
    assert_eq!(p3_frags.len(), 4);
    reassembler.push_datagram(&p3_frags[0], 50_000).unwrap();
    reassembler.push_datagram(&p3_frags[2], 51_000).unwrap();
    reassembler.push_datagram(&p3_frags[3], 52_000).unwrap();
    assert_eq!(
        reassembler.collect_nacks_with_rtt(61_000, min_gap_age_us, rtt_us),
        vec![NackRequest {
            frame_seq: 3,
            missing_fragments: vec![1],
        }]
    );

    let out3 = reassembler.push_datagram(&p3_frags[1], 96_000).unwrap();
    assert_eq!(out3.ready_frames.len(), 1);
    assert_eq!(out3.ready_frames[0].payload, p3.payload);
    assert_eq!(
        reassembler.nack_recovered_frames(),
        1,
        "retransmission arriving 35 ms after NACK at 40 ms RTT must increment nack_recovered_frames"
    );
}

#[derive(Debug)]
struct MotionReplay {
    delivered: Vec<u64>,
    dependency_drops: u64,
    keyframe_requests: u64,
    max_gap_us: u64,
}

fn replay_motion_with_one_lost_delta(cache_hit: bool) -> MotionReplay {
    // At 60 Hz a small delta can disappear entirely between two larger changes.
    // Model the live reassembly deadline (2 RTT + 40 ms) and a cached reply one RTT later.
    let rtt = 33_220;
    let mut rx = FrameReassembler::new(FrameReassemblerConfig {
        max_frame_age_us: 2 * rtt + 40_000,
        ..FrameReassemblerConfig::low_latency()
    });
    let missing = fragment_encoded_packet_with_fec(&make_p_frame(1, 480), 1150).unwrap();
    assert_eq!(missing.len(), 1);
    let mut deliveries = Vec::new();
    let mut reply_at = None;
    let mut requests = 0;
    let mut force_idr_at = None;
    for ms in 0..=400u64 {
        let now = ms * 1_000;
        let mut arrivals = Vec::new();
        if reply_at == Some(now) {
            arrivals.push(missing[0].clone());
        }
        let seq = ms * 60 / 1000;
        if ms == 0 || seq != (ms - 1) * 60 / 1000 {
            let frame = if seq == 0 || force_idr_at.is_some_and(|at| now >= at) {
                force_idr_at = None;
                make_idr(seq, 60_000)
            } else if seq == 1 {
                continue;
            } else {
                make_p_frame(seq, if seq == 2 { 42_000 } else { 6_000 })
            };
            arrivals.extend(fragment_encoded_packet_with_fec(&frame, 1150).unwrap());
        }
        let mut outputs = vec![rx.expire_stale(now)];
        for datagram in arrivals {
            outputs.push(rx.push_datagram(&datagram, now).unwrap());
        }
        for output in outputs {
            if output.request_keyframe {
                requests += 1;
                force_idr_at = Some(now + rtt);
            }
            for frame in output.ready_frames {
                deliveries.push((frame.sequence, now));
            }
        }
        if rx.next_nack_delay_with_rtt_us(now, 10_000, rtt) == Some(0) {
            for nack in rx.collect_nacks_with_rtt(now, 10_000, rtt) {
                assert_eq!(nack.frame_seq, 1);
                assert_eq!(nack.missing_fragments, [0]);
                if cache_hit {
                    reply_at = Some(now + rtt.div_ceil(1000) * 1000);
                }
            }
        }
    }
    let gap = deliveries
        .windows(2)
        .map(|w| w[1].1 - w[0].1)
        .max()
        .unwrap();
    MotionReplay {
        delivered: deliveries.into_iter().map(|(seq, _)| seq).collect(),
        dependency_drops: rx.dependency_drops(),
        keyframe_requests: requests,
        max_gap_us: gap,
    }
}

#[test]
fn single_datagram_loss_during_motion_does_not_stall_until_next_keyframe() {
    let fallback = replay_motion_with_one_lost_delta(false);
    let recovered = replay_motion_with_one_lost_delta(true);
    println!("Motion replay (60 Hz, 33.22 ms RTT, one lost delta) — cache miss vs hit, max gap {} vs {} us, dependency drops {} vs {}",
        fallback.max_gap_us, recovered.max_gap_us, fallback.dependency_drops, recovered.dependency_drops);
    assert_eq!(fallback.keyframe_requests, 1);
    assert!(fallback.dependency_drops > 0);
    assert!(fallback.max_gap_us > 100_000);
    assert!(recovered.max_gap_us < 100_000);
    assert_eq!(recovered.dependency_drops, 0);
    assert_eq!(recovered.keyframe_requests, 0);
    assert_eq!(recovered.delivered, (0..=24).collect::<Vec<_>>());
}

#[test]
fn fec_recovery_does_not_backdate_new_gaps() {
    // Six data fragments followed by even and odd parity. At 19 ms, odd
    // parity repairs 5 and exposes a gap at 4 for the first time.
    let packets = fragment_encoded_packet_with_fec(&make_idr(0, 6_000), 1150).unwrap();
    assert_eq!(packets.len(), 8);
    let mut rx = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    for (idx, ts) in [(0, 0), (1, 5_000), (2, 10_000), (3, 15_000), (7, 19_000)] {
        rx.push_datagram(&packets[idx], ts).unwrap();
    }
    assert_eq!(rx.next_nack_delay_us(19_000, 10_000), Some(10_000));
    assert!(rx.collect_nacks(19_000, 10_000).is_empty());
    let out = rx.push_datagram(&packets[4], 20_000).unwrap();
    assert_eq!(out.ready_frames[0].payload, make_idr(0, 6_000).payload);
    assert_eq!(rx.fec_recovered_frames(), 1);
    assert_eq!(rx.nack_recovered_frames(), 0);
}

#[test]
fn missing_frame_probe_respects_reordering_retries_and_expiry() {
    let mut rx = FrameReassembler::new(FrameReassemblerConfig::default());
    let key = fragment_encoded_packet(&make_idr(0, 300), 1150).unwrap();
    rx.push_datagram(&key[0], 0).unwrap();
    let later = fragment_encoded_packet(&make_p_frame(2, 300), 1150).unwrap();
    rx.push_datagram(&later[0], 10_000).unwrap();
    let expected = [NackRequest {
        frame_seq: 1,
        missing_fragments: vec![0],
    }];
    assert_eq!(
        rx.next_nack_delay_with_rtt_us(10_000, 10_000, 32_000),
        Some(10_000)
    );
    assert!(rx.collect_nacks_with_rtt(19_999, 10_000, 32_000).is_empty());
    assert_eq!(rx.collect_nacks_with_rtt(20_000, 10_000, 32_000), expected);
    assert_eq!(
        rx.next_nack_delay_with_rtt_us(20_000, 10_000, 32_000),
        Some(40_000)
    );
    assert!(rx.collect_nacks_with_rtt(59_999, 10_000, 32_000).is_empty());
    assert_eq!(rx.collect_nacks_with_rtt(60_000, 10_000, 32_000), expected);
    assert_eq!(rx.next_nack_delay_with_rtt_us(60_000, 10_000, 32_000), None);
    assert!(rx
        .collect_nacks_with_rtt(110_000, 10_000, 32_000)
        .is_empty());
    let expired = rx.expire_stale(260_000);
    assert!(expired.ready_frames.is_empty());
    assert!(expired.request_keyframe);
    assert_eq!(expired.dropped, [(2, DropReason::AwaitingKeyframe)]);
}

#[test]
fn missing_frame_probe_skips_big_gaps_imminent_expiry_and_keyframe_jumps() {
    let key = fragment_encoded_packet(&make_idr(0, 300), 1150).unwrap();
    for frame in [
        make_p_frame(50_000, 300),
        make_p_frame(2, 300),
        make_idr(2, 50_000),
    ] {
        let mut rx = FrameReassembler::new(FrameReassemblerConfig::low_latency());
        rx.push_datagram(&key[0], 0).unwrap();
        let packets = fragment_encoded_packet(&frame, 1150).unwrap();
        rx.push_datagram(&packets[0], 1_000).unwrap();
        let rtt = if frame.sequence == 2 && !frame.is_keyframe {
            51_000
        } else {
            20_000
        };
        assert_eq!(rx.next_nack_delay_with_rtt_us(1_000, 10_000, rtt), None);
        assert!(rx.collect_nacks_with_rtt(11_000, 10_000, rtt).is_empty());
    }
}

#[test]
fn wifi_28ms_rtt_10ms_jitter_with_zero_loss_emits_zero_false_nacks() {
    // Simulate a 60 fps stream over a 28 ms RTT path with up to 10 ms one-way jitter and 0% loss,
    // using min_gap_age_us = 14_000 (matching nack_grace_us(28_000) = rtt_us / 2).
    // Include both out-of-order interior fragments and delayed trailing fragments that arrive
    // after the next frame's first fragments (exercising newer_frame_arrived = true).
    let rtt_us = 28_000;
    let min_gap_age_us = 14_000;
    let max_dgram = 1_150;
    let frame_interval_us = 16_667;
    let one_way_base_us = rtt_us / 2;

    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig {
        max_inflight_frames: 8,
        max_frame_age_us: 2 * rtt_us + 40_000,
        ..FrameReassemblerConfig::low_latency()
    });

    let mut expected_payloads: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut events: Vec<(u64, Vec<u8>)> = Vec::new();

    for seq in 0u64..20 {
        let frame = if seq == 0 {
            make_idr(seq, 64_000)
        } else {
            make_p_frame(seq, if seq % 5 == 0 { 24_000 } else { 12_000 })
        };
        expected_payloads.push((seq, frame.payload.clone()));
        let frags = fragment_encoded_packet(&frame, max_dgram).unwrap();
        let frag_count = frags.len();
        let frame_send_start = seq * frame_interval_us;

        for (idx, dgram) in frags.into_iter().enumerate() {
            // Pace bursts of 8 fragments every 2 ms, matching VideoPacer.
            let burst_offset_us = (idx / 8) as u64 * 2_000 + (idx % 8) as u64 * 50;
            let send_us = frame_send_start + burst_offset_us;

            // Deterministic 0..=10 ms jitter pattern that explicitly stresses:
            // - interior fragment reordering (idx == 2 delayed by 10 ms, later frags at 0 ms),
            // - trailing fragment delay across frame boundary (last fragment delayed by 10 ms
            //   while the next frame's early fragments arrive with 0 ms jitter).
            let jitter_us = if idx + 1 == frag_count || idx == 2 {
                10_000
            } else if idx == 0 {
                0
            } else {
                ((seq * 7 + idx as u64 * 3) % 9) * 1_000
            };

            let arrival_us = send_us + one_way_base_us + jitter_us;
            events.push((arrival_us, dgram));
        }
    }

    events.sort_by_key(|(ts, _)| *ts);

    let mut delivered = Vec::new();
    let mut false_nacks = Vec::new();
    let mut prev_ts = 0u64;

    for (arrival_us, dgram) in events {
        // Also simulate the receiver's NACK timer waking up between datagram arrivals if due.
        if prev_ts < arrival_us {
            if let Some(delay) =
                reassembler.next_nack_delay_with_rtt_us(prev_ts, min_gap_age_us, rtt_us)
            {
                let wake_us = prev_ts.saturating_add(delay);
                if wake_us < arrival_us {
                    let timer_nacks =
                        reassembler.collect_nacks_with_rtt(wake_us, min_gap_age_us, rtt_us);
                    false_nacks.extend(timer_nacks);
                }
            }
        }

        let out = reassembler.push_datagram(&dgram, arrival_us).unwrap();
        assert!(
            out.dropped.is_empty(),
            "zero-loss jittery path must not drop frames, got {:?}",
            out.dropped
        );
        assert!(
            !out.request_keyframe,
            "zero-loss jittery path must not request keyframes"
        );
        for frame in out.ready_frames {
            delivered.push((frame.sequence, frame.payload));
        }

        let nacks = reassembler.collect_nacks_with_rtt(arrival_us, min_gap_age_us, rtt_us);
        false_nacks.extend(nacks);
        prev_ts = arrival_us;
    }

    assert!(
        false_nacks.is_empty(),
        "28 ms RTT + 10 ms jitter with 0% loss must emit 0 false NACKs, got {false_nacks:?}"
    );
    assert_eq!(delivered, expected_payloads);
    assert_eq!(reassembler.dependency_drops(), 0);
    assert_eq!(reassembler.nack_recovered_frames(), 0);
}
