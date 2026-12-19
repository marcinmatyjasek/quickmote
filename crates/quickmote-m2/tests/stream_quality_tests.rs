//! Real-path streaming quality & transport negotiation integration tests.
//!
//! Exercises production code paths that local synthetic loopback benchmarks previously bypassed:
//! - Resolution-aware automatic bitrate scaling (`recommended_bitrate_kbps` and `explicit_bitrate`).
//! - Lazy `--serve` post-auth QUIC negotiation (`accept_session_or_pair_with_stream_resolver`)
//!   ensuring `Welcome` advertises actual post-capture resolution, codec (HEVC for >4096px),
//!   and hardware encoder backend rather than pre-capture guesses.
//! - Zero GPU/capture wake-up when an untrusted client is rejected by the authorizer.
//! - Distinct `KeyframeRequestReason::ClientBackpressure` wire signaling so client render skips
//!   do not masquerade as network `PacketLoss`.
//! - FFmpeg decoder CLI generation for both H.264 and HEVC streams (Linux client HEVC support).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use quickmote_m2::runner::{FramePacingTracker, LiveHostAbrState, FRAME_STUTTER_THRESHOLD_US};
use quickmote_m2::{
    help_text, negotiation_offer_for_codec, parse_args, recommended_bitrate_kbps, CliAction,
    ResolutionScaleChoice, ViewerTelemetry,
};
use quickmote_media::{
    build_ffmpeg_decoder_args_for_codec, Codec, DecoderBackendKind, DecoderConfig,
    DecoderSelectionPolicy, EncoderBackendKind, PixelFormat, QualityProfile, VideoDimensions,
};
use quickmote_protocol::{
    decode_control_message, encode_control_message, ControlMessage, FeatureFlags,
    FrameReassemblerConfig, KeyframeRequestReason,
};
use quickmote_transport::{
    ClientConnectConfig, ClientVideoSession, HostControlEvent, HostStreamConfig,
    HostTransportStats, IncomingPeerConnectionWithState, NetworkPolicy, QuicVideoServer,
    TransportError, TrustPolicy, VideoStreamParams,
};

#[test]
fn recommended_bitrate_scales_with_resolution_fps_and_codec() {
    let hd_h264 = recommended_bitrate_kbps(1280, 720, 60, Codec::H264);
    let fhd_h264 = recommended_bitrate_kbps(1920, 1080, 60, Codec::H264);
    let qhd_h264 = recommended_bitrate_kbps(2560, 1440, 60, Codec::H264);
    let ultrawide_hevc = recommended_bitrate_kbps(5120, 1440, 60, Codec::Hevc);
    let ultrawide_hevc_120 = recommended_bitrate_kbps(5120, 1440, 120, Codec::Hevc);

    assert!((8_000..=12_000).contains(&hd_h264));
    assert!(fhd_h264 > hd_h264);
    assert!(qhd_h264 > fhd_h264);
    assert!(
        ultrawide_hevc >= 40_000,
        "5120x1440 HEVC @ 60fps should get >= 40 Mbps, got {ultrawide_hevc}"
    );
    assert!(ultrawide_hevc_120 > ultrawide_hevc);

    // Verify CLI flag tracking for explicit_bitrate vs automatic bitrate.
    let parsed_default = parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:0".to_string(),
        "--allow-loopback".to_string(),
    ])
    .expect("default host args should parse");
    match parsed_default {
        CliAction::Host(cfg) => {
            assert!(!cfg.explicit_dimensions);
            assert!(!cfg.explicit_bitrate);
        }
        other => panic!("expected Host action, got {other:?}"),
    }

    let parsed_explicit = parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:0".to_string(),
        "--allow-loopback".to_string(),
        "--bitrate-kbps".to_string(),
        "45000".to_string(),
    ])
    .expect("explicit bitrate host args should parse");
    match parsed_explicit {
        CliAction::Host(cfg) => {
            assert!(cfg.explicit_bitrate);
            assert_eq!(cfg.bitrate_kbps, 45_000);
        }
        other => panic!("expected Host action, got {other:?}"),
    }
}

