use quickmote_media::{
    compare_frame_quality, compute_psnr, compute_ssim, compute_text_sharpness,
    estimate_frame_motion, generate_text_sharpness_test_frame, FrameQualityReport, MediaError,
    PixelFormat, QualityComparabilityThresholds, TextSharpnessMetrics,
};

#[test]
fn test_frame_generator_produces_valid_deterministic_bgra_frame_with_motion_bar() {
    let frame_a = generate_text_sharpness_test_frame(320, 180, 1, 0)
        .expect("320x180 test frame should succeed");
    let frame_b = generate_text_sharpness_test_frame(320, 180, 1, 0)
        .expect("identical parameters should produce identical frame");
    let frame_moved = generate_text_sharpness_test_frame(320, 180, 2, 24)
        .expect("shifted motion offset should succeed");

    assert_eq!(frame_a.dimensions.width, 320);
    assert_eq!(frame_a.dimensions.height, 180);
    assert_eq!(frame_a.pixel_format, PixelFormat::Bgra8);
    assert_eq!(frame_a.sequence, 1);
    assert_eq!(frame_a.data.len(), 320 * 180 * 4);
    assert_eq!(
        frame_a.data, frame_b.data,
        "identical inputs must yield identical pixels"
    );
    assert_ne!(
        frame_a.data, frame_moved.data,
        "changing motion_offset must move the high-contrast motion bar"
    );

    // Verify high-contrast dark and light pixels exist (representing dark-on-light and
    // light-on-dark UI/text regions).
    let mut min_luma = 255u8;
    let mut max_luma = 0u8;
    for px in frame_a.data.as_chunks::<4>().0 {
        let luma = ((0.2126 * f64::from(px[2]))
            + (0.7152 * f64::from(px[1]))
            + (0.0722 * f64::from(px[0])))
        .round() as u8;
        min_luma = min_luma.min(luma);
        max_luma = max_luma.max(luma);
    }
    assert!(
        min_luma <= 25 && max_luma >= 230,
        "test frame should contain crisp dark and bright text/UI regions (min={min_luma}, max={max_luma})"
    );
}

#[test]
fn test_frame_generator_rejects_zero_dimensions() {
    let err = generate_text_sharpness_test_frame(0, 180, 0, 0).expect_err("zero width must fail");
    assert!(matches!(err, MediaError::InvalidDimensions { .. }));

    let err = generate_text_sharpness_test_frame(320, 0, 0, 0).expect_err("zero height must fail");
    assert!(matches!(err, MediaError::InvalidDimensions { .. }));
}

/// Helper: simple 3x3 box blur on a tightly packed BGRA8 buffer to simulate compression softness.
fn box_blur_bgra(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut dst = src.to_vec();
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            for c in 0..3usize {
                let mut sum = 0u32;
                for dy in 0..3usize {
                    for dx in 0..3usize {
                        let idx = ((y + dy - 1) * width + (x + dx - 1)) * 4 + c;
                        sum += u32::from(src[idx]);
                    }
                }
                let out_idx = (y * width + x) * 4 + c;
                dst[out_idx] = (sum / 9) as u8;
            }
        }
    }
    dst
}

#[test]
fn psnr_and_ssim_return_perfect_scores_for_identical_frames_across_formats() {
    let bgra = generate_text_sharpness_test_frame(160, 90, 0, 0).unwrap();
    let psnr_bgra = compute_psnr(&bgra.data, &bgra.data, 160, 90, PixelFormat::Bgra8).unwrap();
    let ssim_bgra = compute_ssim(&bgra.data, &bgra.data, 160, 90, PixelFormat::Bgra8).unwrap();
    assert!(psnr_bgra.is_infinite() && psnr_bgra.is_sign_positive());
    assert!((ssim_bgra - 1.0).abs() < 1e-12);

    // Rgb24 identical
    let rgb: Vec<u8> = bgra
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| [px[2], px[1], px[0]])
        .collect();
    let psnr_rgb = compute_psnr(&rgb, &rgb, 160, 90, PixelFormat::Rgb24).unwrap();
    let ssim_rgb = compute_ssim(&rgb, &rgb, 160, 90, PixelFormat::Rgb24).unwrap();
    assert!(psnr_rgb.is_infinite() && psnr_rgb.is_sign_positive());
    assert!((ssim_rgb - 1.0).abs() < 1e-12);

    // Nv12 identical
    let w = 64u32;
    let h = 48u32;
    let y_len = (w * h) as usize;
    let uv_len = y_len / 2;
    let mut nv12 = vec![128u8; y_len + uv_len];
    for (i, px) in nv12[..y_len].iter_mut().enumerate() {
        *px = ((i * 7) % 240) as u8;
    }
    let psnr_nv12 = compute_psnr(&nv12, &nv12, w, h, PixelFormat::Nv12).unwrap();
    let ssim_nv12 = compute_ssim(&nv12, &nv12, w, h, PixelFormat::Nv12).unwrap();
    assert!(psnr_nv12.is_infinite() && psnr_nv12.is_sign_positive());
    assert!((ssim_nv12 - 1.0).abs() < 1e-12);
}

