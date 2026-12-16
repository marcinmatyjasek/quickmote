use quickmote_media::{
    ClientVideoMetricsCollector, DecodedFrame, DecoderBackendKind, FrameDropKind, PixelFormat,
    VideoDimensions, DEFAULT_MAX_LATENCY_SAMPLES,
};

fn assert_approx(actual: f64, expected: f64) {
    let diff = (actual - expected).abs();
    assert!(
        diff < 1e-6,
        "expected {expected}, got {actual} (diff {diff})"
    );
}

fn make_decoded_frame(
    sequence: u64,
    is_keyframe: bool,
    capture_us: u64,
    encode_us: u64,
    decode_us: u64,
) -> DecodedFrame {
    let dims = VideoDimensions::new(16, 16).expect("valid 16x16");
    let size = PixelFormat::Bgra8
        .bytes_per_frame(dims.width, dims.height)
        .expect("bgra size");
    let start = sequence * 50_000;
    DecodedFrame {
        sequence,
        dimensions: dims,
        pixel_format: PixelFormat::Bgra8,
        backend: DecoderBackendKind::VideoToolbox,
        is_keyframe,
        capture_start_us: start,
        capture_done_us: start + capture_us,
        encode_start_us: start + capture_us,
        encode_done_us: start + capture_us + encode_us,
        decode_start_us: start + capture_us + encode_us,
        decode_done_us: start + capture_us + encode_us + decode_us,
        data: vec![0x7F; size],
    }
}

#[test]
fn client_metrics_empty_and_zero_elapsed_return_zeroes() {
    let summary = ClientVideoMetricsCollector::new().summarize(0);

    assert_eq!(summary.frames_received, 0);
    assert_eq!(summary.frames_decoded, 0);
    assert_eq!(summary.frames_rendered, 0);
    assert_eq!(summary.frames_dropped_network, 0);
    assert_eq!(summary.frames_dropped_dependency, 0);
    assert_eq!(summary.frames_dropped_render, 0);
    assert_eq!(summary.frames_dropped_total, 0);
    assert_approx(summary.drop_rate_percent, 0.0);
    assert_eq!(summary.keyframes_decoded, 0);
    assert_eq!(summary.keyframe_requests_sent, 0);
    assert_eq!(summary.datagrams_received, 0);
    assert_eq!(summary.total_bytes_received, 0);
    assert_approx(summary.elapsed_ms, 0.0);
    assert_approx(summary.achieved_fps, 0.0);
    assert_approx(summary.avg_bitrate_kbps, 0.0);
    assert_eq!(summary.capture_ms.count, 0);
    assert_eq!(summary.encode_ms.count, 0);
    assert_eq!(summary.decode_ms.count, 0);
    assert_eq!(summary.render_ms.count, 0);
    assert_eq!(summary.rtt_ms.count, 0);
}