#[test]
fn ffmpeg_decoder_args_support_both_h264_and_hevc() {
    let dims = VideoDimensions::new(5120, 1440).expect("5120x1440 is valid");
    let cfg = DecoderConfig {
        dimensions: dims,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::AutoHardwareFirst,
    };

    let h264_args =
        build_ffmpeg_decoder_args_for_codec(DecoderBackendKind::VaApi, &cfg, Codec::H264)
            .expect("h264 args");
    assert!(h264_args.windows(2).any(|w| w == ["-f", "h264"]));
    assert!(h264_args.windows(2).any(|w| w == ["-hwaccel", "vaapi"]));

    let hevc_args =
        build_ffmpeg_decoder_args_for_codec(DecoderBackendKind::Nvenc, &cfg, Codec::Hevc)
            .expect("hevc args");
    assert!(hevc_args.windows(2).any(|w| w == ["-f", "hevc"]));
    assert!(hevc_args.windows(2).any(|w| w == ["-hwaccel", "cuda"]));
}

#[test]
fn client_backpressure_keyframe_reason_roundtrips_distinct_from_packet_loss() {
    let bp = ControlMessage::KeyframeRequest {
        reason: KeyframeRequestReason::ClientBackpressure,
        last_good_sequence: Some(42),
    };
    let loss = ControlMessage::KeyframeRequest {
        reason: KeyframeRequestReason::PacketLoss,
        last_good_sequence: Some(42),
    };

    let bp_bytes = encode_control_message(&bp).expect("encode ClientBackpressure");
    let loss_bytes = encode_control_message(&loss).expect("encode PacketLoss");
    assert_ne!(bp_bytes, loss_bytes);

    let decoded = decode_control_message(&bp_bytes).expect("decode ClientBackpressure");
    assert_eq!(decoded, bp);
}

#[tokio::test]
async fn lazy_serve_negotiates_actual_post_capture_params_in_welcome() {
    // Bind server with stale pre-capture placeholder params (720p, SoftwareX264, H264).
    let placeholder_offer = negotiation_offer_for_codec(true, false, Codec::H264);
    let placeholder_video = VideoStreamParams {
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::SoftwareX264,
        hardware_accelerated: false,
    };

    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: placeholder_offer,
            video: placeholder_video,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind loopback QUIC server");
    let addr = server.local_addr().expect("server addr");
    let fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let incoming = server
            .accept_session_or_pair_with_stream_resolver(
                |_peer_fp, _offer| Ok(FeatureFlags::from_bits(u32::MAX)),
                |_fp, _addr, _code, _name| Err("pairing disabled".to_string()),
                |_peer_fp, _client_offer| async move {
                    // Simulate lazy capture starting on a 5120x1440 monitor with NVENC HEVC.
                    let actual_offer = negotiation_offer_for_codec(true, true, Codec::Hevc);
                    let actual_video = VideoStreamParams {
                        width: 5120,
                        height: 1440,
                        fps: 60,
                        encoder_backend: EncoderBackendKind::Nvenc,
                        hardware_accelerated: true,
                    };
                    Ok((actual_offer, actual_video, "nvenc-hevc-session"))
                },
            )
            .await
            .expect("host accept should succeed");

        let IncomingPeerConnectionWithState::Session { mut session, state } = incoming else {
            panic!("expected Session outcome");
        };
        assert_eq!(state, "nvenc-hevc-session");

        // Verify ClientBackpressure keyframe request arrives with the exact reason.
        let evt = session
            .handle_control_once()
            .await
            .expect("receive control event");
        assert_eq!(
            evt,
            HostControlEvent::KeyframeRequested {
                reason: KeyframeRequestReason::ClientBackpressure,
                last_good_sequence: Some(7),
            }
        );
        let _ = session.send_session_end("done").await;
        session.close();
        server.close();
    });

    let client_offer = negotiation_offer_for_codec(true, true, Codec::Hevc);
    let mut client = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: client_offer,
            preferred_width: 5120,
            preferred_height: 1440,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect should succeed");

    // Client MUST see the actual post-capture NVENC HEVC 5120x1440 params, NOT 720p x264!
    assert_eq!(client.negotiated().codec, Codec::Hevc);
    assert_eq!(client.video_params().width, 5120);
    assert_eq!(client.video_params().height, 1440);
    assert_eq!(
        client.video_params().encoder_backend,
        EncoderBackendKind::Nvenc
    );
    assert!(client.video_params().hardware_accelerated);

    client
        .send_keyframe_request(KeyframeRequestReason::ClientBackpressure, Some(7))
        .await
        .expect("send ClientBackpressure keyframe request");

    host_task.await.expect("host task completed");
    client.close();
}