#[test]
fn psnr_matches_analytical_value_for_uniform_luma_error() {
    let w = 32u32;
    let h = 32u32;
    let y_len = (w * h) as usize;
    let total = PixelFormat::Nv12.bytes_per_frame(w, h).unwrap();
    let mut reference = vec![128u8; total];
    let mut candidate = vec![128u8; total];
    for y in &mut reference[..y_len] {
        *y = 100;
    }
    for y in &mut candidate[..y_len] {
        *y = 110; // delta = 10 -> MSE = 100
    }
    let expected_psnr = 10.0 * ((255.0_f64 * 255.0) / 100.0).log10();
    let psnr = compute_psnr(&reference, &candidate, w, h, PixelFormat::Nv12).unwrap();
    assert!(
        (psnr - expected_psnr).abs() < 1e-9,
        "expected {expected_psnr}, got {psnr}"
    );
}

#[test]
fn psnr_and_ssim_degrade_monotonically_with_blur() {
    let frame = generate_text_sharpness_test_frame(160, 96, 0, 0).unwrap();
    let blur_once = box_blur_bgra(&frame.data, 160, 96);
    let blur_twice = box_blur_bgra(&blur_once, 160, 96);

    let psnr_1 = compute_psnr(&frame.data, &blur_once, 160, 96, PixelFormat::Bgra8).unwrap();
    let psnr_2 = compute_psnr(&frame.data, &blur_twice, 160, 96, PixelFormat::Bgra8).unwrap();
    let ssim_1 = compute_ssim(&frame.data, &blur_once, 160, 96, PixelFormat::Bgra8).unwrap();
    let ssim_2 = compute_ssim(&frame.data, &blur_twice, 160, 96, PixelFormat::Bgra8).unwrap();

    assert!(psnr_1.is_finite() && psnr_2.is_finite());
    assert!(
        psnr_1 > psnr_2,
        "stronger blur must reduce PSNR ({psnr_1} vs {psnr_2})"
    );
    assert!(
        ssim_1 < 1.0 && ssim_2 < ssim_1,
        "stronger blur must reduce SSIM ({ssim_1} vs {ssim_2})"
    );
    assert!((-1.0..=1.0).contains(&ssim_1) && (-1.0..=1.0).contains(&ssim_2));
}

#[test]
fn psnr_and_ssim_validate_buffer_sizes_and_dimensions() {
    let err =
        compute_psnr(&[], &[], 16, 16, PixelFormat::Bgra8).expect_err("empty buffers must fail");
    assert!(matches!(err, MediaError::FrameSizeMismatch { .. }));

    let valid = vec![0u8; 16 * 16 * 4];
    let err = compute_ssim(&valid, &valid[..10], 16, 16, PixelFormat::Bgra8)
        .expect_err("mismatched candidate buffer must fail");
    assert!(matches!(err, MediaError::FrameSizeMismatch { .. }));

    let err = compute_psnr(&[0u8; 10], &[0u8; 10], 15, 16, PixelFormat::Nv12)
        .expect_err("odd NV12 width must fail");
    assert!(matches!(err, MediaError::InvalidDimensions { .. }));
}

