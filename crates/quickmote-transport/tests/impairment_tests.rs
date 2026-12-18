use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    ButtonState, DropReason, FeatureFlags, FrameReassemblerConfig, InputEvent, InputEventPayload,
    KeyframeRequestReason, MouseButton, NegotiationOffer, PointerPositionDatagram, ProtocolVersion,
    TrafficClass,
};
use quickmote_transport::{
    stream_throttled_bulk_payload, BulkThrottleConfig, BulkTransferThrottle, ClientConnectConfig,
    ClientRecvEvent, ClientVideoSession, DatagramDecision, HostControlEvent, HostInputEvent,
    HostStreamConfig, HostVideoSession, ImpairedDatagramShaper, NetworkImpairmentConfig,
    NetworkPolicy, QuicVideoServer, ResponsivenessSample, TrustPolicy, VideoStreamParams,
};

#[test]
fn network_impairment_config_clean_and_convenience_constructors() {
    let clean = NetworkImpairmentConfig::clean();
    assert_eq!(clean, NetworkImpairmentConfig::default());
    assert!(!clean.is_active());
    assert!(clean.validate().is_ok());

    let loss = NetworkImpairmentConfig::packet_loss_only(2.5, 42);
    assert!(loss.is_active());
    assert_eq!(loss.packet_loss_pct, 2.5);
    assert_eq!(loss.burst_loss_len, 1);
    assert!(loss.drop_fragment_indices.is_empty());
    assert_eq!(loss.bandwidth_limit_kbps, None);
    assert_eq!(loss.added_delay_ms, 0);
    assert_eq!(loss.jitter_ms, 0);
    assert_eq!(loss.seed, 42);
    assert!(loss.validate().is_ok());

    let partial = NetworkImpairmentConfig::partial_frame_loss(vec![0, 3]);
    assert!(partial.is_active());
    assert_eq!(partial.packet_loss_pct, 0.0);
    assert_eq!(partial.drop_fragment_indices, vec![0, 3]);
    assert_eq!(partial.bandwidth_limit_kbps, None);
    assert!(partial.validate().is_ok());

    let bw = NetworkImpairmentConfig::bandwidth_limit_only(4_000);
    assert!(bw.is_active());
    assert_eq!(bw.packet_loss_pct, 0.0);
    assert!(bw.drop_fragment_indices.is_empty());
    assert_eq!(bw.bandwidth_limit_kbps, Some(4_000));
    assert!(bw.validate().is_ok());
}

#[test]
fn network_impairment_config_rejects_invalid_values() {
    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.packet_loss_pct = -0.1;
    assert!(cfg.validate().is_err());
    assert!(ImpairedDatagramShaper::new(cfg).is_err());

    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.packet_loss_pct = 100.1;
    assert!(cfg.validate().is_err());

    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.packet_loss_pct = f64::NAN;
    assert!(cfg.validate().is_err());

    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.burst_loss_len = 0;
    assert!(cfg.validate().is_err());

    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.bandwidth_limit_kbps = Some(0);
    assert!(cfg.validate().is_err());
}

#[test]
fn shaper_clean_config_passes_all_datagrams_with_zero_wait() {
    let mut shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::clean()).expect("valid clean config");
    assert_eq!(shaper.stats().effective_loss_pct(), 0.0);

    for frag_idx in 0..20 {
        let decision = shaper.decide(frag_idx, 1_100, (frag_idx as u64) * 100);
        assert_eq!(
            decision,
            DatagramDecision::Send {
                wait: Duration::ZERO
            }
        );
    }

    let stats = shaper.stats();
    assert_eq!(stats.datagrams_submitted, 20);
    assert_eq!(stats.datagrams_sent, 20);
    assert_eq!(stats.datagrams_dropped, 0);
    assert_eq!(stats.bytes_submitted, 22_000);
    assert_eq!(stats.bytes_sent, 22_000);
    assert_eq!(stats.total_pacing_wait_us, 0);
    assert_eq!(stats.effective_loss_pct(), 0.0);
}

