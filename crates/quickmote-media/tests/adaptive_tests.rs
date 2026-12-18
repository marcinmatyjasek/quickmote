use quickmote_media::{
    estimate_frame_motion, generate_text_sharpness_test_frame, AdaptationMode,
    AdaptiveControllerConfig, AdaptiveQualityController, AdaptiveTarget, ChromaSubsampling,
    ContentMode, ContentModeClassifier, FrameRateAccounting, FrameRateAccountingSummary,
    MediaError, NetworkFeedback, PixelFormat, QualityProfile,
};

#[test]
fn adaptive_config_defaults_and_initial_target_are_valid() {
    let config = AdaptiveControllerConfig::default();
    assert_eq!(config.min_bitrate_kbps, 1_500);
    assert_eq!(config.max_bitrate_kbps, 20_000);
    assert_eq!(config.initial_bitrate_kbps, 12_000);
    assert_eq!(config.min_fps, 24);
    assert_eq!(config.max_fps, 60);
    assert!((config.loss_backoff_threshold_pct - 1.0).abs() < 1e-12);
    assert!((config.high_rtt_threshold_ms - 50.0).abs() < 1e-12);
    assert!((config.motion_threshold - 0.015).abs() < 1e-12);
    assert_eq!(config.still_hold_frames, 6);
    config.validate().expect("default config must validate");

    let controller = AdaptiveQualityController::new(config).expect("controller should initialize");
    let initial: AdaptiveTarget = controller.current_target();
    assert_eq!(initial.bitrate_kbps, 12_000);
    assert_eq!(initial.target_fps, 60);
    assert_eq!(initial.mode, AdaptationMode::Normal);
    assert!(!initial.request_sharp_refresh);
    assert_eq!(initial.quality_boost_pct, 100);
}

#[test]
fn adaptive_config_validation_rejects_invalid_bounds() {
    let invalid_cases = [
        AdaptiveControllerConfig {
            min_bitrate_kbps: 0,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            min_bitrate_kbps: 15_000,
            max_bitrate_kbps: 10_000,
            initial_bitrate_kbps: 12_000,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            initial_bitrate_kbps: 500,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            min_fps: 0,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            min_fps: 90,
            max_fps: 60,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            loss_backoff_threshold_pct: 0.0,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            high_rtt_threshold_ms: -5.0,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            motion_threshold: f64::NAN,
            ..AdaptiveControllerConfig::default()
        },
        AdaptiveControllerConfig {
            still_hold_frames: 0,
            ..AdaptiveControllerConfig::default()
        },
    ];

    for bad in invalid_cases {
        let err = AdaptiveQualityController::new(bad).expect_err("invalid config must be rejected");
        assert!(matches!(err, MediaError::InvalidConfig { .. }));
    }

    // Smoke-check NetworkFeedback construction.
    let _fb = NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 12.0,
        estimated_bandwidth_kbps: Some(25_000),
        motion_score: 0.0,
    };
}

