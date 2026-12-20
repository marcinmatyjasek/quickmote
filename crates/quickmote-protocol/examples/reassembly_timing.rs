//! Measures receiver CPU work per synthetic keyframe, including the live
//! per-datagram NACK timer and collection calls. Excludes network and decoding.
//! Run with `cargo run --release -p quickmote-protocol --example reassembly_timing`.

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    fragment_encoded_packet_with_fec, FrameReassembler, FrameReassemblerConfig,
};
use std::time::Instant;

fn main() {
    const RTT_US: u64 = 33_220;
    const RUNS: usize = 31;
    for size in [60_000, 240_000, 600_000, 1_200_000] {
        let pkt = EncodedPacket {
            sequence: 0,
            codec: Codec::Hevc,
            backend: EncoderBackendKind::Fake,
            is_keyframe: true,
            capture_start_us: 0,
            capture_done_us: 0,
            encode_start_us: 0,
            encode_done_us: 0,
            payload: vec![111; size],
        };
        let datagrams = fragment_encoded_packet_with_fec(&pkt, 1150).unwrap();
        let mut times = Vec::new();
        for _ in 0..RUNS {
            let mut rx = FrameReassembler::new(FrameReassemblerConfig {
                max_frame_age_us: 2 * RTT_US + 40_000,
                ..FrameReassemblerConfig::low_latency()
            });
            let t = Instant::now();
            let mut delivered = 0;
            for (idx, dgram) in datagrams.iter().enumerate() {
                let ts = idx as u64 * 20;
                std::hint::black_box(rx.next_nack_delay_with_rtt_us(ts, 10_000, RTT_US));
                let out = rx.push_datagram(dgram, ts).unwrap();
                assert!(rx.collect_nacks_with_rtt(ts, 10_000, RTT_US).is_empty());
                delivered += out.ready_frames.len();
            }
            assert_eq!(delivered, 1);
            times.push(t.elapsed().as_nanos());
        }
        times.sort();
        println!(
            "{} KB ({} datagrams) median {} ns P95 {} ns",
            size / 1000,
            datagrams.len(),
            times[RUNS / 2],
            times[RUNS * 95 / 100]
        );
    }
}