#[test]
fn shaper_partial_frame_loss_drops_exact_fragment_indices_deterministically() {
    let mut shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0, 2]))
            .expect("valid partial loss config");

    for _frame in 0..3 {
        assert_eq!(shaper.decide(0, 1_000, 0), DatagramDecision::Drop);
        assert_eq!(
            shaper.decide(1, 1_000, 0),
            DatagramDecision::Send {
                wait: Duration::ZERO
            }
        );
        assert_eq!(shaper.decide(2, 1_000, 0), DatagramDecision::Drop);
        assert_eq!(
            shaper.decide(3, 1_000, 0),
            DatagramDecision::Send {
                wait: Duration::ZERO
            }
        );
    }

    let stats = shaper.stats();
    assert_eq!(stats.datagrams_submitted, 12);
    assert_eq!(stats.datagrams_sent, 6);
    assert_eq!(stats.datagrams_dropped, 6);
    assert_eq!(stats.bytes_submitted, 12_000);
    assert_eq!(stats.bytes_sent, 6_000);
    assert!((stats.effective_loss_pct() - 50.0).abs() < 1e-9);
}

#[test]
fn shaper_seeded_packet_loss_is_reproducible_and_hits_target_rate() {
    let cfg = NetworkImpairmentConfig::packet_loss_only(10.0, 12_345);
    let mut shaper_a = ImpairedDatagramShaper::new(cfg.clone()).expect("shaper A");
    let mut shaper_b = ImpairedDatagramShaper::new(cfg).expect("shaper B");

    let mut decisions_a = Vec::with_capacity(5_000);
    let mut decisions_b = Vec::with_capacity(5_000);
    for i in 0..5_000 {
        decisions_a.push(shaper_a.decide(i % 4, 1_000, i as u64 * 100));
        decisions_b.push(shaper_b.decide(i % 4, 1_000, i as u64 * 100));
    }

    assert_eq!(decisions_a, decisions_b);
    let loss_pct = shaper_a.stats().effective_loss_pct();
    assert!(
        (7.5..=12.5).contains(&loss_pct),
        "expected ~10% loss, got {loss_pct:.2}%"
    );
    assert_eq!(shaper_a.stats().total_pacing_wait_us, 0);

    // 100% loss drops every single datagram.
    let mut total_loss =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::packet_loss_only(100.0, 0))
            .expect("100% loss");
    for i in 0..100 {
        assert_eq!(total_loss.decide(i, 1_000, 0), DatagramDecision::Drop);
    }
    assert_eq!(total_loss.stats().datagrams_sent, 0);
    assert_eq!(total_loss.stats().effective_loss_pct(), 100.0);
}

#[test]
fn shaper_burst_loss_drops_consecutive_fragments() {
    let mut cfg = NetworkImpairmentConfig::packet_loss_only(15.0, 777);
    cfg.burst_loss_len = 3;
    let mut shaper = ImpairedDatagramShaper::new(cfg).expect("burst shaper");

    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for i in 0..4_000 {
        match shaper.decide(i % 8, 1_000, i as u64 * 100) {
            DatagramDecision::Drop => {
                current_run += 1;
                max_run = max_run.max(current_run);
            }
            DatagramDecision::Send { .. } => {
                if current_run > 0 {
                    assert!(
                        current_run >= 3,
                        "expected burst drops of at least 3, observed run of {current_run}"
                    );
                    current_run = 0;
                }
            }
        }
    }

    assert!(max_run >= 3);
    let loss_pct = shaper.stats().effective_loss_pct();
    assert!(
        (10.0..=20.0).contains(&loss_pct),
        "expected ~15% burst loss, got {loss_pct:.2}%"
    );
}

