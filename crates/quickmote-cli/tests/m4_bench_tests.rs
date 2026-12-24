//! TDD integration and unit tests for Milestone M4:
//! - In-process native VideoToolbox wiring in `quickmote-cli` (`build_encoder` / `build_decoder`)
//! - M4 CLI subcommands (`m4-matrix-bench`, `compare-rustdesk`)
//! - M4 isolated benchmark matrix (`clean_baseline`, `packet_loss_isolated`,
//!   `reduced_bandwidth_isolated`, `concurrent_bulk_transfer`)
//! - RustDesk head-to-head comparison evaluator and JSON/text formatters.

#[cfg(target_os = "macos")]
mod native_videotoolbox_wiring {
    use std::time::Instant;

    use quickmote_cli::cli::{DecoderChoice, EncoderChoice};
    use quickmote_cli::runner::{build_decoder, build_encoder};
    use quickmote_media::{
        generate_text_sharpness_test_frame, DecoderBackendKind, EncoderBackendKind, EncoderConfig,
        PixelFormat, VideoDimensions,
    };

    #[test]
    fn build_encoder_and_decoder_prefer_in_process_videotoolbox_on_macos() {
        let dims = VideoDimensions::new(640, 360).expect("valid dimensions");
        let enc_cfg = EncoderConfig {
            dimensions: dims,
            fps: 60,
            bitrate_kbps: 4_000,
            keyframe_interval: 60,
            input_format: PixelFormat::Bgra8,
            vaapi_device: None,
        };

        for (enc_choice, dec_choice) in [
            (EncoderChoice::VideoToolbox, DecoderChoice::VideoToolbox),
            (EncoderChoice::Auto, DecoderChoice::Auto),
        ] {
            let mut built = build_encoder(enc_choice, enc_cfg.clone())
                .expect("native VideoToolbox encoder should initialize on macOS");
            assert_eq!(built.negotiated.backend, EncoderBackendKind::VideoToolbox);
            assert!(
                built.negotiated.reason.contains("in-process"),
                "expected in-process VideoToolbox reason, got: {}",
                built.negotiated.reason
            );
            assert!(
                !built.negotiated.fallback_used,
                "native VideoToolbox should not mark fallback_used"
            );

            let mut decoder = build_decoder(dec_choice, dims)
                .expect("native VideoToolbox decoder should initialize on macOS");
            assert_eq!(decoder.backend(), DecoderBackendKind::VideoToolbox);
            assert!(decoder.is_hardware());

            // Cold frame 0 warms up the VideoToolbox hardware session; it must still complete
            // synchronously 1-in/1-out with zero multi-frame pipe buffering.
            let frame0 = generate_text_sharpness_test_frame(640, 360, 0, 0).expect("test frame 0");
            let packets0 = built
                .encoder
                .encode(&frame0)
                .expect("frame 0 encode should succeed");
            assert_eq!(
                packets0.len(),
                1,
                "in-process VideoToolbox must emit 1 packet immediately without buffering"
            );
            assert!(packets0[0].is_keyframe, "first frame must be a keyframe");

            let decoded0 = decoder
                .decode(&packets0[0])
                .expect("frame 0 decode should succeed");
            assert_eq!(
                decoded0.len(),
                1,
                "in-process VideoToolbox must decode 1 frame immediately without pipe delay"
            );
            assert_eq!(decoded0[0].dimensions, dims);

            // Warm steady-state frame 1 verifies low-latency synchronous round-trip without
            // cold hardware-session initialization jitter under parallel test load.
            let frame1 = generate_text_sharpness_test_frame(640, 360, 1, 16).expect("test frame 1");
            let started = Instant::now();
            let packets1 = built
                .encoder
                .encode(&frame1)
                .expect("frame 1 encode should succeed");
            assert_eq!(packets1.len(), 1);
            let decoded1 = decoder
                .decode(&packets1[0])
                .expect("frame 1 decode should succeed");
            let round_trip_ms = started.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(decoded1.len(), 1);
            assert_eq!(decoded1[0].dimensions, dims);
            assert!(
                round_trip_ms < 100.0,
                "warm steady-state in-process VT round-trip unexpectedly slow: {round_trip_ms:.2} ms"
            );
        }
    }
}

