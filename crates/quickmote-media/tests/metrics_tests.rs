use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind, MetricsCollector};

fn assert_approx(actual: f64, expected: f64) {
    let diff = (actual - expected).abs();
    assert!(
        diff < 1e-6,
        "expected {expected}, got {actual} (diff {diff})"
    );
}

#[test]
fn metrics_collector_computes_exact_nearest_rank_percentiles_fps_bitrate_and_drop_rate() {
    let mut collector = MetricsCollector::new();

    // Submit 25 frames, drop 5, encode 20 in shuffled capture-duration order (1ms..=20ms).
    for _ in 0..25 {
        collector.record_submitted();
    }
    for _ in 0..5 {
        collector.record_dropped();
    }

    let shuffled_capture_ms: [u64; 20] = [
        15, 3, 20, 7, 1, 12, 19, 8, 4, 16, 2, 11, 18, 6, 14, 9, 5, 17, 10, 13,
    ];

    for (idx, &cap_ms) in shuffled_capture_ms.iter().enumerate() {
        let cap_us = cap_ms * 1_000;
        // 19 frames take 0.5 ms to encode, 1 spike frame (idx == 4) takes 10.5 ms.
        let enc_us = if idx == 4 { 10_500 } else { 500 };
        let start = (idx as u64) * 50_000;
        let packet = EncodedPacket {
            sequence: idx as u64,
            codec: Codec::H264,
            backend: EncoderBackendKind::VideoToolbox,
            is_keyframe: idx == 0 || idx == 10,
            capture_start_us: start,
            capture_done_us: start + cap_us,
            encode_start_us: start + cap_us,
            encode_done_us: start + cap_us + enc_us,
            payload: vec![0u8; 1_250],
        };
        collector.record_encoded(&packet);
    }

    // 500 ms window (0.5 s)
    let summary = collector.summarize(500_000);

    assert_eq!(summary.frames_submitted, 25);
    assert_eq!(summary.frames_encoded, 20);
    assert_eq!(summary.frames_dropped, 5);
    assert_approx(summary.drop_rate_percent, 20.0);
    assert_eq!(summary.keyframes, 2);
    assert_eq!(summary.total_bytes, 25_000);
    assert_approx(summary.elapsed_ms, 500.0);
    assert_approx(summary.achieved_fps, 40.0);
    assert_approx(summary.avg_bitrate_kbps, 400.0);

    // Capture ms: 1..=20 -> min=1, mean=10.5, p50=10, p95=19, p99=20, max=20
    assert_eq!(summary.capture_ms.count, 20);
    assert_approx(summary.capture_ms.min_ms, 1.0);
    assert_approx(summary.capture_ms.mean_ms, 10.5);
    assert_approx(summary.capture_ms.p50_ms, 10.0);
    assert_approx(summary.capture_ms.p95_ms, 19.0);
    assert_approx(summary.capture_ms.p99_ms, 20.0);
    assert_approx(summary.capture_ms.max_ms, 20.0);

    // Encode ms: [0.5 x 19, 10.5] -> min=0.5, mean=1.0, p50=0.5, p95=0.5, p99=10.5, max=10.5
    assert_eq!(summary.encode_ms.count, 20);
    assert_approx(summary.encode_ms.min_ms, 0.5);
    assert_approx(summary.encode_ms.mean_ms, 1.0);
    assert_approx(summary.encode_ms.p50_ms, 0.5);
    assert_approx(summary.encode_ms.p95_ms, 0.5);
    assert_approx(summary.encode_ms.p99_ms, 10.5);
    assert_approx(summary.encode_ms.max_ms, 10.5);

    // Total ms: idx 4 had cap=1ms + enc=10.5ms = 11.5ms; rest have cap + 0.5ms
    // min = 2.0 + 0.5 = 2.5ms, max = 20.0 + 0.5 = 20.5ms, mean = 10.5 + 1.0 = 11.5ms
    assert_eq!(summary.total_ms.count, 20);
    assert_approx(summary.total_ms.min_ms, 2.5);
    assert_approx(summary.total_ms.mean_ms, 11.5);
    assert_approx(summary.total_ms.max_ms, 20.5);
}

#[test]
fn metrics_collector_handles_100_sample_percentiles_and_empty_zero_elapsed() {
    let empty = MetricsCollector::new().summarize(0);
    assert_eq!(empty.frames_submitted, 0);
    assert_eq!(empty.frames_encoded, 0);
    assert_eq!(empty.frames_dropped, 0);
    assert_approx(empty.drop_rate_percent, 0.0);
    assert_approx(empty.achieved_fps, 0.0);
    assert_approx(empty.avg_bitrate_kbps, 0.0);
    assert_eq!(empty.total_ms.count, 0);
    assert_approx(empty.total_ms.p99_ms, 0.0);

    let mut collector = MetricsCollector::new();
    for v in (1u64..=100).rev() {
        collector.record_submitted();
        collector.record_encoded(&EncodedPacket {
            sequence: v,
            codec: Codec::H264,
            backend: EncoderBackendKind::SoftwareX264,
            is_keyframe: false,
            capture_start_us: 0,
            capture_done_us: v * 1_000,
            encode_start_us: v * 1_000,
            encode_done_us: v * 1_000,
            payload: vec![0u8; 100],
        });
    }

    let summary = collector.summarize(1_000_000);
    assert_approx(summary.capture_ms.min_ms, 1.0);
    assert_approx(summary.capture_ms.mean_ms, 50.5);
    assert_approx(summary.capture_ms.p50_ms, 50.0);
    assert_approx(summary.capture_ms.p95_ms, 95.0);
    assert_approx(summary.capture_ms.p99_ms, 99.0);
    assert_approx(summary.capture_ms.max_ms, 100.0);
}