#[test]
fn shaper_bandwidth_limit_paces_without_dropping_and_matches_target_bitrate() {
    // 1,000 kbps = 1,000,000 bits/sec => 1,000 bytes (8,000 bits) takes 8,000 us.
    let mut shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::bandwidth_limit_only(1_000))
            .expect("bw shaper");

    let mut now_us = 0u64;
    for i in 0..10 {
        match shaper.decide(i, 1_000, now_us) {
            DatagramDecision::Send { wait } => {
                assert_eq!(wait, Duration::from_micros(8_000));
                now_us += wait.as_micros() as u64;
            }
            DatagramDecision::Drop => panic!("bandwidth-only shaper must never drop"),
        }
    }

    let stats = shaper.stats();
    assert_eq!(stats.datagrams_submitted, 10);
    assert_eq!(stats.datagrams_sent, 10);
    assert_eq!(stats.datagrams_dropped, 0);
    assert_eq!(stats.total_pacing_wait_us, 80_000);

    // Sending two packets back-to-back at the same timestamp queues the second behind the first.
    let d1 = shaper.decide(0, 1_000, 100_000);
    let d2 = shaper.decide(1, 1_000, 100_000);
    assert_eq!(
        d1,
        DatagramDecision::Send {
            wait: Duration::from_micros(8_000)
        }
    );
    assert_eq!(
        d2,
        DatagramDecision::Send {
            wait: Duration::from_micros(16_000)
        }
    );
}

#[test]
fn shaper_added_delay_and_deterministic_jitter_are_bounded_and_reproducible() {
    let mut cfg = NetworkImpairmentConfig::clean();
    cfg.added_delay_ms = 12;
    cfg.jitter_ms = 5;
    cfg.seed = 99;

    let mut shaper_a = ImpairedDatagramShaper::new(cfg.clone()).expect("shaper A");
    let mut shaper_b = ImpairedDatagramShaper::new(cfg).expect("shaper B");

    let mut saw_variation = false;
    let mut first_wait = None;
    for i in 0..64 {
        let a = shaper_a.decide(i, 500, i as u64 * 20_000);
        let b = shaper_b.decide(i, 500, i as u64 * 20_000);
        assert_eq!(a, b);
        match a {
            DatagramDecision::Send { wait } => {
                assert!(wait >= Duration::from_millis(12));
                assert!(wait <= Duration::from_millis(17));
                if let Some(prev) = first_wait {
                    if wait != prev {
                        saw_variation = true;
                    }
                } else {
                    first_wait = Some(wait);
                }
            }
            DatagramDecision::Drop => panic!("delay/jitter only must never drop"),
        }
    }
    assert!(saw_variation, "expected deterministic jitter to vary waits");
}

#[test]
fn bulk_throttle_config_defaults_and_validation() {
    let defaults = BulkThrottleConfig::default();
    assert_eq!(defaults.max_rate_kbps, 50_000);
    assert_eq!(defaults.min_rate_kbps, 256);
    assert_eq!(defaults.rtt_threshold_ms, 25.0);
    assert_eq!(defaults.input_latency_threshold_ms, 25.0);
    assert_eq!(defaults.loss_threshold_pct, 0.5);
    assert_eq!(defaults.backoff_factor, 0.5);
    assert_eq!(defaults.recovery_step_kbps, 2_000);
    assert!(defaults.validate().is_ok());

    let invalid_cases = [
        BulkThrottleConfig {
            min_rate_kbps: 0,
            ..defaults
        },
        BulkThrottleConfig {
            max_rate_kbps: 128,
            min_rate_kbps: 256,
            ..defaults
        },
        BulkThrottleConfig {
            rtt_threshold_ms: 0.0,
            ..defaults
        },
        BulkThrottleConfig {
            input_latency_threshold_ms: -1.0,
            ..defaults
        },
        BulkThrottleConfig {
            loss_threshold_pct: 101.0,
            ..defaults
        },
        BulkThrottleConfig {
            backoff_factor: 0.0,
            ..defaults
        },
        BulkThrottleConfig {
            backoff_factor: 1.0,
            ..defaults
        },
        BulkThrottleConfig {
            recovery_step_kbps: 0,
            ..defaults
        },
    ];

    for bad in invalid_cases {
        assert!(bad.validate().is_err(), "expected invalid config: {bad:?}");
        assert!(BulkTransferThrottle::new(bad).is_err());
    }
}

