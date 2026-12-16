use std::time::Duration;

use quickmote_input::{
    sample_bgra_region, ClickLatencyCollector, InputError, LatencyPercentilesMs, PixelRegion,
    RegionColorDetector, RgbColor, MVP_P50_TARGET_MS, MVP_P95_TARGET_MS, MVP_P99_TARGET_MS,
};

fn solid_bgra_frame(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        buf.extend_from_slice(&[b, g, r, 255]);
    }
    buf
}

#[test]
fn pixel_region_center_box_computes_centered_and_clamped_bounds() {
    let roi = PixelRegion::center_box(1920, 1080, 100).unwrap();
    assert_eq!(
        roi,
        PixelRegion {
            x: 910,
            y: 490,
            width: 100,
            height: 100,
        }
    );

    let clamped = PixelRegion::center_box(32, 16, 64).unwrap();
    assert_eq!(
        clamped,
        PixelRegion {
            x: 0,
            y: 0,
            width: 32,
            height: 16,
        }
    );

    assert!(matches!(
        PixelRegion::center_box(0, 100, 10),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        PixelRegion::center_box(100, 100, 0),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn pixel_region_validate_rejects_empty_and_out_of_bounds() {
    let empty = PixelRegion {
        x: 0,
        y: 0,
        width: 0,
        height: 4,
    };
    assert!(matches!(
        empty.validate(16, 16),
        Err(InputError::InvalidArgument(_))
    ));

    let oob = PixelRegion {
        x: 10,
        y: 10,
        width: 8,
        height: 4,
    };
    assert!(matches!(
        oob.validate(16, 16),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn sample_bgra_region_decodes_bgra_channel_order_accurately() {
    // 4x4 frame: background is dark gray, 2x2 ROI at (1, 1) has exact known RGB colors.
    let mut frame = solid_bgra_frame(4, 4, 10, 20, 30);
    let set_pixel = |buf: &mut [u8], x: usize, y: usize, r: u8, g: u8, b: u8| {
        let idx = (y * 4 + x) * 4;
        buf[idx] = b;
        buf[idx + 1] = g;
        buf[idx + 2] = r;
        buf[idx + 3] = 255;
    };
    set_pixel(&mut frame, 1, 1, 200, 100, 20);
    set_pixel(&mut frame, 2, 1, 220, 120, 40);
    set_pixel(&mut frame, 1, 2, 240, 140, 60);
    set_pixel(&mut frame, 2, 2, 180, 80, 0);

    let roi = PixelRegion {
        x: 1,
        y: 1,
        width: 2,
        height: 2,
    };
    let mean = sample_bgra_region(&frame, 4, 4, roi).unwrap();
    assert!((mean.r - 210.0).abs() < 1e-9);
    assert!((mean.g - 110.0).abs() < 1e-9);
    assert!((mean.b - 30.0).abs() < 1e-9);
}

#[test]
fn sample_bgra_region_rejects_mismatched_buffer_and_zero_dimensions() {
    let roi = PixelRegion {
        x: 0,
        y: 0,
        width: 2,
        height: 2,
    };
    let short_buf = vec![0u8; 12];
    assert!(matches!(
        sample_bgra_region(&short_buf, 2, 2, roi),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        sample_bgra_region(&[], 0, 2, roi),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn rgb_color_euclidean_distance_is_exact() {
    let a = RgbColor {
        r: 0.0,
        g: 0.0,
        b: 0.0,
    };
    let b = RgbColor {
        r: 3.0,
        g: 4.0,
        b: 12.0,
    };
    assert!((a.euclidean_distance(&b) - 13.0).abs() < 1e-9);
}

#[test]
fn region_color_detector_tracks_baseline_and_detects_transitions() {
    let roi = PixelRegion::center_box(8, 8, 4).unwrap();
    let mut detector = RegionColorDetector::new(roi, 50.0).unwrap();

    let dark = solid_bgra_frame(8, 8, 10, 10, 10);
    let slightly_brighter = solid_bgra_frame(8, 8, 20, 20, 20);
    let green_flash = solid_bgra_frame(8, 8, 10, 220, 10);

    // First frame establishes baseline without reporting a transition.
    assert_eq!(detector.observe_bgra_frame(&dark, 8, 8).unwrap(), None);
    assert!(detector.baseline().is_some());

    // Small noise below threshold does not trigger transition.
    assert_eq!(
        detector
            .observe_bgra_frame(&slightly_brighter, 8, 8)
            .unwrap(),
        None
    );

    // Significant color flip triggers transition and advances baseline.
    let dist = detector
        .observe_bgra_frame(&green_flash, 8, 8)
        .unwrap()
        .expect("expected color transition");
    assert!((dist - 210.0).abs() < 1e-9);

    // Repeating the new color does not re-trigger.
    assert_eq!(
        detector.observe_bgra_frame(&green_flash, 8, 8).unwrap(),
        None
    );

    // Flipping back triggers again.
    let back_dist = detector
        .observe_bgra_frame(&dark, 8, 8)
        .unwrap()
        .expect("expected transition back to dark");
    assert!((back_dist - 210.0).abs() < 1e-9);
}

#[test]
fn region_color_detector_rejects_invalid_roi_or_threshold() {
    let bad_roi = PixelRegion {
        x: 0,
        y: 0,
        width: 0,
        height: 4,
    };
    assert!(matches!(
        RegionColorDetector::new(bad_roi, 30.0),
        Err(InputError::InvalidArgument(_))
    ));

    let good_roi = PixelRegion {
        x: 0,
        y: 0,
        width: 4,
        height: 4,
    };
    assert!(matches!(
        RegionColorDetector::new(good_roi, 0.0),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        RegionColorDetector::new(good_roi, f64::NAN),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn click_latency_collector_computes_exact_nearest_rank_percentiles() {
    let mut collector = ClickLatencyCollector::new();
    // Insert 1..=100 ms in reverse order to verify sorting.
    for ms in (1..=100).rev() {
        collector.record_click_latency(Duration::from_millis(ms));
    }

    let summary = collector.summarize();
    assert_eq!(summary.clicks_sent, 100);
    assert_eq!(summary.clicks_detected, 100);
    assert_eq!(summary.clicks_timed_out, 0);
    assert!((summary.latency_ms.min - 1.0).abs() < 1e-9);
    assert!((summary.latency_ms.mean - 50.5).abs() < 1e-9);
    assert!((summary.latency_ms.p50 - 50.0).abs() < 1e-9);
    assert!((summary.latency_ms.p95 - 95.0).abs() < 1e-9);
    assert!((summary.latency_ms.p99 - 99.0).abs() < 1e-9);
    assert!((summary.latency_ms.max - 100.0).abs() < 1e-9);

    assert!(!summary.mvp_targets.meets_p50);
    assert!(!summary.mvp_targets.meets_p95);
    assert!(!summary.mvp_targets.meets_p99);
    assert!(!summary.mvp_targets.meets_all());
}

#[test]
fn click_latency_collector_tracks_longest_freeze_and_mvp_targets() {
    let mut collector = ClickLatencyCollector::new();
    for ms in [12, 18, 22, 25, 29, 34, 41, 48, 55, 72] {
        collector.record_click_latency(Duration::from_millis(ms));
    }
    collector.record_timeout();
    collector.record_frame_gap(Duration::from_millis(16));
    collector.record_frame_gap(Duration::from_millis(64));
    collector.record_frame_gap(Duration::from_millis(20));

    let summary = collector.summarize();
    assert_eq!(summary.clicks_sent, 11);
    assert_eq!(summary.clicks_detected, 10);
    assert_eq!(summary.clicks_timed_out, 1);
    assert!((summary.longest_freeze_ms - 64.0).abs() < 1e-9);

    assert_eq!(summary.mvp_targets.p50_target_ms, MVP_P50_TARGET_MS);
    assert_eq!(summary.mvp_targets.p95_target_ms, MVP_P95_TARGET_MS);
    assert_eq!(summary.mvp_targets.p99_target_ms, MVP_P99_TARGET_MS);
    // For 10 sorted samples: P50 = 5th (29.0 <= 30), P95 = 10th (72.0 > 50), P99 = 10th (72.0 <= 80).
    assert!(summary.mvp_targets.meets_p50);
    assert!(!summary.mvp_targets.meets_p95);
    assert!(summary.mvp_targets.meets_p99);
    assert!(!summary.mvp_targets.meets_all());
}

#[test]
fn click_latency_collector_handles_empty_and_timeout_only_runs() {
    let empty = ClickLatencyCollector::new().summarize();
    assert_eq!(empty.clicks_sent, 0);
    assert_eq!(empty.clicks_detected, 0);
    assert_eq!(empty.clicks_timed_out, 0);
    assert_eq!(
        empty.latency_ms,
        LatencyPercentilesMs {
            min: 0.0,
            mean: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
        }
    );
    assert!(!empty.mvp_targets.meets_p50);
    assert!(!empty.mvp_targets.meets_p95);
    assert!(!empty.mvp_targets.meets_p99);

    let mut timeout_only = ClickLatencyCollector::new();
    timeout_only.record_timeout();
    timeout_only.record_timeout();
    let summary = timeout_only.summarize();
    assert_eq!(summary.clicks_sent, 2);
    assert_eq!(summary.clicks_detected, 0);
    assert_eq!(summary.clicks_timed_out, 2);
    assert!(!summary.mvp_targets.meets_all());
}