#[test]
fn congestion_backoff_reduces_bitrate_first_and_steps_fps_only_near_min_bitrate() {
    let config = AdaptiveControllerConfig::default();
    let mut controller = AdaptiveQualityController::new(config.clone()).unwrap();

    // First packet-loss tick from 12,000 kbps: bitrate backs off, FPS stays 60.
    let loss_fb = NetworkFeedback {
        packet_loss_pct: 3.5,
        rtt_ms: 20.0,
        estimated_bandwidth_kbps: None,
        motion_score: 0.0,
    };
    let t1 = controller.update(&loss_fb);
    assert_eq!(t1.mode, AdaptationMode::CongestionBackoff);
    assert!(
        t1.bitrate_kbps < config.initial_bitrate_kbps,
        "loss must trigger multiplicative bitrate reduction"
    );
    assert_eq!(
        t1.target_fps, config.max_fps,
        "FPS must remain at max_fps while bitrate is well above min_bitrate_kbps"
    );
    assert!(!t1.request_sharp_refresh);

    // Continued severe loss pushes bitrate to min_bitrate_kbps and then steps down FPS cleanly.
    let mut last = t1;
    let mut fps_stepped_down = false;
    for _ in 0..20 {
        let next = controller.update(&loss_fb);
        assert!(next.bitrate_kbps >= config.min_bitrate_kbps);
        assert!(next.target_fps >= config.min_fps);
        if next.target_fps < last.target_fps {
            assert!(
                last.bitrate_kbps <= config.min_bitrate_kbps + (config.min_bitrate_kbps / 4),
                "FPS should step down only once bitrate is near min_bitrate_kbps (was {} kbps)",
                last.bitrate_kbps
            );
            fps_stepped_down = true;
        }
        last = next;
    }
    assert!(
        fps_stepped_down,
        "sustained congestion near min_bitrate must reduce FPS"
    );
    assert_eq!(last.bitrate_kbps, config.min_bitrate_kbps);
    assert_eq!(last.target_fps, config.min_fps);

    // Clean network recovers FPS back to max_fps and additively raises bitrate.
    let clean_fb = NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 14.0,
        estimated_bandwidth_kbps: None,
        motion_score: 0.0,
    };
    let mut prev_bitrate = last.bitrate_kbps;
    for _ in 0..40 {
        let next = controller.update(&clean_fb);
        assert_eq!(next.mode, AdaptationMode::Normal);
        assert!(next.bitrate_kbps >= prev_bitrate);
        assert!(next.bitrate_kbps <= config.max_bitrate_kbps);
        prev_bitrate = next.bitrate_kbps;
    }
    let recovered = controller.current_target();
    assert_eq!(recovered.target_fps, config.max_fps);
    assert_eq!(recovered.bitrate_kbps, config.max_bitrate_kbps);
}

#[test]
fn bandwidth_drop_and_high_rtt_enforce_headroom_cap_and_backoff() {
    let config = AdaptiveControllerConfig::default();
    let mut controller = AdaptiveQualityController::new(config.clone()).unwrap();

    // Bandwidth drops to 6,000 kbps -> headroom cap is 85% = 5,100 kbps.
    let bw_drop = NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 15.0,
        estimated_bandwidth_kbps: Some(6_000),
        motion_score: 0.0,
    };
    let t_bw = controller.update(&bw_drop);
    assert_eq!(t_bw.mode, AdaptationMode::CongestionBackoff);
    assert!(
        t_bw.bitrate_kbps <= 5_100,
        "bitrate must stay within 85% bandwidth headroom, got {}",
        t_bw.bitrate_kbps
    );

    // Subsequent clean ticks with the same 6,000 kbps cap must never exceed 5,100 kbps.
    for _ in 0..10 {
        let t = controller.update(&bw_drop);
        assert!(t.bitrate_kbps <= 5_100);
    }

    // High RTT alone triggers CongestionBackoff.
    let high_rtt = NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 85.0,
        estimated_bandwidth_kbps: Some(25_000),
        motion_score: 0.0,
    };
    let before = controller.current_target().bitrate_kbps;
    let after = controller.update(&high_rtt);
    assert_eq!(after.mode, AdaptationMode::CongestionBackoff);
    assert!(after.bitrate_kbps < before);
}