#[test]
fn bulk_transfer_throttle_backs_off_multiplicatively_and_recovers_additively() {
    let cfg = BulkThrottleConfig {
        max_rate_kbps: 10_000,
        min_rate_kbps: 1_000,
        rtt_threshold_ms: 25.0,
        input_latency_threshold_ms: 25.0,
        loss_threshold_pct: 0.5,
        backoff_factor: 0.5,
        recovery_step_kbps: 2_000,
    };
    let mut throttle = BulkTransferThrottle::new(cfg).expect("valid throttle config");
    assert_eq!(throttle.current_rate_kbps(), 10_000);
    assert!(!throttle.is_throttled());
    assert_eq!(throttle.throttle_events(), 0);

    // High RTT triggers multiplicative backoff: 10_000 -> 5_000.
    let rate = throttle.update(&ResponsivenessSample {
        rtt_ms: 35.0,
        input_latency_ms: 10.0,
        packet_loss_pct: 0.0,
    });
    assert_eq!(rate, 5_000);
    assert!(throttle.is_throttled());
    assert_eq!(throttle.throttle_events(), 1);

    // High input latency triggers backoff: 5_000 -> 2_500.
    let rate = throttle.update(&ResponsivenessSample {
        rtt_ms: 10.0,
        input_latency_ms: 40.0,
        packet_loss_pct: 0.0,
    });
    assert_eq!(rate, 2_500);
    assert_eq!(throttle.throttle_events(), 2);

    // High packet loss triggers backoff: 2_500 -> 1_250 -> clamps at 1_000.
    let rate = throttle.update(&ResponsivenessSample {
        rtt_ms: 10.0,
        input_latency_ms: 10.0,
        packet_loss_pct: 1.2,
    });
    assert_eq!(rate, 1_250);
    let rate = throttle.update(&ResponsivenessSample {
        rtt_ms: 10.0,
        input_latency_ms: 10.0,
        packet_loss_pct: 2.0,
    });
    assert_eq!(rate, 1_000);
    assert_eq!(throttle.throttle_events(), 4);

    // Healthy samples additively recover by 2_000 kbps per step up to max_rate_kbps.
    let healthy = ResponsivenessSample {
        rtt_ms: 8.0,
        input_latency_ms: 9.0,
        packet_loss_pct: 0.0,
    };
    assert_eq!(throttle.update(&healthy), 3_000);
    assert!(throttle.is_throttled());
    assert_eq!(throttle.update(&healthy), 5_000);
    assert_eq!(throttle.update(&healthy), 7_000);
    assert_eq!(throttle.update(&healthy), 9_000);
    assert_eq!(throttle.update(&healthy), 10_000);
    assert!(!throttle.is_throttled());
    assert_eq!(throttle.throttle_events(), 4);
}

#[test]
fn bulk_transfer_throttle_chunk_pacing_delay_scales_with_rate() {
    let cfg = BulkThrottleConfig {
        max_rate_kbps: 8_000,
        min_rate_kbps: 1_000,
        backoff_factor: 0.5,
        ..BulkThrottleConfig::default()
    };
    let mut throttle = BulkTransferThrottle::new(cfg).expect("valid throttle");

    assert_eq!(throttle.pacing_delay_for_chunk(0), Duration::ZERO);
    // 1_000 bytes = 8_000 bits at 8_000 kbps => 1_000 us.
    assert_eq!(
        throttle.pacing_delay_for_chunk(1_000),
        Duration::from_micros(1_000)
    );

    // Throttle once: 8_000 -> 4_000 kbps => delay doubles to 2_000 us.
    throttle.update(&ResponsivenessSample {
        rtt_ms: 50.0,
        input_latency_ms: 5.0,
        packet_loss_pct: 0.0,
    });
    assert_eq!(
        throttle.pacing_delay_for_chunk(1_000),
        Duration::from_micros(2_000)
    );
}

fn default_offer(features: FeatureFlags) -> NegotiationOffer {
    NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features,
        codecs: vec![Codec::H264],
        app_version: "0.1.0".to_string(),
    }
}

fn default_video_params() -> VideoStreamParams {
    VideoStreamParams {
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    }
}