#[tokio::test]
async fn lazy_serve_untrusted_peer_rejected_before_capture_starts() {
    let placeholder_offer = negotiation_offer_for_codec(true, false, Codec::H264);
    let placeholder_video = VideoStreamParams {
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::SoftwareX264,
        hardware_accelerated: false,
    };

    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: placeholder_offer,
            video: placeholder_video,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind loopback QUIC server");
    let addr = server.local_addr().expect("server addr");
    let fp = server.fingerprint();

    let capture_started = Arc::new(AtomicBool::new(false));
    let capture_started_clone = Arc::clone(&capture_started);

    let host_task = tokio::spawn(async move {
        let res: Result<IncomingPeerConnectionWithState<()>, TransportError> = server
            .accept_session_or_pair_with_stream_resolver(
                |_peer_fp, _offer| Err("untrusted device".to_string()),
                |_fp, _addr, _code, _name| Err("pairing disabled".to_string()),
                move |_peer_fp, _client_offer| {
                    capture_started_clone.store(true, Ordering::SeqCst);
                    async move { Err("should never be called".to_string()) }
                },
            )
            .await;
        assert!(matches!(res, Err(TransportError::AccessDenied(_))));
        server.close();
    });

    let client_res = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: negotiation_offer_for_codec(true, false, Codec::H264),
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await;
    assert!(matches!(client_res, Err(TransportError::AccessDenied(_))));

    host_task.await.expect("host task completed");
    assert!(
        !capture_started.load(Ordering::SeqCst),
        "stream_resolver must never run when authorizer rejects an untrusted peer"
    );
}

#[test]
fn host_cli_parses_quality_profile_and_resolution_scale_and_documents_them() {
    let help = help_text();
    assert!(help.contains("--quality-profile"));
    assert!(help.contains("--resolution-scale"));

    // Defaults
    let default_action = parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:0".to_string(),
        "--allow-loopback".to_string(),
    ])
    .expect("default host args parse");
    match default_action {
        CliAction::Host(cfg) => {
            assert_eq!(cfg.quality_profile, QualityProfile::Auto);
            assert_eq!(cfg.resolution_scale, ResolutionScaleChoice::Auto);
        }
        other => panic!("expected Host action, got {other:?}"),
    }

    // All valid --quality-profile values
    for (arg, expected) in [
        ("auto", QualityProfile::Auto),
        ("coding", QualityProfile::Coding),
        ("balanced", QualityProfile::Balanced),
        ("ultra-low-latency", QualityProfile::UltraLowLatency),
        ("max-quality", QualityProfile::MaximumQuality),
    ] {
        let action = parse_args(&[
            "host".to_string(),
            "--bind".to_string(),
            "127.0.0.1:0".to_string(),
            "--allow-loopback".to_string(),
            "--quality-profile".to_string(),
            arg.to_string(),
        ])
        .unwrap_or_else(|err| panic!("--quality-profile {arg} should parse: {err}"));
        match action {
            CliAction::Host(cfg) => assert_eq!(cfg.quality_profile, expected),
            other => panic!("expected Host action, got {other:?}"),
        }
    }

    // Invalid --quality-profile rejected
    let bad_profile = parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:0".to_string(),
        "--allow-loopback".to_string(),
        "--quality-profile".to_string(),
        "cinema".to_string(),
    ]);
    assert!(bad_profile.is_err());

    // All valid --resolution-scale values
    for (arg, expected) in [
        ("auto", ResolutionScaleChoice::Auto),
        ("native", ResolutionScaleChoice::Native),
        ("75", ResolutionScaleChoice::Scale75),
        ("50", ResolutionScaleChoice::Scale50),
    ] {
        assert_eq!(expected.as_str(), arg);
        let action = parse_args(&[
            "host".to_string(),
            "--bind".to_string(),
            "127.0.0.1:0".to_string(),
            "--allow-loopback".to_string(),
            "--resolution-scale".to_string(),
            arg.to_string(),
        ])
        .unwrap_or_else(|err| panic!("--resolution-scale {arg} should parse: {err}"));
        match action {
            CliAction::Host(cfg) => assert_eq!(cfg.resolution_scale, expected),
            other => panic!("expected Host action, got {other:?}"),
        }
    }

    // Invalid --resolution-scale rejected
    let bad_scale = parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:0".to_string(),
        "--allow-loopback".to_string(),
        "--resolution-scale".to_string(),
        "25".to_string(),
    ]);
    assert!(bad_scale.is_err());
}