#[test]
fn motion_to_still_transition_triggers_sharpness_restore_once_using_real_frames() {
    let config = AdaptiveControllerConfig {
        initial_bitrate_kbps: 10_000,
        max_bitrate_kbps: 20_000,
        still_hold_frames: 6,
        ..AdaptiveControllerConfig::default()
    };
    let mut controller = AdaptiveQualityController::new(config.clone()).unwrap();

    // Generate moving frames and compute real inter-frame motion scores.
    let mut prev = generate_text_sharpness_test_frame(320, 180, 0, 0).unwrap();
    let mut motion_target = controller.current_target();
    for step in 1..=3u32 {
        let curr =
            generate_text_sharpness_test_frame(320, 180, u64::from(step), step * 36).unwrap();
        let motion =
            estimate_frame_motion(&prev.data, &curr.data, 320, 180, PixelFormat::Bgra8).unwrap();
        assert!(motion >= config.motion_threshold);

        motion_target = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 10.0,
            estimated_bandwidth_kbps: None,
            motion_score: motion,
        });
        assert_eq!(motion_target.mode, AdaptationMode::MotionSmooth);
        assert_eq!(motion_target.quality_boost_pct, 85);
        assert!(!motion_target.request_sharp_refresh);
        prev = curr;
    }

    // Motion stops (same motion_offset = 108 across subsequent frames).
    for still_tick in 1..config.still_hold_frames {
        let curr =
            generate_text_sharpness_test_frame(320, 180, 10 + u64::from(still_tick), 108).unwrap();
        let motion =
            estimate_frame_motion(&prev.data, &curr.data, 320, 180, PixelFormat::Bgra8).unwrap();
        assert_eq!(motion, 0.0);

        let target = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 10.0,
            estimated_bandwidth_kbps: None,
            motion_score: motion,
        });
        assert_eq!(target.mode, AdaptationMode::MotionSmooth);
        assert!(
            !target.request_sharp_refresh,
            "must not trigger sharp refresh before still_hold_frames ({still_tick})"
        );
        prev = curr;
    }

    // On the 6th consecutive still frame, enter StillSharpnessRestore with one-shot refresh.
    let still_final = generate_text_sharpness_test_frame(320, 180, 20, 108).unwrap();
    let motion =
        estimate_frame_motion(&prev.data, &still_final.data, 320, 180, PixelFormat::Bgra8).unwrap();
    let restore_entry = controller.update(&NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 10.0,
        estimated_bandwidth_kbps: None,
        motion_score: motion,
    });
    assert_eq!(restore_entry.mode, AdaptationMode::StillSharpnessRestore);
    assert!(restore_entry.request_sharp_refresh);
    assert_eq!(restore_entry.quality_boost_pct, 120);
    assert!(
        restore_entry.bitrate_kbps > motion_target.bitrate_kbps,
        "sharpness restore must boost bitrate above motion-smooth ({} vs {})",
        restore_entry.bitrate_kbps,
        motion_target.bitrate_kbps
    );
    assert!(restore_entry.bitrate_kbps <= config.max_bitrate_kbps);

    // Subsequent still frame remains in StillSharpnessRestore without repeating sharp refresh.
    let restore_steady = controller.update(&NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 10.0,
        estimated_bandwidth_kbps: None,
        motion_score: 0.0,
    });
    assert_eq!(restore_steady.mode, AdaptationMode::StillSharpnessRestore);
    assert!(
        !restore_steady.request_sharp_refresh,
        "request_sharp_refresh must fire once on entry only"
    );
}

#[test]
fn brief_pause_resets_still_counter_and_sharpness_boost_respects_bandwidth_cap() {
    let config = AdaptiveControllerConfig {
        initial_bitrate_kbps: 8_000,
        max_bitrate_kbps: 20_000,
        still_hold_frames: 4,
        ..AdaptiveControllerConfig::default()
    };
    let mut controller = AdaptiveQualityController::new(config).unwrap();

    // Enter MotionSmooth.
    let t = controller.update(&NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 10.0,
        estimated_bandwidth_kbps: Some(12_000), // 85% headroom = 10,200 kbps
        motion_score: 0.08,
    });
    assert_eq!(t.mode, AdaptationMode::MotionSmooth);

    // 3 still ticks (< 4) followed by motion -> counter resets, no sharp refresh.
    for _ in 0..3 {
        let s = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 10.0,
            estimated_bandwidth_kbps: Some(12_000),
            motion_score: 0.0,
        });
        assert!(!s.request_sharp_refresh);
        assert_eq!(s.mode, AdaptationMode::MotionSmooth);
    }
    let resumed = controller.update(&NetworkFeedback {
        packet_loss_pct: 0.0,
        rtt_ms: 10.0,
        estimated_bandwidth_kbps: Some(12_000),
        motion_score: 0.05,
    });
    assert_eq!(resumed.mode, AdaptationMode::MotionSmooth);
    assert!(!resumed.request_sharp_refresh);

    // Now 4 consecutive still ticks trigger StillSharpnessRestore capped at 10,200 kbps.
    let mut entry = resumed;
    for _ in 0..4 {
        entry = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 10.0,
            estimated_bandwidth_kbps: Some(12_000),
            motion_score: 0.0,
        });
    }
    assert_eq!(entry.mode, AdaptationMode::StillSharpnessRestore);
    assert!(entry.request_sharp_refresh);
    assert_eq!(entry.quality_boost_pct, 120);
    assert!(
        entry.bitrate_kbps <= 10_200,
        "boosted bitrate must still obey bandwidth headroom cap, got {}",
        entry.bitrate_kbps
    );
}