#[test]
fn client_metrics_computes_counts_drops_fps_bitrate_and_percentiles() {
    let mut collector = ClientVideoMetricsCollector::new();

    // 40 datagrams of 1_250 bytes each = 50_000 bytes over 500 ms -> 800 kbps
    for _ in 0..40 {
        collector.record_datagram(1_250);
    }

    // 20 frames rendered + 5 dropped (2 network + 2 dependency + 1 render) = 25 accounted -> 20% drop rate
    for _ in 0..2 {
        collector.record_frame_dropped(FrameDropKind::NetworkIncomplete);
    }
    for _ in 0..2 {
        collector.record_frame_received();
        collector.record_frame_dropped(FrameDropKind::DependencySkip);
    }
    collector.record_keyframe_request();
    collector.record_keyframe_request();

    // One frame received and decoded, then skipped at render stage
    collector.record_frame_received();
    collector.record_frame_dropped(FrameDropKind::RenderSkip);

    // 20 frames received, decoded, and rendered
    let shuffled_ms: [u64; 20] = [
        15, 3, 20, 7, 1, 12, 19, 8, 4, 16, 2, 11, 18, 6, 14, 9, 5, 17, 10, 13,
    ];

    for (idx, &val_ms) in shuffled_ms.iter().enumerate() {
        collector.record_frame_received();
        let cap_us = val_ms * 1_000;
        let enc_us = if idx == 4 { 10_500 } else { 500 };
        let dec_us = val_ms * 500; // 0.5ms ..= 10.0ms
        let frame = make_decoded_frame(idx as u64, idx == 0 || idx == 10, cap_us, enc_us, dec_us);
        collector.record_frame_decoded(&frame);
        collector.record_frame_rendered(val_ms * 250); // 0.25ms ..= 5.0ms
    }

    // Record 10 RTT samples: 2ms..=20ms in steps of 2ms (shuffled)
    for rtt_ms in [14u64, 4, 20, 8, 2, 18, 10, 16, 6, 12] {
        collector.record_rtt_us(rtt_ms * 1_000);
    }

    // 500 ms window (0.5 s)
    let summary = collector.summarize(500_000);

    assert_eq!(summary.datagrams_received, 40);
    assert_eq!(summary.total_bytes_received, 50_000);
    assert_eq!(summary.frames_received, 23); // 20 rendered + 2 dependency-skipped + 1 render-skipped
    assert_eq!(summary.frames_decoded, 20);
    assert_eq!(summary.frames_rendered, 20);
    assert_eq!(summary.frames_dropped_network, 2);
    assert_eq!(summary.frames_dropped_dependency, 2);
    assert_eq!(summary.frames_dropped_render, 1);
    assert_eq!(summary.frames_dropped_total, 5);
    assert_approx(summary.drop_rate_percent, 20.0);
    assert_eq!(summary.keyframes_decoded, 2);
    assert_eq!(summary.keyframe_requests_sent, 2);
    assert_approx(summary.elapsed_ms, 500.0);
    assert_approx(summary.achieved_fps, 40.0); // 20 rendered / 0.5 s
    assert_approx(summary.avg_bitrate_kbps, 800.0); // 50_000 * 8 / 500 ms

    // capture_ms: 1..=20
    assert_eq!(summary.capture_ms.count, 20);
    assert_approx(summary.capture_ms.min_ms, 1.0);
    assert_approx(summary.capture_ms.mean_ms, 10.5);
    assert_approx(summary.capture_ms.p50_ms, 10.0);
    assert_approx(summary.capture_ms.p95_ms, 19.0);
    assert_approx(summary.capture_ms.p99_ms, 20.0);
    assert_approx(summary.capture_ms.max_ms, 20.0);

    // encode_ms: 19 x 0.5ms, 1 x 10.5ms
    assert_eq!(summary.encode_ms.count, 20);
    assert_approx(summary.encode_ms.min_ms, 0.5);
    assert_approx(summary.encode_ms.mean_ms, 1.0);
    assert_approx(summary.encode_ms.p50_ms, 0.5);
    assert_approx(summary.encode_ms.p95_ms, 0.5);
    assert_approx(summary.encode_ms.p99_ms, 10.5);
    assert_approx(summary.encode_ms.max_ms, 10.5);

    // decode_ms: 0.5..=10.0 in steps of 0.5
    assert_eq!(summary.decode_ms.count, 20);
    assert_approx(summary.decode_ms.min_ms, 0.5);
    assert_approx(summary.decode_ms.mean_ms, 5.25);
    assert_approx(summary.decode_ms.p50_ms, 5.0);
    assert_approx(summary.decode_ms.p95_ms, 9.5);
    assert_approx(summary.decode_ms.p99_ms, 10.0);
    assert_approx(summary.decode_ms.max_ms, 10.0);

    // render_ms: 0.25..=5.0 in steps of 0.25
    assert_eq!(summary.render_ms.count, 20);
    assert_approx(summary.render_ms.min_ms, 0.25);
    assert_approx(summary.render_ms.mean_ms, 2.625);
    assert_approx(summary.render_ms.p50_ms, 2.5);
    assert_approx(summary.render_ms.p95_ms, 4.75);
    assert_approx(summary.render_ms.p99_ms, 5.0);
    assert_approx(summary.render_ms.max_ms, 5.0);

    // rtt_ms: [2, 4, 6, 8, 10, 12, 14, 16, 18, 20] -> min=2, mean=11, p50=10, p95=20, p99=20, max=20
    assert_eq!(summary.rtt_ms.count, 10);
    assert_approx(summary.rtt_ms.min_ms, 2.0);
    assert_approx(summary.rtt_ms.mean_ms, 11.0);
    assert_approx(summary.rtt_ms.p50_ms, 10.0);
    assert_approx(summary.rtt_ms.p95_ms, 20.0);
    assert_approx(summary.rtt_ms.p99_ms, 20.0);
    assert_approx(summary.rtt_ms.max_ms, 20.0);
}

