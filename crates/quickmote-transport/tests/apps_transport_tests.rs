use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    decode_audio_datagram, decode_window_pointer_datagram, fragment_encoded_packet,
    fragment_window_packet, parse_window_video_datagram, AudioDatagram, ControlMessage,
    FeatureFlags, FrameReassemblerConfig, KeyframeRequestReason, MultiWindowReassembler,
    NegotiationOffer, ProtocolError, ProtocolVersion, StreamPreamble, TlvField, WindowFrameMeta,
    WindowPointerDatagram, WindowPointerMode, TLV_FLAG_CRITICAL,
};
use quickmote_transport::{
    accept_prefixed_uni_stream, open_prefixed_uni_stream, AdaptiveBulkSnapshot,
    AdaptiveBulkThrottle, AdaptiveBulkThrottleConfig, BulkThrottleConfig, ClientConnectConfig,
    ClientRecvEvent, ClientVideoSession, ConcurrencyGate, ConcurrentServerLimits, HostControlEvent,
    HostStreamConfig, NetworkPolicy, QuicVideoServer, RetransmitCache, TransportError, TrustPolicy,
    VideoStreamParams,
};

fn offer_with(
    min: ProtocolVersion,
    max: ProtocolVersion,
    features: FeatureFlags,
) -> NegotiationOffer {
    NegotiationOffer {
        min_version: min,
        max_version: max,
        features,
        codecs: vec![Codec::H264],
        app_version: "0.2.0".to_string(),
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
        payload.push(((payload.len() + sequence as usize) % 251) as u8);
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

fn sample_window_meta(window_id: u32, generation: u32) -> WindowFrameMeta {
    WindowFrameMeta {
        window_id,
        generation,
        encoded_w: 1024,
        encoded_h: 768,
        content_w: 1000,
        content_h: 750,
        scale_fp: 256,
        geometry_epoch: 1,
    }
}

fn v1_1_features() -> FeatureFlags {
    FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::INPUT_CONTROL)
        .union(FeatureFlags::APPS_SESSION)
        .union(FeatureFlags::WINDOW_MULTIPLEX)
        .union(FeatureFlags::APP_AUDIO)
        .union(FeatureFlags::RELATIVE_POINTER)
}

#[test]
fn concurrency_gate_enforces_handshake_and_connection_bounds_and_releases_on_drop() {
    let defaults = ConcurrentServerLimits::default();
    assert_eq!(defaults.max_concurrent_connections, 32);
    assert_eq!(defaults.max_pending_handshakes, 16);

    let limits = ConcurrentServerLimits {
        max_concurrent_connections: 3,
        max_pending_handshakes: 2,
    };
    let gate = ConcurrencyGate::new(limits);
    assert_eq!(gate.limits(), limits);
    assert_eq!(gate.available_handshake_permits(), 2);
    assert_eq!(gate.available_connection_permits(), 3);

    let hs1 = gate
        .try_acquire_handshake()
        .expect("first handshake permit");
    let hs2 = gate
        .try_acquire_handshake()
        .expect("second handshake permit");
    assert!(
        gate.try_acquire_handshake().is_none(),
        "must reject handshake above max_pending_handshakes"
    );
    assert_eq!(gate.active_handshakes(), 2);

    // Dropping one handshake permit immediately restores capacity.
    drop(hs1);
    assert_eq!(gate.available_handshake_permits(), 1);
    let hs3 = gate
        .try_acquire_handshake()
        .expect("handshake permit released on drop");
    assert!(gate.try_acquire_handshake().is_none());
    drop(hs2);
    drop(hs3);
    assert_eq!(gate.available_handshake_permits(), 2);

    // Connection permits are tracked independently from handshakes.
    let c1 = gate.try_acquire_connection().expect("conn 1");
    let c2 = gate.try_acquire_connection().expect("conn 2");
    let c3 = gate.try_acquire_connection().expect("conn 3");
    assert!(
        gate.try_acquire_connection().is_none(),
        "must reject connection above max_concurrent_connections"
    );
    assert_eq!(gate.active_connections(), 3);
    // Handshake permits remain available even when connection slots are saturated.
    assert!(gate.try_acquire_handshake().is_some());

    drop(c1);
    drop(c2);
    assert_eq!(gate.available_connection_permits(), 2);
    drop(c3);
    assert_eq!(gate.available_connection_permits(), 3);
}

#[test]
fn retransmit_cache_serves_multi_window_nacks_independently_with_zero_copy_arc_bytes() {
    let mut cache = RetransmitCache::with_capacity(8);
    assert!(cache.is_empty());

    let pkt_desktop = sample_keyframe_packet(10, 3_600);
    let desktop_frags: Vec<Arc<Bytes>> = fragment_encoded_packet(&pkt_desktop, 1_100)
        .expect("fragment v1.0 desktop packet")
        .into_iter()
        .map(|v| Arc::new(Bytes::from(v)))
        .collect();
    assert!(desktop_frags.len() >= 3);

    let meta_w1 = sample_window_meta(101, 1);
    let pkt_w1 = sample_keyframe_packet(10, 3_600);
    let w1_frags: Vec<Arc<Bytes>> = fragment_window_packet(&meta_w1, &pkt_w1, 1_100)
        .expect("fragment window 101 packet")
        .into_iter()
        .map(|v| Arc::new(Bytes::from(v)))
        .collect();
    assert!(w1_frags.len() >= 3);

    let meta_w2 = sample_window_meta(202, 2);
    let pkt_w2 = sample_keyframe_packet(10, 4_200);
    let w2_frags: Vec<Arc<Bytes>> = fragment_window_packet(&meta_w2, &pkt_w2, 1_100)
        .expect("fragment window 202 packet")
        .into_iter()
        .map(|v| Arc::new(Bytes::from(v)))
        .collect();
    assert!(w2_frags.len() >= 4);

    // Same frame_seq=10 cached under window_id=0 (legacy v1.0), 101, and 202 independently.
    cache.insert_frame(0, 10, &desktop_frags);
    cache.insert_frame(101, 10, &w1_frags);
    cache.insert_frame(202, 10, &w2_frags);
    assert_eq!(cache.len(), 3);

    let fetched_desktop = cache.get_fragments(0, 10, &[0, 2, 0]);
    assert_eq!(fetched_desktop.len(), 2, "duplicate indices deduplicated");
    assert!(Arc::ptr_eq(&fetched_desktop[0], &desktop_frags[0]));
    assert!(Arc::ptr_eq(&fetched_desktop[1], &desktop_frags[2]));

    let fetched_w1 = cache.get_fragments(101, 10, &[1]);
    assert_eq!(fetched_w1.len(), 1);
    assert!(Arc::ptr_eq(&fetched_w1[0], &w1_frags[1]));
    let (hdr_w1, _) = parse_window_video_datagram(&fetched_w1[0]).expect("valid ch=3 w1 datagram");
    assert_eq!(hdr_w1.window_id, 101);
    assert_eq!(hdr_w1.frag_idx, 1);

    let fetched_w2 = cache.get_fragments(202, 10, &[0, 3]);
    assert_eq!(fetched_w2.len(), 2);
    assert!(Arc::ptr_eq(&fetched_w2[0], &w2_frags[0]));
    assert!(Arc::ptr_eq(&fetched_w2[1], &w2_frags[3]));
    let (hdr_w2, _) = parse_window_video_datagram(&fetched_w2[1]).expect("valid ch=3 w2 datagram");
    assert_eq!(hdr_w2.window_id, 202);
    assert_eq!(hdr_w2.frag_idx, 3);

    // Non-existent window returns empty without colliding with other windows' frame_seq=10.
    assert!(cache.get_fragments(999, 10, &[0]).is_empty());
}

#[test]
fn adaptive_bulk_throttle_backs_off_under_low_buffer_headroom_and_input_bursts() {
    let config = AdaptiveBulkThrottleConfig {
        base: BulkThrottleConfig {
            max_rate_kbps: 40_000,
            min_rate_kbps: 500,
            rtt_threshold_ms: 25.0,
            input_latency_threshold_ms: 20.0,
            loss_threshold_pct: 0.5,
            backoff_factor: 0.5,
            recovery_step_kbps: 2_000,
        },
        send_buffer_low_water_bytes: 256 * 1024,
        pressure_yield_delay: Duration::from_millis(5),
    };
    let mut throttle = AdaptiveBulkThrottle::new(config).expect("valid config");
    assert_eq!(throttle.current_rate_kbps(), 40_000);
    assert!(!throttle.is_throttled());
    assert!(!throttle.should_yield());

    let healthy = AdaptiveBulkSnapshot {
        rtt: Duration::from_millis(5),
        input_latency_ms: 4.0,
        packet_loss_pct: 0.0,
        datagram_send_buffer_space: 1024 * 1024,
        interactive_input_burst: false,
    };
    assert_eq!(throttle.observe(&healthy), 40_000);
    assert!(!throttle.should_yield());
    let base_delay = throttle.pacing_delay_for_chunk(16_384);

    // 1. Low send-buffer headroom triggers multiplicative backoff and extra yield delay.
    let low_buf = AdaptiveBulkSnapshot {
        datagram_send_buffer_space: 64 * 1024,
        ..healthy
    };
    let after_low_buf = throttle.observe(&low_buf);
    assert_eq!(after_low_buf, 20_000);
    assert!(throttle.is_throttled());
    assert!(throttle.should_yield());
    assert!(throttle.pacing_delay_for_chunk(16_384) > base_delay);

    // 2. Active interactive input burst flag triggers further backoff even when buffer recovers.
    throttle.set_interactive_input_burst(true);
    let after_burst = throttle.observe(&healthy);
    assert_eq!(after_burst, 10_000);
    assert!(throttle.should_yield());
    assert!(throttle.pressure_events() >= 2);

    // 3. RTT spike also backs off.
    throttle.set_interactive_input_burst(false);
    let rtt_spike = AdaptiveBulkSnapshot {
        rtt: Duration::from_millis(80),
        ..healthy
    };
    let after_rtt = throttle.observe(&rtt_spike);
    assert_eq!(after_rtt, 5_000);
    assert!(throttle.should_yield());

    // 4. Healthy samples additively recover rate and clear yield flag.
    let after_recovery = throttle.observe(&healthy);
    assert_eq!(after_recovery, 7_000);
    assert!(!throttle.should_yield());
}

#[tokio::test]
async fn v1_1_loopback_exchanges_apps_envelope_channels_3_4_5_and_prefixed_catalog_without_stalling_control(
) {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind v1.1 server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let host_tlvs = vec![
        TlvField {
            tag: 0x0101,
            flags: TLV_FLAG_CRITICAL,
            value: b"window-list".to_vec(),
        },
        TlvField {
            tag: 0x0202,
            flags: 0,
            value: vec![1, 2, 3, 4],
        },
    ];
    let client_tlvs = vec![TlvField {
        tag: 0x0303,
        flags: 0,
        value: b"launch-app".to_vec(),
    }];
    let window_meta = sample_window_meta(42, 3);
    let window_pkt = sample_keyframe_packet(7, 3_200);
    let audio_dgram = AudioDatagram {
        stream_id: 9,
        window_id: 42,
        sequence: 100,
        sample_rate_hz: 48_000,
        channels: 2,
        payload: vec![0xAA; 240],
    };
    let pointer_dgram = WindowPointerDatagram {
        window_id: 42,
        generation: 3,
        geometry_epoch: 1,
        mode: WindowPointerMode::Relative,
        x_or_dx: -12,
        y_or_dy: 27,
        sequence: 55,
        client_ts_us: 987_654,
    };
    let catalog_payload = vec![0x5Au8; 64 * 1024];

    let expected_host_tlvs = host_tlvs.clone();
    let expected_client_tlvs = client_tlvs.clone();
    let expected_window_pkt = window_pkt.clone();
    let expected_audio = audio_dgram.clone();
    let expected_catalog = catalog_payload.clone();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept v1.1 session");
        assert_eq!(host.negotiated().version, ProtocolVersion::V1_1);
        assert!(host.negotiated().version.supports_apps());

        // 1) Send AppsEnvelope from host -> client.
        host.send_apps_envelope(host_tlvs)
            .await
            .expect("host send_apps_envelope");

        // 2) Receive AppsEnvelope from client -> host via handle_control_once -> Other(...).
        let evt = host
            .handle_control_once()
            .await
            .expect("handle client AppsEnvelope");
        assert_eq!(
            evt,
            HostControlEvent::Other(ControlMessage::AppsEnvelope {
                version: 1,
                tlvs: expected_client_tlvs,
            })
        );

        // 3) Open a low-priority prefixed catalog stream concurrently while servicing Ping & Nack.
        let catalog_conn = host.connection().clone();
        let catalog_writer = tokio::spawn(async move {
            let mut send =
                open_prefixed_uni_stream(&catalog_conn, StreamPreamble::CatalogLowPriority)
                    .await
                    .expect("open catalog uni stream");
            send.write_all(&catalog_payload)
                .await
                .expect("write catalog bytes");
            send.finish().expect("finish catalog stream");
        });

        // 4) Send ch=3 window video packet (multi-fragment, cached under (42, 7)) and ch=5 audio.
        let sent_frags = host
            .send_window_video_packet(window_meta, &window_pkt)
            .expect("send ch=3 window video");
        assert!(sent_frags >= 3);
        host.send_audio_datagram(&audio_dgram)
            .expect("send ch=5 audio");

        // 5) Receive ch=4 window pointer datagram from client.
        let ptr_bytes = tokio::time::timeout(Duration::from_secs(3), host.recv_datagram())
            .await
            .expect("receive pointer datagram in time")
            .expect("recv_datagram ok");
        let decoded_ptr = decode_window_pointer_datagram(&ptr_bytes).expect("decode ch=4 pointer");
        assert_eq!(decoded_ptr, pointer_dgram);

        // 6) Handle WindowNack (retransmits from RetransmitCache under (42, 7)) and Ping promptly.
        let wnack_evt = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("handle WindowNack promptly")
            .expect("WindowNack ok");
        assert_eq!(
            wnack_evt,
            HostControlEvent::Other(ControlMessage::WindowNack {
                window_id: 42,
                frame_seq: 7,
                missing_fragments: vec![0, 1],
            })
        );

        let ping_evt = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("handle Ping promptly")
            .expect("Ping ok");
        assert_eq!(ping_evt, HostControlEvent::PingReplied { probe_id: 777 });

        catalog_writer.await.expect("catalog writer join");
        host.send_session_end("v1.1 test complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(25)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("client connect v1.1");
    assert_eq!(client.negotiated().version, ProtocolVersion::V1_1);

    // 1) Receive host AppsEnvelope.
    let msg = client
        .recv_control_message()
        .await
        .expect("recv host AppsEnvelope");
    assert_eq!(
        msg,
        ControlMessage::AppsEnvelope {
            version: 1,
            tlvs: expected_host_tlvs,
        }
    );

    // 2) Send client AppsEnvelope.
    client
        .send_apps_envelope(client_tlvs)
        .await
        .expect("client send_apps_envelope");

    // 3) Accept low-priority prefixed catalog stream off the main control stream.
    let (preamble, mut catalog_recv) = tokio::time::timeout(
        Duration::from_secs(3),
        accept_prefixed_uni_stream(client.connection()),
    )
    .await
    .expect("accept catalog stream in time")
    .expect("valid catalog preamble");
    assert_eq!(preamble, StreamPreamble::CatalogLowPriority);
    let catalog_reader = tokio::spawn(async move {
        catalog_recv
            .read_to_end(256 * 1024)
            .await
            .expect("read catalog bytes")
    });

    // 4) Send ch=4 window pointer datagram to host.
    client
        .send_window_pointer(&pointer_dgram)
        .expect("send ch=4 window pointer");

    // 5) Receive ch=3 window video fragments + ch=5 audio datagram.
    let mut mw_reassembler = MultiWindowReassembler::new(FrameReassemblerConfig::default());
    let mut got_window_frame = None;
    let mut got_audio = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while (got_window_frame.is_none() || got_audio.is_none()) && Instant::now() < deadline {
        let dgram = tokio::time::timeout(Duration::from_secs(2), client.recv_datagram())
            .await
            .expect("recv datagram in time")
            .expect("datagram ok");
        match dgram[0] {
            quickmote_protocol::WINDOW_VIDEO_DATAGRAM_CHANNEL => {
                let out = mw_reassembler
                    .push_datagram(&dgram, 1_000)
                    .expect("push ch=3 datagram");
                if let Some(frame) = out.ready_frames.into_iter().next() {
                    got_window_frame = Some(frame);
                }
            }
            quickmote_protocol::AUDIO_DATAGRAM_CHANNEL => {
                got_audio = Some(decode_audio_datagram(&dgram).expect("decode ch=5 audio"));
            }
            other => panic!("unexpected datagram channel {other}"),
        }
    }
    let reassembled = got_window_frame.expect("reassembled ch=3 window frame");
    assert_eq!(reassembled.meta, window_meta);
    assert_eq!(reassembled.frame.payload, expected_window_pkt.payload);
    assert_eq!(got_audio.expect("received ch=5 audio"), expected_audio);

    // 6) Send WindowNack for (42, 7) and verify retransmitted ch=3 fragments arrive AND Ping/Pong
    // completes promptly without stalling.
    client
        .send_window_nack(42, 7, vec![0, 1])
        .await
        .expect("send WindowNack");
    let ping_rtt = tokio::time::timeout(Duration::from_secs(2), client.ping_rtt(777))
        .await
        .expect("Ping/Pong should not stall behind catalog or NACK")
        .expect("ping_rtt ok");
    assert!(ping_rtt < Duration::from_secs(1));

    // Verify at least 2 retransmitted ch=3 datagrams for window 42 frame 7 arrived.
    let mut retransmitted_indices = Vec::new();
    for _ in 0..2 {
        let dgram = tokio::time::timeout(Duration::from_secs(2), client.recv_datagram())
            .await
            .expect("recv retransmitted ch=3 fragment")
            .expect("datagram ok");
        let (hdr, _) = parse_window_video_datagram(&dgram).expect("valid ch=3 retransmit");
        assert_eq!(hdr.window_id, 42);
        assert_eq!(hdr.frame_seq, 7);
        retransmitted_indices.push(hdr.frag_idx);
    }
    retransmitted_indices.sort_unstable();
    assert_eq!(retransmitted_indices, vec![0, 1]);

    let received_catalog = catalog_reader.await.expect("catalog reader join");
    assert_eq!(received_catalog, expected_catalog);

    let end_msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control_message())
        .await
        .expect("recv SessionEnd in time")
        .expect("SessionEnd ok");
    assert_eq!(
        end_msg,
        ControlMessage::SessionEnd {
            reason: "v1.1 test complete".to_string(),
        }
    );

    client.close();
    host_task.await.expect("host task join");
}

#[tokio::test]
async fn v1_0_peer_negotiates_v1_0_with_v1_1_server_and_rejects_v1_1_envelopes_and_datagrams() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind v1.1 server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept v1.0 client");
        assert_eq!(host.negotiated().version, ProtocolVersion::V1_0);
        assert!(!host.negotiated().version.supports_apps());
        assert!(!host
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION));

        // Sending any v1.1-only envelope or datagram must be cleanly rejected without emitting bytes.
        let err_env = host
            .send_apps_envelope(vec![TlvField {
                tag: 1,
                flags: 0,
                value: vec![1],
            }])
            .await
            .expect_err("v1.0 session must reject send_apps_envelope");
        assert!(matches!(
            err_env,
            TransportError::Protocol(ProtocolError::UnsupportedForVersion {
                negotiated: ProtocolVersion::V1_0,
                required: ProtocolVersion::V1_1,
                ..
            })
        ));

        let err_win_vid = host
            .send_window_video_packet(sample_window_meta(1, 1), &sample_keyframe_packet(1, 512))
            .expect_err("v1.0 session must reject send_window_video_packet");
        assert!(matches!(
            err_win_vid,
            TransportError::Protocol(ProtocolError::UnsupportedForVersion {
                negotiated: ProtocolVersion::V1_0,
                required: ProtocolVersion::V1_1,
                ..
            })
        ));

        let err_audio = host
            .send_audio_datagram(&AudioDatagram {
                stream_id: 1,
                window_id: 1,
                sequence: 1,
                sample_rate_hz: 48_000,
                channels: 2,
                payload: vec![1, 2, 3, 4],
            })
            .expect_err("v1.0 session must reject send_audio_datagram");
        assert!(matches!(
            err_audio,
            TransportError::Protocol(ProtocolError::UnsupportedForVersion {
                negotiated: ProtocolVersion::V1_0,
                required: ProtocolVersion::V1_1,
                ..
            })
        ));

        let err_ctrl = host
            .send_control_message(&ControlMessage::WindowKeyframeRequest {
                window_id: 1,
                generation: 1,
                reason: KeyframeRequestReason::Manual,
                last_good_sequence: None,
            })
            .await
            .expect_err("v1.0 session must reject v1.1-only control messages");
        assert!(matches!(
            err_ctrl,
            TransportError::Protocol(ProtocolError::UnsupportedForVersion {
                negotiated: ProtocolVersion::V1_0,
                required: ProtocolVersion::V1_1,
                ..
            })
        ));

        // Legacy v1.0 ping/pong and desktop video still work cleanly.
        let evt = host
            .handle_control_once()
            .await
            .expect("v1.0 ping still works");
        assert_eq!(evt, HostControlEvent::PingReplied { probe_id: 10 });
        host.send_session_end("v1.0 compat ok")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(25)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_0,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("v1.0 client connect");
    assert_eq!(client.negotiated().version, ProtocolVersion::V1_0);

    // Client also rejects v1.1-only envelopes and window pointer datagrams on a v1.0 session.
    let err_env = client
        .send_apps_envelope(vec![TlvField {
            tag: 1,
            flags: 0,
            value: vec![1],
        }])
        .await
        .expect_err("v1.0 client must reject send_apps_envelope");
    assert!(matches!(
        err_env,
        TransportError::Protocol(ProtocolError::UnsupportedForVersion { .. })
    ));

    let err_ptr = client
        .send_window_pointer(&WindowPointerDatagram {
            window_id: 1,
            generation: 1,
            geometry_epoch: 1,
            mode: WindowPointerMode::Absolute,
            x_or_dx: 10,
            y_or_dy: 20,
            sequence: 1,
            client_ts_us: 100,
        })
        .expect_err("v1.0 client must reject send_window_pointer");
    assert!(matches!(
        err_ptr,
        TransportError::Protocol(ProtocolError::UnsupportedForVersion { .. })
    ));

    let _ = client.ping_rtt(10).await.expect("v1.0 ping succeeds");
    let end_evt = client
        .recv_next_frame()
        .await
        .expect("v1.0 recv_next_frame observes SessionEnd");
    assert_eq!(
        end_evt,
        ClientRecvEvent::Ended {
            reason: "v1.0 compat ok".to_string(),
        }
    );

    client.close();
    host_task.await.expect("host task join");
}