#[test]
fn frame_rate_accounting_yields_zero_unintended_drop_rate_for_intentional_60_to_30_fps_adaptation()
{
    let mut accounting = FrameRateAccounting::new(60).expect("60 FPS nominal must succeed");
    accounting.record_interval(1_000.0, 30, 30, 0);

    let summary: FrameRateAccountingSummary = accounting.summary();
    assert_eq!(summary.nominal_fps, 60);
    assert_eq!(summary.total_intervals, 1);
    assert_eq!(summary.intentional_adapted_intervals, 1);
    assert!((summary.expected_frames_at_nominal_fps - 60.0).abs() < 1e-9);
    assert!((summary.expected_frames_at_adapted_fps - 30.0).abs() < 1e-9);
    assert!((summary.intentional_fps_reduction_frames - 30.0).abs() < 1e-9);
    assert_eq!(summary.delivered_frames, 30);
    assert_eq!(summary.unintended_dropped_frames, 0);
    assert_eq!(
        summary.unintended_drop_rate_pct, 0.0,
        "intentional FPS reduction must never be counted as unintended frame loss"
    );
    assert!((summary.adapted_delivery_ratio - 1.0).abs() < 1e-9);
}

#[test]
fn frame_rate_accounting_separates_intentional_fps_reduction_from_true_drops() {
    let mut accounting = FrameRateAccounting::new(60).unwrap();
    // 1 second at full nominal 60 FPS, zero drops.
    accounting.record_interval(1_000.0, 60, 60, 0);
    // 1 second intentionally adapted to 30 FPS, with 3 genuine transport drops.
    accounting.record_interval(1_000.0, 30, 27, 3);

    let summary = accounting.summary();
    assert_eq!(summary.total_intervals, 2);
    assert_eq!(summary.intentional_adapted_intervals, 1);
    assert!((summary.expected_frames_at_nominal_fps - 120.0).abs() < 1e-9);
    assert!((summary.expected_frames_at_adapted_fps - 90.0).abs() < 1e-9);
    assert!((summary.intentional_fps_reduction_frames - 30.0).abs() < 1e-9);
    assert_eq!(summary.delivered_frames, 87);
    assert_eq!(summary.unintended_dropped_frames, 3);

    let expected_drop_pct = (3.0 / 90.0) * 100.0;
    assert!(
        (summary.unintended_drop_rate_pct - expected_drop_pct).abs() < 1e-9,
        "expected {expected_drop_pct}%, got {}%",
        summary.unintended_drop_rate_pct
    );
    let expected_delivery_ratio = 87.0 / 90.0;
    assert!((summary.adapted_delivery_ratio - expected_delivery_ratio).abs() < 1e-9);
}

#[test]
fn frame_rate_accounting_validates_nominal_fps_and_handles_empty_window() {
    let err = FrameRateAccounting::new(0).expect_err("zero nominal_fps must fail");
    assert!(matches!(err, MediaError::InvalidConfig { .. }));

    let accounting = FrameRateAccounting::new(60).unwrap();
    let empty = accounting.summary();
    assert_eq!(empty.total_intervals, 0);
    assert_eq!(empty.unintended_drop_rate_pct, 0.0);
    assert_eq!(empty.adapted_delivery_ratio, 0.0);
    assert_eq!(empty.intentional_fps_reduction_frames, 0.0);
}