mod cli_and_rustdesk_comparison {
    use std::path::PathBuf;

    use quickmote_cli::cli::{
        help_text, parse_args, CliAction, DecoderChoice, EncoderChoice, OutputFormat,
    };
    use quickmote_cli::error::M2Error;
    use quickmote_cli::m4_bench::{
        compare_quickmote_vs_rustdesk, format_rustdesk_comparison_json,
        format_rustdesk_comparison_text, parse_quickmote_comparison_input_json,
        parse_rustdesk_measurement_json, render_rustdesk_measurement_json,
        rustdesk_measurement_template, QuickmoteComparisonInput, RustDeskConfigRecord,
        RustDeskMeasurement,
    };
    use quickmote_media::{
        FrameQualityReport, QualityComparabilityThresholds, TextSharpnessMetrics,
    };
    use quickmote_probe::sanitize::parse_json;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn sample_quality(psnr_db: f64, ssim: f64, sharpness_ratio: f64) -> FrameQualityReport {
        FrameQualityReport {
            psnr_db,
            ssim,
            sharpness: TextSharpnessMetrics {
                reference_edge_energy: 50.0,
                candidate_edge_energy: 50.0 * sharpness_ratio,
                sharpness_ratio,
                edge_contrast_retention: sharpness_ratio.clamp(0.0, 1.0),
            },
        }
    }

    fn sample_rustdesk(
        latencies: [f64; 3],
        stream: (u32, u32, u32),
        network_path: &str,
        quality: Option<FrameQualityReport>,
    ) -> RustDeskMeasurement {
        let [p50_ms, p95_ms, p99_ms] = latencies;
        let (width, height, fps) = stream;
        RustDeskMeasurement {
            schema_version: 1,
            config: RustDeskConfigRecord {
                app_version: "1.3.8".to_string(),
                codec: "h264".to_string(),
                quality_mode: "balanced".to_string(),
                hardware_encode: true,
                hardware_decode: true,
                network_path: network_path.to_string(),
                width,
                height,
                fps,
                notes: "identical Tailscale direct path".to_string(),
            },
            p50_ms,
            p95_ms,
            p99_ms,
            longest_freeze_ms: p99_ms + 5.0,
            quality,
        }
    }

    fn sample_quickmote(
        latencies: [f64; 3],
        stream: (u32, u32, u32),
        network_path: &str,
        quality: Option<FrameQualityReport>,
    ) -> QuickmoteComparisonInput {
        let [p50_ms, p95_ms, p99_ms] = latencies;
        let (width, height, fps) = stream;
        QuickmoteComparisonInput {
            source_mode: "m4-matrix-bench".to_string(),
            width,
            height,
            fps,
            network_path: network_path.to_string(),
            p50_ms,
            p95_ms,
            p99_ms,
            longest_freeze_ms: p99_ms + 1.0,
            quality,
        }
    }

    #[test]
    fn cli_parses_m4_matrix_bench_defaults_flags_and_errors() {
        let help = help_text();
        for token in [
            "m4-matrix-bench",
            "compare-rustdesk",
            "--loss-pct",
            "--bandwidth-kbps",
            "--template",
            "--quickmote",
            "--rustdesk",
        ] {
            assert!(help.contains(token), "help_text missing `{token}`");
        }

        let default_action = parse_args(&s(&["m4-matrix-bench"])).expect("defaults parse");
        let CliAction::M4MatrixBench(cfg) = default_action else {
            panic!("expected CliAction::M4MatrixBench");
        };
        assert_eq!(cfg.width, 1280);
        assert_eq!(cfg.height, 720);
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.clicks, 10);
        assert_eq!(cfg.encoder, EncoderChoice::Auto);
        assert_eq!(cfg.decoder, DecoderChoice::Auto);
        assert_eq!(cfg.bitrate_kbps, 6000);
        assert!((cfg.loss_pct - 3.0).abs() < f64::EPSILON);
        assert_eq!(cfg.bandwidth_kbps, 2500);
        assert!(!cfg.pace_realtime);
        assert_eq!(cfg.output_format, OutputFormat::Text);