#[test]
fn resolution_scale_choice_preserves_even_dimensions_at_least_two() {
    assert_eq!(
        ResolutionScaleChoice::default(),
        ResolutionScaleChoice::Auto
    );
    assert_eq!(
        ResolutionScaleChoice::Auto.scale_dimensions(5120, 1440),
        (5120, 1440)
    );
    assert_eq!(
        ResolutionScaleChoice::Native.scale_dimensions(2560, 1440),
        (2560, 1440)
    );
    assert_eq!(
        ResolutionScaleChoice::Scale75.scale_dimensions(5120, 1440),
        (3840, 1080)
    );
    assert_eq!(
        ResolutionScaleChoice::Scale75.scale_dimensions(2560, 1440),
        (1920, 1080)
    );
    assert_eq!(
        ResolutionScaleChoice::Scale50.scale_dimensions(5120, 1440),
        (2560, 720)
    );
    assert_eq!(
        ResolutionScaleChoice::Scale50.scale_dimensions(1920, 1080),
        (960, 540)
    );

    // Odd and tiny dimensions always stay even and >= 2.
    for choice in [
        ResolutionScaleChoice::Auto,
        ResolutionScaleChoice::Native,
        ResolutionScaleChoice::Scale75,
        ResolutionScaleChoice::Scale50,
    ] {
        for (w, h) in [(1, 1), (3, 3), (1001, 501), (1366, 768)] {
            let (sw, sh) = choice.scale_dimensions(w, h);
            assert!(sw >= 2 && sw % 2 == 0, "width {sw} not even >= 2");
            assert!(sh >= 2 && sh % 2 == 0, "height {sh} not even >= 2");
        }
    }
}

#[test]
fn extended_viewer_telemetry_serializes_optional_diagnostics_only_when_present() {
    let mut telemetry = ViewerTelemetry {
        width: 5120,
        height: 1440,
        fps: 60.0,
        codec: "hevc".to_string(),
        decoder_backend: "videotoolbox".to_string(),
        hardware_accelerated: true,
        bitrate_kbps: 48_000.0,
        network_path: "tailscale-direct".to_string(),
        rtt_ms: 4.5,
        dropped_frames: 2,
        capture_p50_ms: 1.8,
        encode_p50_ms: 2.9,
        decode_p50_ms: 1.4,
        render_p50_ms: 0.5,
        status_text: "Streaming".to_string(),
        input_enabled: Some(true),
        input_events_sent: Some(15),
        click_to_display_p50_ms: None,
        encoder_backend: None,
        encoder_hardware_accelerated: None,
        queue_wait_p50_ms: None,
        network_dropped_frames: None,
        render_skipped_frames: None,
        keyframe_requests: None,
        quality_mode: None,
        passthrough_handoff: None,
        dependency_dropped_frames: None,
        frame_interval_p95_ms: None,
        frame_interval_p99_ms: None,
        stutter_count_100ms: None,
        source_pause_count_100ms: None,
        content_mode: None,
        nack_requests_sent: None,
        nack_recovered_frames: None,
        fec_recovered_frames: None,
    };

    let minimal = telemetry.to_json();
    for absent in [
        "encoder_backend",
        "encoder_hardware_accelerated",
        "queue_wait_p50_ms",
        "network_dropped_frames",
        "render_skipped_frames",
        "keyframe_requests",
        "quality_mode",
        "passthrough_handoff",
        "dependency_dropped_frames",
        "frame_interval_p95_ms",
        "frame_interval_p99_ms",
        "stutter_count_100ms",
        "source_pause_count_100ms",
        "content_mode",
        "nack_requests_sent",
        "nack_recovered_frames",
        "fec_recovered_frames",
    ] {
        assert!(
            !minimal.contains(absent),
            "unexpected key `{absent}` in {minimal}"
        );
    }

    telemetry.encoder_backend = Some("nvenc".to_string());
    telemetry.encoder_hardware_accelerated = Some(true);
    telemetry.queue_wait_p50_ms = Some(0.625);
    telemetry.network_dropped_frames = Some(1);
    telemetry.render_skipped_frames = Some(1);
    telemetry.keyframe_requests = Some(3);
    telemetry.quality_mode = Some("coding".to_string());
    telemetry.passthrough_handoff = Some(true);
    telemetry.dependency_dropped_frames = Some(2);
    telemetry.frame_interval_p95_ms = Some(18.5);
    telemetry.frame_interval_p99_ms = Some(33.25);
    telemetry.stutter_count_100ms = Some(1);
    telemetry.source_pause_count_100ms = Some(1);
    telemetry.content_mode = Some("video".to_string());
    telemetry.nack_requests_sent = Some(4);
    telemetry.nack_recovered_frames = Some(2);
    telemetry.fec_recovered_frames = Some(6);

    let full = telemetry.to_json();
    for expected in [
        "\"encoder_backend\":\"nvenc\"",
        "\"encoder_hardware_accelerated\":true",
        "\"queue_wait_p50_ms\":0.625",
        "\"network_dropped_frames\":1",
        "\"render_skipped_frames\":1",
        "\"keyframe_requests\":3",
        "\"quality_mode\":\"coding\"",
        "\"passthrough_handoff\":true",
        "\"dependency_dropped_frames\":2",
        "\"frame_interval_p95_ms\":18.500",
        "\"frame_interval_p99_ms\":33.250",
        "\"stutter_count_100ms\":1",
        "\"source_pause_count_100ms\":1",
        "\"content_mode\":\"video\"",
        "\"nack_requests_sent\":4",
        "\"nack_recovered_frames\":2",
        "\"fec_recovered_frames\":6",
    ] {
        assert!(full.contains(expected), "missing `{expected}` in {full}");
    }
}