fn sample_keyframe_packet(sequence: u64, payload_size: usize) -> EncodedPacket {
    let mut payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
    ];
    while payload.len() < payload_size {
        payload.push((payload.len() % 251) as u8);
    }
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: 1_000 + sequence * 16_666,
        capture_done_us: 2_000 + sequence * 16_666,
        encode_start_us: 2_100 + sequence * 16_666,
        encode_done_us: 4_500 + sequence * 16_666,
        payload,
    }
}

fn sample_pframe_packet(sequence: u64, payload_size: usize) -> EncodedPacket {
    let mut payload = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x24, 0x6c];
    while payload.len() < payload_size {
        payload.push(((payload.len() + sequence as usize) % 241) as u8);
    }
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: false,
        capture_start_us: 1_000 + sequence * 16_666,
        capture_done_us: 2_000 + sequence * 16_666,
        encode_start_us: 2_100 + sequence * 16_666,
        encode_done_us: 4_200 + sequence * 16_666,
        payload,
    }
}

async fn connect_pair(
    features: FeatureFlags,
    reassembler: FrameReassemblerConfig,
) -> (QuicVideoServer, HostVideoSession, ClientVideoSession) {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(features),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind loopback server");
    let server_addr = server.local_addr().expect("server local_addr");
    let fp = server.fingerprint();

    let (host_res, client_res) = tokio::join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server_addr,
            ClientConnectConfig {
                offer: default_offer(features),
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler,
            },
        )
    );

    let host = host_res.expect("host accept_session");
    let client = client_res.expect("client connect");
    (server, host, client)
}