        let custom_action = parse_args(&s(&[
            "m4-matrix-bench",
            "--width",
            "640",
            "--height",
            "360",
            "--fps",
            "30",
            "--clicks",
            "5",
            "--encoder",
            "fake",
            "--decoder",
            "fake",
            "--bitrate-kbps",
            "4000",
            "--loss-pct",
            "5.5",
            "--bandwidth-kbps",
            "1800",
            "--pace-realtime",
            "--json",
        ]))
        .expect("custom flags parse");
        let CliAction::M4MatrixBench(cfg) = custom_action else {
            panic!("expected CliAction::M4MatrixBench");
        };
        assert_eq!(cfg.width, 640);
        assert_eq!(cfg.height, 360);
        assert_eq!(cfg.fps, 30);
        assert_eq!(cfg.clicks, 5);
        assert_eq!(cfg.encoder, EncoderChoice::Fake);
        assert_eq!(cfg.decoder, DecoderChoice::Fake);
        assert_eq!(cfg.bitrate_kbps, 4000);
        assert!((cfg.loss_pct - 5.5).abs() < f64::EPSILON);
        assert_eq!(cfg.bandwidth_kbps, 1800);
        assert!(cfg.pace_realtime);
        assert_eq!(cfg.output_format, OutputFormat::Json);