#[test]
fn text_sharpness_identifies_crisp_vs_blurred_text_and_resists_noise_inflation() {
    let frame = generate_text_sharpness_test_frame(240, 144, 0, 0).unwrap();
    let identical: TextSharpnessMetrics =
        compute_text_sharpness(&frame.data, &frame.data, 240, 144, PixelFormat::Bgra8).unwrap();

    assert!(
        identical.reference_edge_energy > 20.0,
        "text test frame must have strong edge energy, got {}",
        identical.reference_edge_energy
    );
    assert!((identical.candidate_edge_energy - identical.reference_edge_energy).abs() < 1e-9);
    assert!((identical.sharpness_ratio - 1.0).abs() < 1e-9);
    assert!((identical.edge_contrast_retention - 1.0).abs() < 1e-9);

    let blurred = box_blur_bgra(&frame.data, 240, 144);
    let blurred_metrics =
        compute_text_sharpness(&frame.data, &blurred, 240, 144, PixelFormat::Bgra8).unwrap();
    assert!(
        blurred_metrics.sharpness_ratio < 0.75,
        "blurred text should lose edge energy (ratio={})",
        blurred_metrics.sharpness_ratio
    );
    assert!(
        blurred_metrics.edge_contrast_retention < 0.75,
        "blurred text should lose edge contrast retention ({})",
        blurred_metrics.edge_contrast_retention
    );

    // Inject deterministic pseudo-random ringing/speckle noise onto the blurred frame.
    // Raw Sobel edge energy increases, yet edge_contrast_retention must not falsely approach 1.0.
    let mut noisy_blurred = blurred.clone();
    let mut rng_state = 0x1234_5678u32;
    for px in noisy_blurred.as_chunks_mut::<4>().0 {
        rng_state = rng_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let delta: i16 = if (rng_state >> 31) == 0 { 50 } else { -50 };
        for ch in px.iter_mut().take(3) {
            *ch = (i16::from(*ch) + delta).clamp(0, 255) as u8;
        }
    }
    let noisy_metrics =
        compute_text_sharpness(&frame.data, &noisy_blurred, 240, 144, PixelFormat::Bgra8).unwrap();
    assert!(
        noisy_metrics.candidate_edge_energy > blurred_metrics.candidate_edge_energy,
        "noise should inflate raw edge energy ({} vs {})",
        noisy_metrics.candidate_edge_energy,
        blurred_metrics.candidate_edge_energy
    );
    assert!(
        noisy_metrics.edge_contrast_retention >= 0.0
            && noisy_metrics.edge_contrast_retention < 0.80,
        "noise must not falsely inflate edge_contrast_retention ({})",
        noisy_metrics.edge_contrast_retention
    );
}

#[test]
fn text_sharpness_handles_flat_zero_edge_frames_safely() {
    let flat = vec![128u8; 32 * 32 * 4];
    let metrics = compute_text_sharpness(&flat, &flat, 32, 32, PixelFormat::Bgra8).unwrap();
    assert_eq!(metrics.reference_edge_energy, 0.0);
    assert_eq!(metrics.candidate_edge_energy, 0.0);
    assert!(metrics.sharpness_ratio.is_finite());
    assert!((metrics.sharpness_ratio - 1.0).abs() < 1e-12);
    assert!((metrics.edge_contrast_retention - 1.0).abs() < 1e-12);

    // Flat reference vs noisy candidate should remain finite without NaN/inf.
    let mut noisy = flat.clone();
    let mut rng_state = 0xDEAD_BEEFu32;
    for px in noisy.as_chunks_mut::<4>().0 {
        rng_state = rng_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let v = if (rng_state >> 31) == 0 { 200 } else { 50 };
        px[0] = v;
        px[1] = v;
        px[2] = v;
    }
    let flat_vs_noisy = compute_text_sharpness(&flat, &noisy, 32, 32, PixelFormat::Bgra8).unwrap();
    assert!(flat_vs_noisy.candidate_edge_energy > 0.0);
    assert!(flat_vs_noisy.sharpness_ratio.is_finite());
    assert_eq!(flat_vs_noisy.edge_contrast_retention, 0.0);
}