#[tokio::test]
async fn partial_frame_fragment_loss_is_recovered_seamlessly_by_xor_fec() {
    let features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::VIDEO_FEC)
        .union(FeatureFlags::KEYFRAME_REQUEST);
    let (server, host, mut client) =
        connect_pair(features, FrameReassemblerConfig::low_latency()).await;

    assert!(host
        .negotiated()
        .active_features
        .contains(FeatureFlags::VIDEO_FEC));

    // Drop fragment 0 of every multi-fragment frame; XOR FEC parity must recover all frames.
    let mut shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0]))
            .expect("valid partial loss shaper");

    let packets = vec![
        sample_keyframe_packet(1, 4_000), // 4 data frags + 1 parity
        sample_pframe_packet(2, 3_600),   // 4 data frags + 1 parity
        sample_pframe_packet(3, 7_600),   // 7 data frags + 2 interleaved parity
        sample_pframe_packet(4, 2_800),   // 3 data frags + 1 parity
    ];

    for packet in &packets {
        let sent = host
            .send_video_packet_impaired(packet, &mut shaper)
            .await
            .expect("send impaired packet");
        assert!(sent >= 3, "expected remaining fragments + FEC parity sent");
    }

    assert_eq!(shaper.stats().datagrams_dropped, packets.len() as u64);

    for expected in &packets {
        let event = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
            .await
            .expect("recv_next_frame timed out")
            .expect("recv_next_frame ok");
        match event {
            ClientRecvEvent::Frame {
                frame,
                dropped,
                keyframe_requested,
                ..
            } => {
                assert!(
                    dropped.is_empty(),
                    "expected 0 dropped frames, got {dropped:?}"
                );
                assert!(!keyframe_requested);
                assert_eq!(frame.sequence, expected.sequence);
                assert_eq!(frame.is_keyframe, expected.is_keyframe);
                assert_eq!(frame.payload, expected.payload);
            }
            other => panic!("expected recovered Frame, got {other:?}"),
        }
    }

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn severe_loss_exceeding_fec_triggers_incomplete_frame_drop_and_keyframe_request() {
    let features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::VIDEO_FEC)
        .union(FeatureFlags::KEYFRAME_REQUEST);
    let (server, mut host, mut client) =
        connect_pair(features, FrameReassemblerConfig::low_latency()).await;

    // Frame 1: clean keyframe establishes decode baseline.
    let keyframe_1 = sample_keyframe_packet(1, 3_800);
    let mut clean_shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::clean()).expect("clean shaper");
    host.send_video_packet_impaired(&keyframe_1, &mut clean_shaper)
        .await
        .expect("send clean keyframe");

    let first = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("recv keyframe 1 timed out")
        .expect("recv keyframe 1 ok");
    assert!(matches!(
        first,
        ClientRecvEvent::Frame { frame, dropped, .. } if frame.sequence == 1 && dropped.is_empty()
    ));

    // Frame 2: ~48 data fragments + XOR parity. Dropping the first 40 datagrams (leaving > 32
    // unrecoverable data fragments even after block-2 XOR FEC) exceeds both XOR FEC and the
    // 32-fragment selective NACK cap, forcing incomplete-frame expiry and IDR recovery.
    let broken_pframe = sample_pframe_packet(2, 52_000);
    let drop_indices: Vec<usize> = (0..40).collect();
    let mut severe_shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(drop_indices))
            .expect("severe shaper");
    host.send_video_packet_impaired(&broken_pframe, &mut severe_shaper)
        .await
        .expect("send impaired p-frame");
    assert_eq!(severe_shaper.stats().datagrams_dropped, 40);

    // Client runs recv_next_frame concurrently while host awaits the automatic KeyframeRequest.
    let client_task = tokio::spawn(async move {
        let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
            .await
            .expect("recv recovery frame timed out")
            .expect("recv recovery frame ok");
        (client, evt)
    });

    let ctrl = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
        .await
        .expect("host handle_control_once timed out")
        .expect("host handle_control_once ok");
    assert_eq!(
        ctrl,
        HostControlEvent::KeyframeRequested {
            reason: KeyframeRequestReason::PacketLoss,
            last_good_sequence: Some(1),
        }
    );

    // Host immediately responds with a fresh recovery IDR keyframe (seq 3).
    let recovery_idr = sample_keyframe_packet(3, 3_800);
    host.send_video_packet_impaired(&recovery_idr, &mut clean_shaper)
        .await
        .expect("send recovery keyframe");

    let (client, recovery_evt) = client_task.await.expect("client task joined");
    match recovery_evt {
        ClientRecvEvent::Frame {
            frame,
            dropped,
            keyframe_requested,
            ..
        } => {
            assert_eq!(frame.sequence, 3);
            assert!(frame.is_keyframe);
            assert_eq!(frame.payload, recovery_idr.payload);
            assert!(keyframe_requested);
            assert!(
                dropped.contains(&(2, DropReason::IncompleteFrame)),
                "expected (2, IncompleteFrame) in {dropped:?}"
            );
        }
        other => panic!("expected recovery Frame, got {other:?}"),
    }

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn isolated_bandwidth_cap_paces_video_without_packet_loss() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST);
    let (server, host, mut client) =
        connect_pair(features, FrameReassemblerConfig::default()).await;

    // 1_000 kbps = 125 KB/s; sending ~10 KB of datagrams should take ~80 ms with 0 drops.
    let mut shaper =
        ImpairedDatagramShaper::new(NetworkImpairmentConfig::bandwidth_limit_only(1_000))
            .expect("bw shaper");

    let packets = vec![
        sample_keyframe_packet(1, 3_600),
        sample_pframe_packet(2, 3_200),
        sample_pframe_packet(3, 3_200),
    ];

    let started = Instant::now();
    for packet in &packets {
        host.send_video_packet_impaired(packet, &mut shaper)
            .await
            .expect("send bandwidth-limited packet");
    }
    let elapsed = started.elapsed();

    let stats = shaper.stats();
    assert_eq!(stats.datagrams_dropped, 0);
    assert_eq!(stats.datagrams_sent, stats.datagrams_submitted);
    assert_eq!(stats.effective_loss_pct(), 0.0);
    assert!(
        stats.total_pacing_wait_us >= 70_000,
        "expected >= 70 ms cumulative pacing wait, got {} us",
        stats.total_pacing_wait_us
    );
    assert!(
        elapsed >= Duration::from_millis(60),
        "expected measurable wall-clock pacing >= 60 ms, got {elapsed:?}"
    );

    for expected in &packets {
        let event = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
            .await
            .expect("recv_next_frame timed out")
            .expect("recv_next_frame ok");
        match event {
            ClientRecvEvent::Frame { frame, dropped, .. } => {
                assert!(dropped.is_empty());
                assert_eq!(frame.sequence, expected.sequence);
                assert_eq!(frame.payload, expected.payload);
            }
            other => panic!("expected Frame, got {other:?}"),
        }
    }

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn concurrent_low_priority_bulk_transfer_does_not_starve_input_and_throttles_automatically() {
    let bulk_priority = TrafficClass::FileTransfer
        .quic_stream_priority()
        .expect("FileTransfer has stream priority");
    let control_priority = TrafficClass::SessionControl
        .quic_stream_priority()
        .expect("SessionControl has stream priority");
    let input_priority = TrafficClass::InputEvents
        .quic_stream_priority()
        .expect("InputEvents has stream priority");
    assert!(bulk_priority < control_priority);
    assert!(control_priority < input_priority);

    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) =
        connect_pair(features, FrameReassemblerConfig::default()).await;

    let mut host_input_rx = host.take_input_receiver().expect("take host receiver");
    let mut client_input_tx = client.take_input_sender().expect("take client sender");

    let mut bulk_send = host
        .open_bulk_transfer_stream()
        .await
        .expect("open bulk transfer stream");
    assert_eq!(bulk_send.priority().expect("bulk priority"), bulk_priority);

    let bulk_bytes_first = 32 * 1024;
    let bulk_bytes_second = 16 * 1024;
    let total_expected_bulk = (bulk_bytes_first + bulk_bytes_second) as u64;

    // Task 1: Host streams bulk payload in two phases, automatically throttling on degraded responsiveness.
    let bulk_sender_task = tokio::spawn(async move {
        let mut throttle = BulkTransferThrottle::new(BulkThrottleConfig {
            max_rate_kbps: 20_000,
            min_rate_kbps: 1_000,
            rtt_threshold_ms: 25.0,
            input_latency_threshold_ms: 25.0,
            loss_threshold_pct: 0.5,
            backoff_factor: 0.25,
            recovery_step_kbps: 2_000,
        })
        .expect("valid throttle");

        let t0 = Instant::now();
        let written1 =
            stream_throttled_bulk_payload(&mut bulk_send, bulk_bytes_first, 4_096, &mut throttle)
                .await
                .expect("stream unthrottled bulk batch");
        let dur_fast = t0.elapsed();

        // Responsiveness degrades -> throttle cuts bulk bitrate sharply (20_000 -> 5_000 -> 1_250 kbps).
        throttle.update(&ResponsivenessSample {
            rtt_ms: 42.0,
            input_latency_ms: 38.0,
            packet_loss_pct: 0.0,
        });
        throttle.update(&ResponsivenessSample {
            rtt_ms: 45.0,
            input_latency_ms: 40.0,
            packet_loss_pct: 1.0,
        });
        assert!(throttle.is_throttled());
        assert_eq!(throttle.throttle_events(), 2);
        assert_eq!(throttle.current_rate_kbps(), 1_250);

        let t1 = Instant::now();
        let written2 =
            stream_throttled_bulk_payload(&mut bulk_send, bulk_bytes_second, 4_096, &mut throttle)
                .await
                .expect("stream throttled bulk batch");
        let dur_throttled = t1.elapsed();

        bulk_send.finish().expect("finish bulk stream");
        (written1 + written2, dur_fast, dur_throttled, throttle)
    });

    // Task 2: Host receives high-priority pointer datagrams + reliable input events concurrently.
    let host_input_task = tokio::spawn(async move {
        let mut pointers = Vec::new();
        let mut events = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), host_input_rx.recv_input())
                .await
                .expect("host recv_input timeout")
                .expect("host recv_input ok")
            {
                HostInputEvent::Pointer(pos) => pointers.push(pos),
                HostInputEvent::Event(ev) => events.push(ev),
                HostInputEvent::Closed { .. } => break,
            }
        }
        (pointers, events)
    });

    // Task 3: Client sends pointer datagrams + reliable discrete input events concurrently.
    let expected_events: Vec<InputEvent> = (1u64..=12)
        .map(|seq| InputEvent {
            sequence: seq,
            client_ts_us: seq * 1_000,
            payload: InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: if seq % 2 == 1 {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
                x_norm: (seq as u16) * 4_000,
                y_norm: (seq as u16) * 3_000,
            },
        })
        .collect();
    let events_to_send = expected_events.clone();

    let client_input_task = tokio::spawn(async move {
        let input_start = Instant::now();
        for seq in 1u64..=12 {
            client_input_tx
                .send_pointer_position(PointerPositionDatagram {
                    sequence: seq,
                    x_norm: (seq as u16) * 4_000,
                    y_norm: (seq as u16) * 3_000,
                    client_ts_us: seq * 1_000,
                })
                .expect("send pointer");
            client_input_tx
                .send_input_event(&events_to_send[(seq - 1) as usize])
                .await
                .expect("send input event");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let elapsed = input_start.elapsed();
        tokio::time::sleep(Duration::from_millis(20)).await;
        client_input_tx.finish();
        elapsed
    });

    // Current task: Client accepts and drains the host-initiated low-priority bulk stream.
    let mut bulk_recv =
        tokio::time::timeout(Duration::from_secs(5), client.accept_bulk_transfer_stream())
            .await
            .expect("accept bulk stream timed out")
            .expect("accept bulk stream ok");

    let received_bulk =
        tokio::time::timeout(Duration::from_secs(5), bulk_recv.read_to_end(256 * 1024))
            .await
            .expect("read bulk stream timed out")
            .expect("read bulk stream ok");

    let (written_total, dur_fast, dur_throttled, throttle) =
        bulk_sender_task.await.expect("bulk sender task");
    let input_elapsed = client_input_task.await.expect("client input task");
    let (received_pointers, received_events) = host_input_task.await.expect("host input task");

    assert_eq!(written_total, total_expected_bulk);
    assert_eq!(received_bulk.len() as u64, total_expected_bulk);
    assert!(
        dur_throttled > dur_fast,
        "expected throttled batch ({dur_throttled:?}) to pace slower than unthrottled batch ({dur_fast:?})"
    );
    assert!(throttle.is_throttled());
    assert_eq!(received_events, expected_events);
    assert_eq!(received_pointers.len(), 12);
    assert!(received_pointers
        .windows(2)
        .all(|w| w[0].sequence < w[1].sequence));
    assert!(
        input_elapsed < Duration::from_secs(2),
        "input control should complete with low latency despite concurrent bulk transfer: {input_elapsed:?}"
    );

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn stream_throttled_bulk_payload_handles_zero_bytes_and_rejects_zero_chunk_size() {
    let features = FeatureFlags::VIDEO_H264;
    let (server, host, client) = connect_pair(features, FrameReassemblerConfig::default()).await;

    let mut bulk_send = host
        .open_bulk_transfer_stream()
        .await
        .expect("open bulk transfer stream");
    let mut throttle =
        BulkTransferThrottle::new(BulkThrottleConfig::default()).expect("default throttle");

    // Zero total bytes is a no-op returning 0.
    let zero = stream_throttled_bulk_payload(&mut bulk_send, 0, 1_024, &mut throttle)
        .await
        .expect("zero bytes succeeds");
    assert_eq!(zero, 0);

    // Non-zero total bytes with zero chunk_bytes returns an error.
    let err = stream_throttled_bulk_payload(&mut bulk_send, 1_024, 0, &mut throttle)
        .await
        .expect_err("zero chunk_bytes must fail");
    assert!(matches!(err, quickmote_transport::TransportError::Io(_)));

    bulk_send.finish().expect("finish empty bulk stream");
    let mut bulk_recv =
        tokio::time::timeout(Duration::from_secs(3), client.accept_bulk_transfer_stream())
            .await
            .expect("accept bulk stream timed out")
            .expect("accept bulk stream ok");
    let received = bulk_recv
        .read_to_end(1_024)
        .await
        .expect("read empty bulk stream");
    assert!(received.is_empty());

    client.close();
    host.close();
    server.close();
}