#[tokio::test]
async fn heavy_datagram_burst_does_not_starve_control_messages_in_recv_next_frame() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept session");
        // Continuously blast single-fragment video packets while simultaneously pushing
        // PermissionUpdate, AppsEnvelope, and AccessDenied/SessionEnd on the control stream.
        for seq in 1..=20u64 {
            let _ = host.send_video_packet(&sample_keyframe_packet(seq, 256));
        }
        host.send_permission_update(0b101)
            .await
            .expect("send PermissionUpdate");
        host.send_apps_envelope(vec![TlvField {
            tag: 9,
            flags: 0,
            value: b"sync".to_vec(),
        }])
        .await
        .expect("send AppsEnvelope");
        host.send_session_end("revoked under burst")
            .await
            .expect("send SessionEnd");
        for seq in 21..=200u64 {
            let _ = host.send_video_packet(&sample_keyframe_packet(seq, 256));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("client connect");

    let mut saw_ended = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(1), client.recv_next_frame())
            .await
            .expect("recv_next_frame must not stall")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame { .. } => {}
            ClientRecvEvent::Ended { reason } => {
                assert_eq!(reason, "revoked under burst");
                saw_ended = true;
                break;
            }
        }
    }
    assert!(
        saw_ended,
        "SessionEnd must be observed promptly under burst"
    );
    assert_eq!(client.latest_permissions_bits(), Some(0b101));
    let envelopes = client.drain_apps_envelopes();
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].1[0].value, b"sync");

    client.close();
    host_task.await.expect("host task join");
}