#[test]
fn quality_profiles_parse_display_defaults_and_generate_valid_adaptive_configs() {
    assert_eq!(QualityProfile::default(), QualityProfile::Auto);

    let all_profiles = [
        (QualityProfile::Auto, "auto", 60, 100, 6),
        (QualityProfile::Coding, "coding", 60, 125, 3),
        (QualityProfile::Balanced, "balanced", 60, 100, 6),
        (
            QualityProfile::UltraLowLatency,
            "ultra-low-latency",
            120,
            80,
            10,
        ),
        (QualityProfile::MaximumQuality, "max-quality", 60, 150, 2),
    ];

    for (profile, expected_str, expected_fps, expected_scale, expected_hold) in all_profiles {
        assert_eq!(profile.as_str(), expected_str);
        assert_eq!(profile.to_string(), expected_str);
        assert_eq!(QualityProfile::parse_str(expected_str), Some(profile));
        assert_eq!(
            QualityProfile::parse_str(&expected_str.to_ascii_uppercase()),
            Some(profile)
        );
        assert_eq!(profile.target_fps(), expected_fps);
        assert_eq!(profile.bitrate_scale_percent(), expected_scale);
        assert_eq!(profile.still_hold_frames(), expected_hold);

        let cfg = profile.to_adaptive_config(12_000, 60);
        cfg.validate()
            .unwrap_or_else(|e| panic!("profile {profile} config must validate: {e}"));
        assert_eq!(cfg.max_fps, 60);
        assert_eq!(cfg.still_hold_frames, expected_hold);
        assert!(cfg.min_bitrate_kbps <= cfg.initial_bitrate_kbps);
        assert!(cfg.initial_bitrate_kbps <= cfg.max_bitrate_kbps);

        // Controller construction must also succeed for every profile.
        let controller = AdaptiveQualityController::new(cfg.clone())
            .expect("controller must accept profile config");
        assert_eq!(
            controller.current_target().bitrate_kbps,
            cfg.initial_bitrate_kbps
        );
    }

    assert_eq!(
        QualityProfile::parse_str("maximum-quality"),
        Some(QualityProfile::MaximumQuality)
    );
    assert_eq!(QualityProfile::parse_str("invalid-profile"), None);

    // Relative ordering of initial bitrates across profiles for the same base bitrate.
    let ull = QualityProfile::UltraLowLatency.to_adaptive_config(20_000, 60);
    let bal = QualityProfile::Balanced.to_adaptive_config(20_000, 60);
    let coding = QualityProfile::Coding.to_adaptive_config(20_000, 60);
    let max_q = QualityProfile::MaximumQuality.to_adaptive_config(20_000, 60);
    assert!(ull.initial_bitrate_kbps < bal.initial_bitrate_kbps);
    assert!(bal.initial_bitrate_kbps < coding.initial_bitrate_kbps);
    assert!(coding.initial_bitrate_kbps < max_q.initial_bitrate_kbps);

    // Edge cases: zero max_fps falls back to profile.target_fps(), low fps clamps min_fps cleanly.
    let zero_fps_cfg = QualityProfile::UltraLowLatency.to_adaptive_config(10_000, 0);
    zero_fps_cfg
        .validate()
        .expect("zero max_fps falls back cleanly");
    assert_eq!(zero_fps_cfg.max_fps, 120);

    let low_fps_cfg = QualityProfile::Coding.to_adaptive_config(500, 15);
    low_fps_cfg
        .validate()
        .expect("low fps and bitrate validate cleanly");
    assert_eq!(low_fps_cfg.max_fps, 15);
    assert!(low_fps_cfg.min_fps <= 15);
}