#[test]
fn resolution_scale_percent_and_quality_profile_adaptive_configs_match_policy() {
    assert_eq!(ResolutionScaleChoice::Auto.scale_percent(), 100);
    assert_eq!(ResolutionScaleChoice::Native.scale_percent(), 100);
    assert_eq!(ResolutionScaleChoice::Scale75.scale_percent(), 75);
    assert_eq!(ResolutionScaleChoice::Scale50.scale_percent(), 50);

    let max_quality = QualityProfile::MaximumQuality.to_adaptive_config(12_000, 60);
    let coding = QualityProfile::Coding.to_adaptive_config(12_000, 60);
    let auto = QualityProfile::Auto.to_adaptive_config(12_000, 60);
    let ultra_low_latency = QualityProfile::UltraLowLatency.to_adaptive_config(12_000, 60);

    assert!(max_quality.max_bitrate_kbps >= coding.max_bitrate_kbps);
    assert!(coding.max_bitrate_kbps >= auto.max_bitrate_kbps);
    assert!(auto.max_bitrate_kbps >= ultra_low_latency.max_bitrate_kbps);
}

#[test]
fn frame_pacing_tracker_computes_p95_p99_and_stutter_counts() {
    let mut tracker = FramePacingTracker::with_max_samples(100);
    assert_eq!(tracker.percentiles_ms(), (None, None));
    assert_eq!(tracker.stutter_count_100ms(), 0);

    // 94 frames at 16.6 ms, 4 frames at 33.3 ms, 1 frame at 100.0 ms (not > 100ms),
    // and 1 stutter frame at 125.0 ms (> 100ms).
    for _ in 0..94 {
        tracker.record_interval_us(16_600);
    }
    for _ in 0..4 {
        tracker.record_interval_us(33_300);
    }
    tracker.record_interval_us(FRAME_STUTTER_THRESHOLD_US);
    tracker.record_interval_us(125_000);

    let (p95, p99) = tracker.percentiles_ms();
    assert_eq!(p95, Some(33.3));
    assert_eq!(p99, Some(100.0));
    assert_eq!(tracker.p95_ms(), p95);
    assert_eq!(tracker.p99_ms(), p99);
    assert_eq!(tracker.stutter_count_100ms(), 1);

    // Verify Instant-based record_frame computes intervals and increments stutter count.
    let mut live_tracker = FramePacingTracker::new();
    let t0 = Instant::now();
    live_tracker.record_frame(t0);
    assert_eq!(live_tracker.percentiles_ms(), (None, None));
    live_tracker.record_frame(t0 + Duration::from_millis(16));
    live_tracker.record_frame(t0 + Duration::from_millis(140));
    assert_eq!(live_tracker.stutter_count_100ms(), 1);
    assert!(live_tracker.p99_ms().is_some_and(|v| v >= 120.0));
}