#[tokio::test]
async fn large_nack_retransmit_does_not_block_handle_control_once_from_servicing_ping() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // Large 40 KiB packet -> ~36 fragments, far exceeding immediate burst size (6).
    let big_packet = sample_keyframe_packet(1, 40 * 1024);

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept session");
        let frag_count = host
            .send_video_packet(&big_packet)
            .expect("send large keyframe");
        assert!(frag_count >= 30);

        // Handle NACK requesting 30 fragments; must return immediately without sleeping inline.
        let t0 = Instant::now();
        let nack_evt = host.handle_control_once().await.expect("handle large Nack");
        let nack_elapsed = t0.elapsed();
        assert!(
            matches!(
                nack_evt,
                HostControlEvent::NackRequested { frame_seq: 1, .. }
            ),
            "expected NackRequested, got {nack_evt:?}"
        );
        // Previously 30 fragments slept ~5 * 1ms inline; non-blocking path returns almost instantly.
        assert!(
            nack_elapsed < Duration::from_millis(50),
            "handle_control_once should not stall inline on NACK burst, took {nack_elapsed:?}"
        );

        let ping_evt = host.handle_control_once().await.expect("handle Ping");
        assert_eq!(ping_evt, HostControlEvent::PingReplied { probe_id: 99 });

        host.send_session_end("done").await.expect("end");
        tokio::time::sleep(Duration::from_millis(25)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("client connect");

    // Request 30 fragments in one NACK and immediately issue a Ping.
    let missing: Vec<u16> = (0..30).collect();
    client.send_nack(1, missing).await.expect("send large NACK");
    let rtt = tokio::time::timeout(Duration::from_secs(2), client.ping_rtt(99))
        .await
        .expect("Ping/Pong after large NACK must not stall")
        .expect("ping ok");
    assert!(rtt < Duration::from_millis(250));

    let end_msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control_message())
        .await
        .expect("recv SessionEnd in time")
        .expect("SessionEnd ok");
    assert_eq!(
        end_msg,
        ControlMessage::SessionEnd {
            reason: "done".to_string(),
        }
    );

    client.close();
    host_task.await.expect("host task join");
}