#[test]
fn chroma_subsampling_defaults_and_strings() {
    assert_eq!(ChromaSubsampling::default(), ChromaSubsampling::Yuv420);
    assert_eq!(ChromaSubsampling::Yuv420.as_str(), "yuv420");
    assert_eq!(ChromaSubsampling::Yuv420.to_string(), "yuv420");
    assert_eq!(
        ChromaSubsampling::Yuv444Experimental.as_str(),
        "yuv444-experimental"
    );
    assert_eq!(
        ChromaSubsampling::Yuv444Experimental.to_string(),
        "yuv444-experimental"
    );
}

#[test]
fn content_mode_defaults_and_string_representations() {
    assert_eq!(ContentMode::default(), ContentMode::Desktop);
    assert_eq!(ContentMode::Desktop.as_str(), "desktop");
    assert_eq!(ContentMode::Desktop.to_string(), "desktop");
    assert_eq!(ContentMode::Motion.as_str(), "motion");
    assert_eq!(ContentMode::Motion.to_string(), "motion");
    assert_eq!(ContentMode::Video.as_str(), "video");
    assert_eq!(ContentMode::Video.to_string(), "video");
}

#[test]
fn content_mode_classifier_transitions_desktop_motion_video_and_back() {
    let mut classifier = ContentModeClassifier::new();
    assert_eq!(classifier.current_mode(), ContentMode::Desktop);

    // Static / sparse small-area edits stay Desktop.
    for _ in 0..8 {
        assert_eq!(classifier.observe(0.005), ContentMode::Desktop);
    }

    // Burst motion for 1..=14 frames classifies as Motion.
    for frame in 1..=14 {
        assert_eq!(
            classifier.observe(0.04),
            ContentMode::Motion,
            "frame {frame} of motion should classify as Motion"
        );
    }

    // 15th consecutive high-motion frame promotes to Video.
    assert_eq!(classifier.observe(0.015), ContentMode::Video);
    assert_eq!(classifier.observe(0.25), ContentMode::Video);

    // Brief low-motion pauses (< 6 frames) hold Video without flickering to Desktop.
    for frame in 1..=5 {
        assert_eq!(
            classifier.observe(0.014),
            ContentMode::Video,
            "still frame {frame} (< 6) should hold Video"
        );
    }

    // 6th consecutive low-motion frame returns to Desktop.
    assert_eq!(classifier.observe(0.0), ContentMode::Desktop);
    assert_eq!(classifier.current_mode(), ContentMode::Desktop);

    // Non-finite inputs are treated safely as 0.0 (still).
    assert_eq!(classifier.observe(0.10), ContentMode::Motion);
    for _ in 0..5 {
        assert_eq!(classifier.observe(f64::NAN), ContentMode::Motion);
    }
    assert_eq!(classifier.observe(f64::INFINITY), ContentMode::Desktop);

    // Reset restores Desktop immediately.
    assert_eq!(classifier.observe(0.20), ContentMode::Motion);
    classifier.reset();
    assert_eq!(classifier.current_mode(), ContentMode::Desktop);
}

#[test]
fn content_mode_classifier_preserves_video_hysteresis_across_brief_still_gaps() {
    let mut classifier = ContentModeClassifier::new();

    // Reach Video after 15 consecutive motion frames.
    for _ in 0..15 {
        classifier.observe(0.05);
    }
    assert_eq!(classifier.current_mode(), ContentMode::Video);

    // 1..=5 low-motion frames followed by resumed motion must remain Video (e.g. 24/30fps at 60Hz).
    for gap_len in 1..=5 {
        for _ in 0..gap_len {
            assert_eq!(
                classifier.observe(0.0),
                ContentMode::Video,
                "still gap of {gap_len} frames must hold Video"
            );
        }
        assert_eq!(
            classifier.observe(0.05),
            ContentMode::Video,
            "resumed motion after {gap_len} still frames must stay Video without demoting to Motion"
        );
    }

    // 6 consecutive low-motion frames return to Desktop.
    for _ in 0..5 {
        assert_eq!(classifier.observe(0.0), ContentMode::Video);
    }
    assert_eq!(classifier.observe(0.0), ContentMode::Desktop);
}