        // Validation errors
        assert!(matches!(
            parse_args(&s(&["m4-matrix-bench", "--loss-pct", "105"])),
            Err(M2Error::Cli(_))
        ));
        assert!(matches!(
            parse_args(&s(&["m4-matrix-bench", "--loss-pct", "-1"])),
            Err(M2Error::Cli(_))
        ));
        assert!(matches!(
            parse_args(&s(&["m4-matrix-bench", "--bandwidth-kbps", "0"])),
            Err(M2Error::Cli(_))
        ));
        assert!(matches!(
            parse_args(&s(&["m4-matrix-bench", "--text", "--json"])),
            Err(M2Error::Cli(_))
        ));
    }

    #[test]
    fn cli_parses_compare_rustdesk_modes_and_rejects_invalid_combinations() {
        let tpl = parse_args(&s(&["compare-rustdesk", "--template"])).expect("template parses");
        let CliAction::CompareRustDesk(cfg) = tpl else {
            panic!("expected CliAction::CompareRustDesk");
        };
        assert!(cfg.template);
        assert_eq!(cfg.quickmote_path, None);
        assert_eq!(cfg.rustdesk_path, None);

        let cmp = parse_args(&s(&[
            "compare-rustdesk",
            "--quickmote",
            "qm.json",
            "--rustdesk",
            "rd.json",
            "--json",
        ]))
        .expect("compare parses");
        let CliAction::CompareRustDesk(cfg) = cmp else {
            panic!("expected CliAction::CompareRustDesk");
        };
        assert!(!cfg.template);
        assert_eq!(cfg.quickmote_path, Some(PathBuf::from("qm.json")));
        assert_eq!(cfg.rustdesk_path, Some(PathBuf::from("rd.json")));
        assert_eq!(cfg.output_format, OutputFormat::Json);

        // Missing files without --template
        assert!(matches!(
            parse_args(&s(&["compare-rustdesk"])),
            Err(M2Error::Cli(_))
        ));
        assert!(matches!(
            parse_args(&s(&["compare-rustdesk", "--quickmote", "qm.json"])),
            Err(M2Error::Cli(_))
        ));
        assert!(matches!(
            parse_args(&s(&["compare-rustdesk", "--rustdesk", "rd.json"])),
            Err(M2Error::Cli(_))
        ));
        // Conflicting --template with file paths
        assert!(matches!(
            parse_args(&s(&[
                "compare-rustdesk",
                "--template",
                "--quickmote",
                "qm.json"
            ])),
            Err(M2Error::Cli(_))
        ));
    }

    #[test]
    fn rustdesk_template_round_trips_through_json() {
        let tpl = rustdesk_measurement_template();
        let json = render_rustdesk_measurement_json(&tpl);
        parse_json(&json).expect("template JSON must be valid RFC 8259");

        let parsed = parse_rustdesk_measurement_json(&json).expect("template must parse back");
        assert_eq!(parsed.schema_version, tpl.schema_version);
        assert_eq!(parsed.config, tpl.config);
        assert!((parsed.p50_ms - tpl.p50_ms).abs() < 1e-6);
        assert!((parsed.p95_ms - tpl.p95_ms).abs() < 1e-6);
        assert!((parsed.p99_ms - tpl.p99_ms).abs() < 1e-6);
        assert!(parsed.quality.is_some());

        // Malformed JSON or missing required fields must return Cli error
        assert!(parse_rustdesk_measurement_json("{bad").is_err());
        assert!(parse_rustdesk_measurement_json("{\"schema_version\": 1}").is_err());
    }

    #[test]
    fn parses_quickmote_input_from_click_latency_bench_and_m4_matrix_json() {
        let click_json = r#"{
            "schema_version": 1,
            "mode": "click-latency-bench-loopback",
            "width": 1280,
            "height": 720,
            "target_fps": 60,
            "network_path": "tailscale-direct",
            "click_latency": {
                "longest_freeze_ms": 22.5,
                "latency_ms": {
                    "p50_ms": 16.8,
                    "p95_ms": 19.4,
                    "p99_ms": 21.0
                }
            }
        }"#;
        let from_click =
            parse_quickmote_comparison_input_json(click_json).expect("click-latency JSON parses");
        assert_eq!(from_click.width, 1280);
        assert_eq!(from_click.height, 720);
        assert_eq!(from_click.fps, 60);
        assert_eq!(from_click.network_path, "tailscale-direct");
        assert!((from_click.p50_ms - 16.8).abs() < 1e-6);
        assert!((from_click.p95_ms - 19.4).abs() < 1e-6);
        assert!((from_click.p99_ms - 21.0).abs() < 1e-6);
        assert!(from_click.quality.is_none());

        let matrix_json = r#"{
            "schema_version": 1,
            "mode": "m4-matrix-bench",
            "width": 1920,
            "height": 1080,
            "target_fps": 60,
            "network_path": "tailscale-direct",
            "clean_baseline": {
                "click_latency": {
                    "longest_freeze_ms": 19.9,
                    "latency_ms": {
                        "p50_ms": 17.2,
                        "p95_ms": 24.5,
                        "p99_ms": 29.0
                    }
                },
                "quality": {
                    "psnr_db": 41.2,
                    "ssim": 0.982,
                    "reference_edge_energy": 48.0,
                    "candidate_edge_energy": 47.0,
                    "sharpness_ratio": 0.979,
                    "edge_contrast_retention": 0.965
                }
            }
        }"#;
        let from_matrix =
            parse_quickmote_comparison_input_json(matrix_json).expect("m4-matrix JSON parses");
        assert_eq!(from_matrix.width, 1920);
        assert_eq!(from_matrix.height, 1080);
        assert_eq!(from_matrix.fps, 60);
        assert!((from_matrix.p50_ms - 17.2).abs() < 1e-6);
        let q = from_matrix.quality.expect("matrix quality parsed");
        assert!((q.psnr_db - 41.2).abs() < 1e-6);
        assert!((q.ssim - 0.982).abs() < 1e-6);
        assert!((q.sharpness.sharpness_ratio - 0.979).abs() < 1e-6);

        assert!(parse_quickmote_comparison_input_json("not-json").is_err());
        assert!(parse_quickmote_comparison_input_json("{}").is_err());
    }

    #[test]
    fn compare_rustdesk_covers_all_five_verdict_branches_and_formats() {
        let thresholds = QualityComparabilityThresholds::default();

        // 1. PASS: identical conditions, 18 ms vs 48 ms (0.375x <= 0.5x), meets absolute targets,
        // comparable visual quality.
        let pass_report = compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [18.0, 28.0, 40.0],
                (1920, 1080, 60),
                "tailscale-direct",
                Some(sample_quality(40.5, 0.975, 0.96)),
            ),
            &sample_rustdesk(
                [48.0, 65.0, 90.0],
                (1920, 1080, 60),
                "tailscale-direct",
                Some(sample_quality(41.0, 0.980, 0.97)),
            ),
            &thresholds,
        )
        .expect("PASS report");
        assert!(pass_report.conditions_identical);
        assert!(pass_report.condition_mismatches.is_empty());
        assert!((pass_report.median_latency_ratio - 0.375).abs() < 1e-6);
        assert!(pass_report.meets_relative_half_target);
        assert!(pass_report.meets_absolute_p50_target);
        assert!(pass_report.meets_absolute_p95_target);
        assert!(pass_report.meets_absolute_p99_target);
        assert!(pass_report.meets_all_latency_targets);
        assert_eq!(pass_report.quality_comparable, Some(true));
        assert!((pass_report.quickmote_longest_freeze_ms - 41.0).abs() < 1e-6);
        assert!((pass_report.rustdesk_longest_freeze_ms - 95.0).abs() < 1e-6);
        assert!((pass_report.longest_freeze_delta_ms - (-54.0)).abs() < 1e-6);
        assert_eq!(pass_report.verdict, "PASS");

        let json = format_rustdesk_comparison_json(&pass_report);
        let parsed = parse_json(&json).expect("valid JSON");
        assert_eq!(parsed.get("verdict").and_then(|v| v.as_str()), Some("PASS"));
        assert!(parsed.get("longest_freeze_delta_ms").is_some());
        let text = format_rustdesk_comparison_text(&pass_report);
        assert!(text.contains("PASS"));
        assert!(text.contains("0.375"));
        assert!(text.contains("Freeze="));

        // 1b. LATENCY_PASS_QUALITY_UNVERIFIED: meets all latency targets, but quality omitted.
        let latency_only = compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [18.0, 28.0, 40.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &sample_rustdesk(
                [48.0, 65.0, 90.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &thresholds,
        )
        .expect("LATENCY_PASS_QUALITY_UNVERIFIED report");
        assert!(latency_only.meets_all_latency_targets);
        assert_eq!(latency_only.quality_comparable, None);
        assert_eq!(latency_only.verdict, "LATENCY_PASS_QUALITY_UNVERIFIED");

        // Reject invalid RustDesk P95/P99/freeze metrics
        let mut bad_rd = sample_rustdesk(
            [48.0, 65.0, 90.0],
            (1920, 1080, 60),
            "tailscale-direct",
            None,
        );
        bad_rd.p95_ms = -1.0;
        assert!(compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [18.0, 28.0, 40.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None
            ),
            &bad_rd,
            &thresholds,
        )
        .is_err());
        bad_rd.p95_ms = 65.0;
        bad_rd.p99_ms = f64::NAN;
        assert!(compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [18.0, 28.0, 40.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None
            ),
            &bad_rd,
            &thresholds,
        )
        .is_err());

        // 2. RELATIVE_ONLY_MISSES_ABSOLUTE: 80 ms -> 40 ms halves RustDesk (0.50x) but misses
        // absolute P50 < 30 ms target!
        let rel_only = compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [40.0, 48.0, 70.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &sample_rustdesk(
                [80.0, 110.0, 140.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &thresholds,
        )
        .expect("RELATIVE_ONLY report");
        assert!(rel_only.conditions_identical);
        assert!(rel_only.meets_relative_half_target);
        assert!(!rel_only.meets_absolute_p50_target);
        assert!(!rel_only.meets_all_latency_targets);
        assert_eq!(rel_only.verdict, "RELATIVE_ONLY_MISSES_ABSOLUTE");

        // 3. QUALITY_NOT_COMPARABLE: meets all latency targets, but PSNR/SSIM/sharpness regressed
        // beyond comparability thresholds.
        let low_quality = compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [16.0, 22.0, 30.0],
                (1920, 1080, 60),
                "tailscale-direct",
                Some(sample_quality(31.0, 0.85, 0.70)),
            ),
            &sample_rustdesk(
                [50.0, 70.0, 95.0],
                (1920, 1080, 60),
                "tailscale-direct",
                Some(sample_quality(41.0, 0.98, 0.97)),
            ),
            &thresholds,
        )
        .expect("QUALITY_NOT_COMPARABLE report");
        assert!(low_quality.meets_all_latency_targets);
        assert_eq!(low_quality.quality_comparable, Some(false));
        assert_eq!(low_quality.verdict, "QUALITY_NOT_COMPARABLE");

        // 4. CONDITIONS_MISMATCH: resolution, fps, or network path differ.
        let mismatch = compare_quickmote_vs_rustdesk(
            &sample_quickmote([15.0, 20.0, 25.0], (1280, 720, 60), "loopback", None),
            &sample_rustdesk(
                [50.0, 70.0, 95.0],
                (1920, 1080, 30),
                "tailscale-direct",
                None,
            ),
            &thresholds,
        )
        .expect("CONDITIONS_MISMATCH report");
        assert!(!mismatch.conditions_identical);
        assert_eq!(mismatch.condition_mismatches.len(), 3);
        assert_eq!(mismatch.verdict, "CONDITIONS_MISMATCH");

        // 5. FAIL: identical conditions, misses relative 50% target (25 ms vs 35 ms = 0.714x).
        let fail = compare_quickmote_vs_rustdesk(
            &sample_quickmote(
                [25.0, 35.0, 45.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &sample_rustdesk(
                [35.0, 55.0, 75.0],
                (1920, 1080, 60),
                "tailscale-direct",
                None,
            ),
            &thresholds,
        )
        .expect("FAIL report");
        assert!(fail.conditions_identical);
        assert!(!fail.meets_relative_half_target);
        assert!(!fail.meets_all_latency_targets);
        assert_eq!(fail.verdict, "FAIL");
    }
}