#[tokio::test]
async fn host_audio_sender_delivers_audio_datagrams_to_client_audio_rx_in_recv_next_frame() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind v1.1 audio server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let expected_packets: Vec<AudioDatagram> = (0..5u64)
        .map(|seq| AudioDatagram {
            stream_id: 1,
            window_id: 1,
            sequence: seq,
            sample_rate_hz: 48_000,
            channels: 2,
            payload: vec![0xFC, seq as u8, 0x11, 0x22, 0x33],
        })
        .collect();
    let host_packets = expected_packets.clone();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept v1.1 session");
        assert!(host.app_audio_enabled());

        // Obtain the cloneable HostAudioSender and transmit audio packets from a separate task
        // concurrently with video frames and without locking HostVideoSession.
        let audio_sender = host.audio_sender();
        let audio_handle = tokio::spawn(async move {
            for pkt in &host_packets[..3] {
                audio_sender
                    .send_audio_datagram(pkt)
                    .expect("send opening audio datagram");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            for pkt in &host_packets[3..] {
                audio_sender
                    .send_audio_datagram(pkt)
                    .expect("send trailing audio datagram");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        host.send_video_packet(&sample_keyframe_packet(1, 512))
            .expect("send video keyframe");
        audio_handle.await.expect("audio task join");
        tokio::time::sleep(Duration::from_millis(25)).await;
        host.send_session_end("audio loopback complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(25)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with(
                ProtocolVersion::V1_0,
                ProtocolVersion::V1_1,
                v1_1_features(),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("client connect v1.1");
    assert!(client.app_audio_enabled());

    let (audio_tx, mut audio_rx) = tokio::sync::mpsc::channel(32);
    client.set_audio_sender(audio_tx);

    let mut saw_video = false;
    let mut saw_end = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !saw_end && Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(2), client.recv_next_frame())
            .await
            .expect("recv_next_frame in time")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame { frame, .. } => {
                assert_eq!(frame.sequence, 1);
                saw_video = true;
            }
            ClientRecvEvent::Ended { reason } => {
                assert_eq!(reason, "audio loopback complete");
                saw_end = true;
            }
        }
    }
    assert!(saw_video, "expected video frame");
    assert!(saw_end, "expected SessionEnd");

    client.clear_audio_sender();
    let mut received_audio = Vec::new();
    while let Some(dgram) = audio_rx.recv().await {
        received_audio.push(dgram);
    }
    assert_eq!(received_audio, expected_packets);

    client.close();
    host_task.await.expect("host task join");
}