#[test]
fn compare_frame_quality_and_comparability_gate_enforce_thresholds() {
    let reference = generate_text_sharpness_test_frame(240, 144, 0, 0).unwrap();
    let blurred = box_blur_bgra(&reference.data, 240, 144);

    let perfect = compare_frame_quality(
        &reference.data,
        &reference.data,
        240,
        144,
        PixelFormat::Bgra8,
    )
    .unwrap();
    let degraded =
        compare_frame_quality(&reference.data, &blurred, 240, 144, PixelFormat::Bgra8).unwrap();

    let thresholds = QualityComparabilityThresholds::default();
    assert!(
        perfect.is_comparable_to(&perfect, &thresholds),
        "identical perfect reports with infinite PSNR must be comparable"
    );
    assert!(
        perfect.is_comparable_to(&degraded, &thresholds),
        "strictly higher quality candidate must be comparable to baseline"
    );
    assert!(
        !degraded.is_comparable_to(&perfect, &thresholds),
        "blurred candidate must not pass comparability against lossless baseline"
    );

    // Construct explicit baseline vs candidate reports around threshold boundaries.
    let baseline = FrameQualityReport {
        psnr_db: 38.0,
        ssim: 0.96,
        sharpness: TextSharpnessMetrics {
            reference_edge_energy: 80.0,
            candidate_edge_energy: 76.0,
            sharpness_ratio: 0.95,
            edge_contrast_retention: 0.94,
        },
    };
    let within = FrameQualityReport {
        psnr_db: 36.5, // -1.5 dB <= 2.0
        ssim: 0.94,    // -0.02 <= 0.03
        sharpness: TextSharpnessMetrics {
            reference_edge_energy: 80.0,
            candidate_edge_energy: 71.2,
            sharpness_ratio: 0.89, // err 0.11 vs base err 0.05 -> delta 0.06 <= 0.08
            edge_contrast_retention: 0.90,
        },
    };
    assert!(within.is_comparable_to(&baseline, &thresholds));

    let bad_psnr = FrameQualityReport {
        psnr_db: 35.0, // -3.0 dB > 2.0
        ..within
    };
    assert!(!bad_psnr.is_comparable_to(&baseline, &thresholds));

    let bad_ssim = FrameQualityReport {
        ssim: 0.91, // -0.05 > 0.03
        ..within
    };
    assert!(!bad_ssim.is_comparable_to(&baseline, &thresholds));

    let bad_sharpness_blur = FrameQualityReport {
        sharpness: TextSharpnessMetrics {
            sharpness_ratio: 0.80,
            ..within.sharpness
        },
        ..within
    };
    assert!(!bad_sharpness_blur.is_comparable_to(&baseline, &thresholds));

    let bad_sharpness_ringing = FrameQualityReport {
        sharpness: TextSharpnessMetrics {
            sharpness_ratio: 1.20,
            ..within.sharpness
        },
        ..within
    };
    assert!(!bad_sharpness_ringing.is_comparable_to(&baseline, &thresholds));
}

#[test]
fn estimate_frame_motion_distinguishes_static_and_moving_test_frames() {
    let static_a = generate_text_sharpness_test_frame(320, 180, 1, 0).unwrap();
    let static_b = generate_text_sharpness_test_frame(320, 180, 2, 0).unwrap();
    let moving_c = generate_text_sharpness_test_frame(320, 180, 3, 40).unwrap();

    let static_motion =
        estimate_frame_motion(&static_a.data, &static_b.data, 320, 180, PixelFormat::Bgra8)
            .unwrap();
    assert_eq!(static_motion, 0.0);

    let active_motion =
        estimate_frame_motion(&static_b.data, &moving_c.data, 320, 180, PixelFormat::Bgra8)
            .unwrap();
    assert!(
        active_motion > 0.015 && active_motion <= 1.0,
        "moving motion bar must exceed default motion threshold (got {active_motion})"
    );

    // Extreme case: all-black vs all-white -> 1.0.
    let black = vec![0u8; 16 * 16 * 3];
    let white = vec![255u8; 16 * 16 * 3];
    let max_motion = estimate_frame_motion(&black, &white, 16, 16, PixelFormat::Rgb24).unwrap();
    assert!((max_motion - 1.0).abs() < 1e-12);
}