#[test]
fn frame_pacing_separates_source_pauses_from_delivery_stalls() {
    let mut pacing = FramePacingTracker::with_max_samples(3);
    let t0 = Instant::now();
    // Independent clock origins. Only compare adjacent deltas on each clock.
    let mut record = |ms, seq, source_ms: u64| {
        pacing.record_sourced_frame(t0 + Duration::from_millis(ms), seq, source_ms * 1000);
    };
    record(0, 0, 80_000);
    record(201, 1, 80_200); // An unchanged desktop emitted nothing for 200 ms.
    record(405, 2, 80_400);
    record(535, 3, 80_416); // Late delivery despite an active source.
    record(735, 5, 80_616); // A frame was lost, even though the two gaps match.
    record(935, 6, 80_000); // A host clock reset is not evidence of idleness.
    record(1_295, 7, 80_200); // A real stall on top of a source pause.
    record(1_395, 8, 80_300); // Exactly 100 ms is not a stall.
    record(1_411, 9, 80_316);
    record(1_427, 10, 80_332);
    // Keep the original inclusive count for old viewers, even after wraparound.
    assert_eq!(pacing.stutter_count_100ms(), 6);
    assert_eq!(pacing.source_pause_count_100ms(), 2);
    assert_eq!(pacing.p99_ms(), Some(100.0));

    // Reproduce a session with many sparse desktop updates, then smooth video.
    let mut session = FramePacingTracker::new();
    let mut us = 0;
    for seq in 0..30_076 {
        if seq > 0 {
            us += if seq <= 1_905 { 200_000 } else { 16_667 };
        }
        session.record_sourced_frame(t0 + Duration::from_micros(us), seq, us);
    }
    assert_eq!(session.stutter_count_100ms(), 1_905);
    assert_eq!(session.source_pause_count_100ms(), 1_905);
    assert_eq!(session.p99_ms(), Some(16.667));
}

#[test]
fn live_host_abr_gentler_backoff_and_cooldown_prevent_rapid_bitrate_collapse() {
    let base_stats = HostTransportStats {
        rtt: Duration::from_millis(10),
        cwnd_bytes: 512_000,
        sent_packets: 0,
        lost_packets: 0,
        congestion_events: 0,
        datagram_send_buffer_space: 2 * 1024 * 1024,
    };
    let mut abr = LiveHostAbrState::new(32_000, base_stats);

    // Tick 1: severe loss (-22% -> 24_960 kbps).
    let s1 = HostTransportStats {
        sent_packets: 100,
        lost_packets: 10,
        congestion_events: 2,
        ..base_stats
    };
    let (prev1, next1, _, _) = abr
        .update(s1, 2)
        .expect("severe loss triggers -22% backoff");
    assert_eq!(prev1, 32_000);
    assert_eq!(next1, 24_960);

    // Tick 2: immediate follow-up congestion tick is suppressed by 1-interval cooldown.
    let s2 = HostTransportStats {
        sent_packets: 200,
        lost_packets: 20,
        congestion_events: 4,
        ..base_stats
    };
    assert!(abr.update(s2, 4).is_none());
    assert_eq!(abr.current_bitrate_kbps(), 24_960);

    // Tick 3: mild loss after cooldown triggers -12% backoff (24_960 * 88 / 100 = 21_964).
    let s3 = HostTransportStats {
        sent_packets: 300,
        lost_packets: 22,
        congestion_events: 5,
        ..base_stats
    };
    let (prev3, next3, _, _) = abr.update(s3, 5).expect("mild loss triggers -12% backoff");
    assert_eq!(prev3, 24_960);
    assert_eq!(next3, (24_960 * 88) / 100);
}