mod m4_matrix_runner {
    use quickmote_cli::cli::{DecoderChoice, EncoderChoice, M4MatrixBenchConfig, OutputFormat};
    use quickmote_cli::m4_bench::{
        compare_quickmote_vs_rustdesk, format_m4_matrix_json, format_m4_matrix_text,
        parse_quickmote_comparison_input_json, run_m4_matrix_bench, rustdesk_measurement_template,
    };
    use quickmote_media::QualityComparabilityThresholds;
    use quickmote_probe::sanitize::parse_json;

    #[tokio::test]
    async fn m4_matrix_bench_executes_all_four_isolated_scenarios_and_formats_cleanly() {
        let cfg = M4MatrixBenchConfig {
            width: 320,
            height: 180,
            fps: 60,
            clicks: 4,
            encoder: EncoderChoice::Fake,
            decoder: DecoderChoice::Fake,
            bitrate_kbps: 6000,
            loss_pct: 3.0,
            bandwidth_kbps: 2500,
            pace_realtime: false,
            output_format: OutputFormat::Json,
        };

        let report = run_m4_matrix_bench(&cfg)
            .await
            .expect("m4-matrix-bench with fake codec should succeed");

        assert_eq!(report.schema_version, 1);
        assert_eq!(report.mode, "m4-matrix-bench");
        assert_eq!(report.width, 320);
        assert_eq!(report.height, 180);
        assert_eq!(report.target_fps, 60);
        assert_eq!(report.network_path, "loopback");

        // 1. Clean baseline
        assert_eq!(report.clean_baseline.click_latency.clicks_sent, 4);
        assert_eq!(report.clean_baseline.click_latency.clicks_detected, 4);
        assert_eq!(report.clean_baseline.click_latency.clicks_timed_out, 0);
        assert!(report.clean_baseline.quality.ssim > 0.9);
        assert!(report.clean_baseline.motion_mode_entered);
        assert!(report.clean_baseline.still_sharpness_restored);
        assert!(report.clean_baseline.sharp_refresh_requested);
        assert_eq!(
            report
                .clean_baseline
                .frame_rate_accounting
                .unintended_dropped_frames,
            0
        );

        // 2. Packet loss isolated (unlimited bandwidth)
        assert!(report.packet_loss_isolated.fec_recovered_frames > 0);
        assert_eq!(report.packet_loss_isolated.fec_dropped_frames, 0);
        assert!(report.packet_loss_isolated.datagrams_dropped > 0);
        assert!(report.packet_loss_isolated.effective_loss_pct > 0.0);
        assert!(report.packet_loss_isolated.dropped_frames > 0);
        assert!(report.packet_loss_isolated.keyframe_requests > 0);
        assert!(
            report.packet_loss_isolated.adapted_bitrate_kbps
                < report.packet_loss_isolated.initial_bitrate_kbps
        );

        // 3. Reduced bandwidth isolated (0.0% packet loss)
        assert_eq!(report.reduced_bandwidth_isolated.bandwidth_limit_kbps, 2500);
        assert_eq!(report.reduced_bandwidth_isolated.datagrams_dropped, 0);
        assert!(report.reduced_bandwidth_isolated.total_pacing_wait_ms > 0.0);
        assert!(report.reduced_bandwidth_isolated.adapted_bitrate_kbps <= 2500);
        assert_eq!(
            report
                .reduced_bandwidth_isolated
                .frame_rate_accounting
                .unintended_dropped_frames,
            0
        );
        assert!(
            report
                .reduced_bandwidth_isolated
                .frame_rate_accounting
                .unintended_drop_rate_pct
                .abs()
                < f64::EPSILON
        );

        // 4. Concurrent bulk transfer + input responsiveness
        assert!(report.concurrent_bulk_transfer.bulk_bytes_transferred >= 256 * 1024);
        assert!(report.concurrent_bulk_transfer.input_events_delivered > 0);
        assert_eq!(report.concurrent_bulk_transfer.input_events_lost, 0);
        assert!(report.concurrent_bulk_transfer.throttle_events > 0);
        assert!(
            report.concurrent_bulk_transfer.throttled_rate_kbps
                < report.concurrent_bulk_transfer.initial_rate_kbps
        );

        // JSON formatting, RFC 8259 validity, and cross-compatibility with compare-rustdesk
        let json = format_m4_matrix_json(&report);
        let parsed = parse_json(&json).expect("m4-matrix JSON must be valid RFC 8259");
        assert!(parsed.get("clean_baseline").is_some());
        assert!(parsed.get("packet_loss_isolated").is_some());
        assert!(parsed.get("reduced_bandwidth_isolated").is_some());
        assert!(parsed.get("concurrent_bulk_transfer").is_some());

        let qm_input = parse_quickmote_comparison_input_json(&json)
            .expect("m4-matrix JSON must parse as QuickmoteComparisonInput");
        assert!(qm_input.quality.is_some());

        let mut rd = rustdesk_measurement_template();
        rd.config.width = 320;
        rd.config.height = 180;
        rd.config.fps = 60;
        rd.config.network_path = "loopback".to_string();
        rd.p50_ms = (qm_input.p50_ms * 2.5).max(50.0);
        let cmp = compare_quickmote_vs_rustdesk(
            &qm_input,
            &rd,
            &QualityComparabilityThresholds::default(),
        )
        .expect("compare with m4-matrix input");
        assert!(cmp.conditions_identical);

        let text = format_m4_matrix_text(&report);
        assert!(text.contains("Clean Baseline"));
        assert!(text.contains("Packet Loss"));
        assert!(text.contains("Reduced Bandwidth"));
        assert!(text.contains("Concurrent Bulk Transfer"));
    }
}