#[test]
fn client_metrics_all_dropped_yields_100_percent_drop_rate() {
    let mut collector = ClientVideoMetricsCollector::new();
    collector.record_frame_dropped(FrameDropKind::NetworkIncomplete);
    collector.record_frame_dropped(FrameDropKind::DependencySkip);
    collector.record_frame_dropped(FrameDropKind::RenderSkip);

    let summary = collector.summarize(1_000_000);
    assert_eq!(summary.frames_rendered, 0);
    assert_eq!(summary.frames_dropped_total, 3);
    assert_approx(summary.drop_rate_percent, 100.0);
    assert_approx(summary.achieved_fps, 0.0);
}

#[test]
fn client_metrics_bounds_latency_samples_while_preserving_exact_total_counters() {
    assert_eq!(DEFAULT_MAX_LATENCY_SAMPLES, 600);

    let mut default_collector = ClientVideoMetricsCollector::new();
    for seq in 0u64..2_000 {
        let decode_us = (seq + 1) * 10;
        let frame = make_decoded_frame(seq, seq % 60 == 0, 1_000, 2_000, decode_us);
        default_collector.record_frame_received();
        default_collector.record_frame_decoded(&frame);
        default_collector.record_frame_rendered(500);
        default_collector.record_rtt_us(3_000);
    }

    let summary = default_collector.summarize(1_000_000);
    assert_eq!(summary.frames_received, 2_000);
    assert_eq!(summary.frames_decoded, 2_000);
    assert_eq!(summary.frames_rendered, 2_000);
    assert_eq!(summary.capture_ms.count, DEFAULT_MAX_LATENCY_SAMPLES);
    assert_eq!(summary.encode_ms.count, DEFAULT_MAX_LATENCY_SAMPLES);
    assert_eq!(summary.decode_ms.count, DEFAULT_MAX_LATENCY_SAMPLES);
    assert_eq!(summary.render_ms.count, DEFAULT_MAX_LATENCY_SAMPLES);
    assert_eq!(summary.rtt_ms.count, DEFAULT_MAX_LATENCY_SAMPLES);
    // The rolling window retains samples 1400..2000 (decode_us 14_010..=20_000 -> 14.01ms..=20.0ms).
    assert_approx(summary.decode_ms.min_ms, 14.01);
    assert_approx(summary.decode_ms.max_ms, 20.0);

    let mut custom_collector = ClientVideoMetricsCollector::with_max_samples(50);
    for seq in 0u64..2_000 {
        let frame = make_decoded_frame(seq, false, 1_000, 2_000, (seq + 1) * 100);
        custom_collector.record_frame_decoded(&frame);
        custom_collector.record_frame_rendered(250);
    }
    let custom_summary = custom_collector.summarize(1_000_000);
    assert_eq!(custom_summary.frames_decoded, 2_000);
    assert_eq!(custom_summary.frames_rendered, 2_000);
    assert_eq!(custom_summary.decode_ms.count, 50);
    assert_eq!(custom_summary.render_ms.count, 50);
}
