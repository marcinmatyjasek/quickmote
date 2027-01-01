use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    fragment_encoded_packet, negotiate_session, ControlMessage, DropReason, FeatureFlags,
    FrameReassemblerConfig, KeyframeRequestReason, NegotiationError, NegotiationOffer,
    ProtocolError, ProtocolVersion, MAX_CONTROL_MESSAGE_BYTES,
};
use quickmote_transport::{
    bind_tuned_udp_socket, build_client_crypto_config, build_server_crypto_config,
    build_transport_config, read_control_message, write_control_message, ClientAuthPolicy,
    ClientConnectConfig, ClientRecvEvent, ClientVideoSession, EphemeralIdentity, HostControlEvent,
    HostStreamConfig, NetworkPolicy, QuicVideoServer, TransportError, TransportTimeouts,
    TrustPolicy, VideoStreamParams, TAILSCALE_SAFE_DATAGRAM_BYTES, TAILSCALE_SAFE_QUIC_MTU,
};

fn default_offer(
    min: ProtocolVersion,
    max: ProtocolVersion,
    features: FeatureFlags,
) -> NegotiationOffer {
    NegotiationOffer {
        min_version: min,
        max_version: max,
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
    // Annex-B SPS (NAL 7), PPS (NAL 8), and IDR slice (NAL 5) padded to `payload_size`.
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

#[tokio::test]
async fn server_and_client_enforce_network_policy_before_socket_io() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let unspecified = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 4433);

    let host_offer = default_offer(
        ProtocolVersion::CURRENT,
        ProtocolVersion::CURRENT,
        FeatureFlags::VIDEO_H264,
    );

    let err_loopback = QuicVideoServer::bind(
        loopback,
        HostStreamConfig {
            offer: host_offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOnly,
        },
    )
    .expect_err("TailscaleOnly server must reject loopback");
    assert!(matches!(
        err_loopback,
        TransportError::DisallowedAddress {
            policy: NetworkPolicy::TailscaleOnly,
            ..
        }
    ));

    let err_unspecified = QuicVideoServer::bind(
        unspecified,
        HostStreamConfig {
            offer: host_offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect_err("TailscaleOrLoopback server must reject 0.0.0.0");
    assert!(matches!(
        err_unspecified,
        TransportError::DisallowedAddress { .. }
    ));

    let err_client = ClientVideoSession::connect(
        lan,
        ClientConnectConfig {
            offer: host_offer,
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PrototypeTrustOnFirstUse,
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect_err("client must reject LAN target address");
    assert!(matches!(
        err_client,
        TransportError::DisallowedAddress { .. }
    ));
}

#[tokio::test]
async fn loopback_session_handshake_ping_and_multi_fragment_video_streaming() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let host_features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::DIAGNOSTICS);
    let client_features = FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST);

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 2),
                host_features,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("server bind on loopback");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let keyframe = sample_keyframe_packet(1, 6_400);
    let pframe_small = sample_pframe_packet(2, 512);
    let pframe_large = sample_pframe_packet(3, 3_600);
    let expected_packets = [keyframe.clone(), pframe_small.clone(), pframe_large.clone()];

    let host_task = tokio::spawn(async move {
        let mut host_session = server.accept_session().await.expect("accept host session");
        assert_eq!(
            host_session.negotiated().version,
            ProtocolVersion::new(1, 1)
        );
        assert_eq!(host_session.negotiated().active_features, client_features);
        assert_eq!(host_session.negotiated().codec, Codec::H264);
        assert!(host_session.max_datagram_size() > 500);

        // Handle client's Ping
        let evt = host_session
            .handle_control_once()
            .await
            .expect("handle ping");
        assert_eq!(evt, HostControlEvent::PingReplied { probe_id: 42 });

        // Stream 3 packets (first and third are multi-fragment)
        let f1 = host_session
            .send_video_packet(&keyframe)
            .expect("send keyframe");
        assert!(
            f1 > 1,
            "6.4 KiB keyframe should span multiple QUIC datagrams"
        );
        let f2 = host_session
            .send_video_packet(&pframe_small)
            .expect("send small p-frame");
        assert_eq!(f2, 1);
        let f3 = host_session
            .send_video_packet(&pframe_large)
            .expect("send large p-frame");
        assert!(f3 > 1);

        // Brief pause so datagrams flush ahead of control-stream SessionEnd on loopback
        tokio::time::sleep(Duration::from_millis(20)).await;
        host_session
            .send_session_end("stream complete")
            .await
            .expect("send session end");

        // Keep session alive briefly until client consumes SessionEnd
        tokio::time::sleep(Duration::from_millis(50)).await;
        host_session.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 1),
                client_features,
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

    assert_eq!(client.negotiated().version, ProtocolVersion::new(1, 1));
    assert_eq!(client.negotiated().active_features, client_features);
    assert_eq!(client.video_params(), &default_video_params());
    assert_eq!(client.remote_addr(), server_addr);

    let ping_rtt = client.ping_rtt(42).await.expect("ping rtt");
    assert!(ping_rtt < Duration::from_secs(2));
    assert!(client.rtt() < Duration::from_secs(2));

    let mut received = Vec::new();
    let ended_reason = loop {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_next_frame())
            .await
            .expect("recv_next_frame should not hang")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame {
                frame,
                datagrams_received,
                bytes_received,
                dropped,
                keyframe_requested,
            } => {
                assert!(dropped.is_empty());
                assert!(!keyframe_requested);
                assert!(bytes_received > 0);
                if frame.sequence == 1 {
                    assert!(frame.is_keyframe);
                    assert!(frame.has_param_sets);
                    assert!(datagrams_received > 1);
                }
                received.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(ended_reason, "stream complete");
    assert_eq!(received.len(), expected_packets.len());
    for (got, expected) in received.iter().zip(expected_packets.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.capture_start_us, expected.capture_start_us);
        assert_eq!(got.capture_done_us, expected.capture_done_us);
        assert_eq!(got.encode_start_us, expected.encode_start_us);
        assert_eq!(got.encode_done_us, expected.encode_done_us);
        assert_eq!(got.payload, expected.payload);
    }

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[tokio::test]
async fn version_mismatch_propagates_clear_error_for_client_and_host_update() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    // Case 1: Client needs update (client max 1.0 < host min 2.0)
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::new(2, 0),
                ProtocolVersion::new(2, 1),
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let err = server
            .accept_session()
            .await
            .expect_err("must reject old client");
        server.close();
        err
    });

    let client_err = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 0),
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect_err("client must receive VersionMismatch");

    match client_err {
        TransportError::VersionMismatch {
            client_needs_update,
            required_min,
            peer_max,
            message,
        } => {
            assert!(client_needs_update);
            assert_eq!(required_min, ProtocolVersion::new(2, 0));
            assert_eq!(peer_max, ProtocolVersion::new(1, 0));
            assert!(message.contains("update the client"));
        }
        other => panic!("expected VersionMismatch, got {other:?}"),
    }

    let server_err = host_task.await.unwrap();
    assert!(matches!(
        server_err,
        TransportError::Negotiation(NegotiationError::ClientNeedsUpdate { .. })
    ));

    // Case 2: Host needs update (host max 1.0 < client min 2.0)
    let server2 = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 0),
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let addr2 = server2.local_addr().unwrap();
    let fp2 = server2.fingerprint();

    let host_task2 = tokio::spawn(async move {
        let err = server2
            .accept_session()
            .await
            .expect_err("must reject newer client");
        server2.close();
        err
    });

    let client_err2 = ClientVideoSession::connect(
        addr2,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::new(2, 0),
                ProtocolVersion::new(2, 0),
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp2),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect_err("client must receive HostNeedsUpdate VersionMismatch");

    match client_err2 {
        TransportError::VersionMismatch {
            client_needs_update,
            required_min,
            peer_max,
            message,
        } => {
            assert!(!client_needs_update);
            assert_eq!(required_min, ProtocolVersion::new(2, 0));
            assert_eq!(peer_max, ProtocolVersion::new(1, 0));
            assert!(message.contains("update the host"));
        }
        other => panic!("expected VersionMismatch, got {other:?}"),
    }

    let server_err2 = host_task2.await.unwrap();
    assert!(matches!(
        server_err2,
        TransportError::Negotiation(NegotiationError::HostNeedsUpdate { .. })
    ));
}

#[tokio::test]
async fn keyframe_recovery_and_client_session_end_flow_over_control_stream() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.unwrap();

        // 1) Host sends a P-frame first; client is awaiting_keyframe and should auto-request an IDR
        host.send_video_packet(&sample_pframe_packet(1, 300))
            .unwrap();
        let req = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("host should receive auto keyframe request")
            .unwrap();
        assert_eq!(
            req,
            HostControlEvent::KeyframeRequested {
                reason: KeyframeRequestReason::PacketLoss,
                last_good_sequence: None,
            }
        );

        // 2) Host responds with an IDR keyframe
        host.send_video_packet(&sample_keyframe_packet(2, 1_800))
            .unwrap();

        // 3) Client explicitly requests another keyframe (e.g. decoder error)
        let manual_req = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("host should receive explicit keyframe request")
            .unwrap();
        assert_eq!(
            manual_req,
            HostControlEvent::KeyframeRequested {
                reason: KeyframeRequestReason::DecoderError,
                last_good_sequence: Some(2),
            }
        );

        // 4) Client terminates session cleanly
        let ended = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("host should receive SessionEnd")
            .unwrap();
        assert_eq!(
            ended,
            HostControlEvent::SessionEnded {
                reason: "viewer closed".to_string(),
            }
        );

        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .unwrap();

    let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("client should recover with keyframe")
        .unwrap();
    match evt {
        ClientRecvEvent::Frame {
            frame,
            dropped,
            keyframe_requested,
            ..
        } => {
            assert_eq!(frame.sequence, 2);
            assert!(frame.is_keyframe);
            assert!(keyframe_requested);
            assert_eq!(dropped, vec![(1, DropReason::AwaitingKeyframe)]);
        }
        other => panic!("expected Frame, got {other:?}"),
    }

    client
        .send_keyframe_request(KeyframeRequestReason::DecoderError, Some(2))
        .await
        .unwrap();
    client.send_session_end("viewer closed").await.unwrap();

    host_task.await.unwrap();
    client.close();
}

#[tokio::test]
async fn control_stream_helpers_roundtrip_and_reject_invalid_length_prefixes() {
    let identity = EphemeralIdentity::generate("quickmote.local").unwrap();
    let fp = identity.fingerprint();
    let transport = Arc::new(build_transport_config());

    let mut server_cfg =
        quinn::ServerConfig::with_crypto(Arc::new(build_server_crypto_config(&identity).unwrap()));
    server_cfg.transport_config(Arc::clone(&transport));

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_ep = quinn::Endpoint::server(server_cfg, bind_addr).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();

        let ping = read_control_message(&mut recv).await.unwrap();
        assert_eq!(
            ping,
            ControlMessage::Ping {
                probe_id: 9,
                sent_at_us: 1234,
            }
        );
        write_control_message(
            &mut send,
            &ControlMessage::Pong {
                probe_id: 9,
                echoed_sent_at_us: 1234,
            },
        )
        .await
        .unwrap();

        // Next read sees zero-length prefix -> EmptyPayload
        let zero_err = read_control_message(&mut recv)
            .await
            .expect_err("zero length prefix must be rejected");
        assert!(matches!(
            zero_err,
            TransportError::Protocol(ProtocolError::EmptyPayload)
        ));

        // Open a second stream for oversized prefix test
        let (_, mut recv2) = conn.accept_bi().await.unwrap();
        let big_err = read_control_message(&mut recv2)
            .await
            .expect_err("oversized length prefix must be rejected");
        assert!(matches!(
            big_err,
            TransportError::Protocol(ProtocolError::FrameTooLarge { .. })
        ));

        conn.close(0u32.into(), b"done");
        server_ep.close(0u32.into(), b"done");
    });

    let mut client_cfg = quinn::ClientConfig::new(Arc::new(
        build_client_crypto_config(TrustPolicy::PinnedFingerprint(fp)).unwrap(),
    ));
    client_cfg.transport_config(transport);
    let mut client_ep = quinn::Endpoint::client(bind_addr).unwrap();
    client_ep.set_default_client_config(client_cfg);

    let conn = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();

    write_control_message(
        &mut send,
        &ControlMessage::Ping {
            probe_id: 9,
            sent_at_us: 1234,
        },
    )
    .await
    .unwrap();
    let pong = read_control_message(&mut recv).await.unwrap();
    assert_eq!(
        pong,
        ControlMessage::Pong {
            probe_id: 9,
            echoed_sent_at_us: 1234,
        }
    );

    // Write invalid zero-length prefix
    send.write_all(&0u32.to_be_bytes()).await.unwrap();
    let _ = send.finish();

    // Write oversized length prefix on second stream
    let (mut send2, _) = conn.open_bi().await.unwrap();
    let oversized = u32::try_from(MAX_CONTROL_MESSAGE_BYTES + 1).unwrap();
    send2.write_all(&oversized.to_be_bytes()).await.unwrap();
    let _ = send2.finish();

    server_task.await.unwrap();
    conn.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

#[tokio::test]
async fn client_session_supports_tofu_and_rejects_mismatched_pinned_fingerprint() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let addr = server.local_addr().unwrap();

    // 1) Mismatched pinned fingerprint fails QUIC connect
    let wrong_fp = quickmote_transport::CertificateFingerprint::from_der(b"wrong-host-cert");
    let accept_task = tokio::spawn({
        // Spawn a single accept attempt that will fail TLS handshake, then accept TOFU
        async move {
            let _ = server.accept_session().await;
            let mut host = server.accept_session().await.expect("accept TOFU session");
            host.send_video_packet(&sample_keyframe_packet(1, 400))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
            host.send_session_end("tofu ok").await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            host.close();
            server.close();
        }
    });

    let err = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(wrong_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect_err("wrong fingerprint must fail handshake");
    assert!(matches!(err, TransportError::QuicConnect(_)));

    // 2) TOFU connects and receives the streamed frame cleanly
    let mut client = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PrototypeTrustOnFirstUse,
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("TOFU client should connect");

    let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        evt,
        ClientRecvEvent::Frame { frame, .. } if frame.sequence == 1 && frame.is_keyframe
    ));

    let end_evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        end_evt,
        ClientRecvEvent::Ended {
            reason: "tofu ok".to_string()
        }
    );

    client.close();
    accept_task.await.unwrap();
}

#[tokio::test]
async fn ipv6_loopback_session_streams_video_frames() {
    let bind_addr = SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("IPv6 loopback bind");
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.unwrap();
        assert!(host.remote_addr().is_ipv6());
        host.send_video_packet(&sample_keyframe_packet(10, 2_048))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        host.send_session_end("ipv6 complete").await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("IPv6 client connect");

    let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        evt,
        ClientRecvEvent::Frame { frame, .. } if frame.sequence == 10 && frame.payload.len() == 2_048
    ));

    let end_evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        end_evt,
        ClientRecvEvent::Ended {
            reason: "ipv6 complete".to_string()
        }
    );

    client.close();
    host_task.await.unwrap();
}

#[tokio::test]
async fn tailscale_safe_mtu_and_paced_large_keyframe_delivery() {
    assert_eq!(TAILSCALE_SAFE_QUIC_MTU, 1_200);
    assert_eq!(TAILSCALE_SAFE_DATAGRAM_BYTES, 1_150);

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("server bind on loopback");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // > 25 KB keyframe produces > 20 fragments under the 1150-byte Tailscale-safe cap.
    let large_keyframe = sample_keyframe_packet(1, 28_000);
    let small_pframe = sample_pframe_packet(2, 400);
    let expected_packets = [large_keyframe.clone(), small_pframe.clone()];

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept host session");
        let initial_max_dgram = host.max_datagram_size();
        assert!(
            initial_max_dgram > 500 && initial_max_dgram <= usize::from(TAILSCALE_SAFE_QUIC_MTU),
            "initial max_datagram_size ({initial_max_dgram}) must stay within Tailscale-safe <= 1200"
        );

        let kf_frags = host
            .send_video_packet_paced(&large_keyframe)
            .await
            .expect("send paced large keyframe");
        assert!(
            kf_frags > 20,
            "28 KB keyframe must fragment into > 20 datagrams, got {kf_frags}"
        );

        let p_frags = host
            .send_video_packet_paced(&small_pframe)
            .await
            .expect("send paced small p-frame");
        assert_eq!(p_frags, 1);

        // Ensure PMTU discovery did not probe above 1200 bytes after transmitting traffic.
        let post_send_max_dgram = host.max_datagram_size();
        assert!(
            post_send_max_dgram <= usize::from(TAILSCALE_SAFE_QUIC_MTU),
            "post-send max_datagram_size ({post_send_max_dgram}) must stay <= 1200 (PMTU discovery disabled)"
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        host.send_session_end("paced complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(50)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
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

    let mut received = Vec::new();
    let ended_reason = loop {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_next_frame())
            .await
            .expect("recv_next_frame should not hang")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame {
                frame,
                datagrams_received,
                bytes_received,
                dropped,
                keyframe_requested,
            } => {
                assert!(dropped.is_empty(), "expected 0 drops, got {dropped:?}");
                assert!(!keyframe_requested);
                assert!(bytes_received > 0);
                if frame.sequence == 1 {
                    assert!(frame.is_keyframe);
                    assert!(frame.has_param_sets);
                    assert!(
                        datagrams_received > 20,
                        "expected > 20 datagrams for 28 KB keyframe, got {datagrams_received}"
                    );
                }
                received.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(ended_reason, "paced complete");
    assert_eq!(received.len(), expected_packets.len());
    for (got, expected) in received.iter().zip(expected_packets.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.capture_start_us, expected.capture_start_us);
        assert_eq!(got.capture_done_us, expected.capture_done_us);
        assert_eq!(got.encode_start_us, expected.encode_start_us);
        assert_eq!(got.encode_done_us, expected.encode_done_us);
        assert_eq!(got.payload, expected.payload);
    }

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[tokio::test]
async fn idle_expiry_timer_requests_keyframe_for_incomplete_frame_without_subsequent_datagram() {
    let identity = EphemeralIdentity::generate("quickmote.local").unwrap();
    let fp = identity.fingerprint();
    let transport = Arc::new(build_transport_config());

    let mut server_cfg =
        quinn::ServerConfig::with_crypto(Arc::new(build_server_crypto_config(&identity).unwrap()));
    server_cfg.transport_config(transport);

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_ep = quinn::Endpoint::server(server_cfg, bind_addr).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let host_offer = default_offer(
        ProtocolVersion::CURRENT,
        ProtocolVersion::CURRENT,
        FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
    );
    let idr1 = sample_keyframe_packet(1, 500);
    let p2_incomplete = sample_pframe_packet(2, 2_400);
    let idr3_recovery = sample_keyframe_packet(3, 600);

    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();

        let client_offer = match read_control_message(&mut recv).await.unwrap() {
            ControlMessage::Hello { offer, .. } => offer,
            other => panic!("expected Hello, got {other:?}"),
        };
        let negotiated = negotiate_session(&client_offer, &host_offer).unwrap();
        let video = default_video_params();
        write_control_message(
            &mut send,
            &ControlMessage::Welcome {
                negotiated,
                width: video.width,
                height: video.height,
                fps: video.fps,
                encoder_backend: video.encoder_backend,
                hardware_accelerated: video.hardware_accelerated,
            },
        )
        .await
        .unwrap();

        let max_dgram = conn
            .max_datagram_size()
            .unwrap()
            .min(TAILSCALE_SAFE_DATAGRAM_BYTES);

        // 1) Deliver complete IDR 1 so client exits initial awaiting_keyframe state.
        for frag in fragment_encoded_packet(&idr1, max_dgram).unwrap() {
            conn.send_datagram(frag.into()).unwrap();
        }

        // 2) Send only the FIRST fragment of multi-fragment P-frame 2, simulating packet loss
        //    on an otherwise static screen (no further datagrams sent).
        let p2_frags = fragment_encoded_packet(&p2_incomplete, max_dgram).unwrap();
        assert!(
            p2_frags.len() >= 2,
            "expected multi-fragment P-frame for partial loss test"
        );
        conn.send_datagram(p2_frags[0].clone().into()).unwrap();

        // 3) Client first emits timer-driven Nack(s) (with RTT-aware retries) for the missing
        //    trailing fragments, and when no retransmission arrives, expires frame 2 on its idle
        //    timer and sends KeyframeRequest(PacketLoss) without needing any subsequent video
        //    datagram.
        let mut nack_count = 0usize;
        let kf_req = loop {
            let msg = tokio::time::timeout(Duration::from_secs(2), read_control_message(&mut recv))
                .await
                .expect("client NACK/idle expiry timer must emit control messages without new datagrams")
                .unwrap();
            match msg {
                ControlMessage::Nack { frame_seq: 2, .. } => {
                    nack_count += 1;
                    assert!(
                        nack_count <= 3,
                        "expected bounded NACK retries before idle expiry, got {nack_count}"
                    );
                }
                other => break other,
            }
        };
        assert!(
            nack_count >= 1,
            "expected at least one initial Nack for frame 2 before KeyframeRequest"
        );
        assert_eq!(
            kf_req,
            ControlMessage::KeyframeRequest {
                reason: KeyframeRequestReason::PacketLoss,
                last_good_sequence: Some(1),
            }
        );

        // 4) Host responds with recovery IDR 3 and ends the session cleanly.
        for frag in fragment_encoded_packet(&idr3_recovery, max_dgram).unwrap() {
            conn.send_datagram(frag.into()).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        write_control_message(
            &mut send,
            &ControlMessage::SessionEnd {
                reason: "recovered".to_string(),
            },
        )
        .await
        .unwrap();
        let _ = send.finish();
        tokio::time::sleep(Duration::from_millis(50)).await;
        conn.close(0u32.into(), b"done");
        server_ep.close(0u32.into(), b"done");
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect");

    let first = tokio::time::timeout(Duration::from_secs(2), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        first,
        ClientRecvEvent::Frame { frame, .. } if frame.sequence == 1 && frame.is_keyframe
    ));

    let recovered = tokio::time::timeout(Duration::from_secs(2), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    match recovered {
        ClientRecvEvent::Frame {
            frame,
            dropped,
            keyframe_requested,
            ..
        } => {
            assert_eq!(frame.sequence, 3);
            assert!(frame.is_keyframe);
            assert!(keyframe_requested);
            assert_eq!(dropped, vec![(2, DropReason::IncompleteFrame)]);
        }
        other => panic!("expected recovery Frame 3, got {other:?}"),
    }

    let ended = tokio::time::timeout(Duration::from_secs(2), client.recv_next_frame())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ended,
        ClientRecvEvent::Ended {
            reason: "recovered".to_string()
        }
    );

    client.close();
    server_task.await.unwrap();
}

#[tokio::test]
async fn video_fec_negotiation_and_streaming_over_tuned_udp_quic_endpoints() {
    // Verify socket2-tuned UDP socket helper binds cleanly on both IPv4 and IPv6 loopback.
    let v4_sock = bind_tuned_udp_socket(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .expect("IPv4 tuned UDP bind");
    assert!(v4_sock.local_addr().unwrap().port() > 0);
    let v6_sock = bind_tuned_udp_socket(SocketAddr::new(
        IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        0,
    ))
    .expect("IPv6 tuned UDP bind");
    assert!(v6_sock.local_addr().unwrap().port() > 0);
    drop(v4_sock);
    drop(v6_sock);

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let fec_features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::VIDEO_FEC);

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                fec_features,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("server bind with tuned UDP socket");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // 10+ fragment IDR (>= 6 -> +2 interleaved parity), 1-fragment P-frame (+0 parity),
    // and 3-fragment P-frame (2..6 -> +1 parity).
    let large_idr = sample_keyframe_packet(1, 12_000);
    let small_p = sample_pframe_packet(2, 400);
    let medium_p = sample_pframe_packet(3, 3_000);
    let expected_packets = [large_idr.clone(), small_p.clone(), medium_p.clone()];

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept FEC session");
        assert!(
            host.negotiated()
                .active_features
                .contains(FeatureFlags::VIDEO_FEC),
            "host must negotiate FeatureFlags::VIDEO_FEC"
        );

        let max_dgram = host.max_datagram_size().min(TAILSCALE_SAFE_DATAGRAM_BYTES);
        let expected_idr_data = fragment_encoded_packet(&large_idr, max_dgram - 2)
            .unwrap()
            .len();
        assert!(expected_idr_data >= 6);
        let sent_idr = host
            .send_video_packet_paced(&large_idr)
            .await
            .expect("send FEC IDR");
        assert_eq!(
            sent_idr,
            expected_idr_data + 2,
            "frames with >= 6 data fragments must append 2 interleaved parity datagrams"
        );

        let sent_small = host
            .send_video_packet(&small_p)
            .expect("send single-fragment P-frame");
        assert_eq!(
            sent_small, 1,
            "single-fragment frame must not append FEC parity"
        );

        let expected_med_data = fragment_encoded_packet(&medium_p, max_dgram - 2)
            .unwrap()
            .len();
        assert!((2..6).contains(&expected_med_data));
        let sent_med = host
            .send_video_packet(&medium_p)
            .expect("send medium FEC P-frame");
        assert_eq!(
            sent_med,
            expected_med_data + 1,
            "frames with 2..6 data fragments must append 1 XOR parity datagram"
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        host.send_session_end("fec complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(50)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                fec_features,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect with tuned UDP socket");

    assert!(
        client
            .negotiated()
            .active_features
            .contains(FeatureFlags::VIDEO_FEC),
        "client must negotiate FeatureFlags::VIDEO_FEC"
    );

    let mut received = Vec::new();
    let ended_reason = loop {
        match tokio::time::timeout(Duration::from_secs(5), client.recv_next_frame())
            .await
            .expect("recv_next_frame should not hang")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame {
                frame,
                dropped,
                keyframe_requested,
                ..
            } => {
                assert!(
                    dropped.is_empty(),
                    "lossless FEC stream must report 0 drops (including trailing parity), got {dropped:?}"
                );
                assert!(!keyframe_requested);
                received.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(ended_reason, "fec complete");
    assert_eq!(received.len(), expected_packets.len());
    for (got, expected) in received.iter().zip(expected_packets.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.payload, expected.payload);
    }

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[test]
fn transport_timeouts_defaults_and_zero_disable_idle_timeout() {
    let default_timeouts = quickmote_transport::TransportTimeouts::default();
    assert_eq!(
        default_timeouts.keep_alive_interval,
        Some(quickmote_transport::DEFAULT_KEEP_ALIVE_INTERVAL)
    );
    assert_eq!(
        default_timeouts.max_idle_timeout,
        Some(quickmote_transport::DEFAULT_MAX_IDLE_TIMEOUT)
    );
    assert_eq!(
        quickmote_transport::DEFAULT_MAX_IDLE_TIMEOUT,
        Duration::from_secs(120)
    );

    let unlimited = quickmote_transport::TransportTimeouts::with_idle_timeout_secs(0);
    assert_eq!(
        unlimited.keep_alive_interval,
        Some(quickmote_transport::DEFAULT_KEEP_ALIVE_INTERVAL)
    );
    assert_eq!(unlimited.max_idle_timeout, None);

    let custom = quickmote_transport::TransportTimeouts::with_idle_timeout_secs(300);
    assert_eq!(custom.max_idle_timeout, Some(Duration::from_secs(300)));
}

#[test]
fn transport_error_distinguishes_connection_loss_from_transient_datagram_errors() {
    assert!(TransportError::QuicConnection("timed out".to_string()).is_connection_lost());
    assert!(TransportError::SessionEnded("peer closed".to_string()).is_connection_lost());
    assert!(TransportError::ControlStream("reset".to_string()).is_connection_lost());
    assert!(!TransportError::Datagram("datagram too large".to_string()).is_connection_lost());
    assert!(
        !TransportError::Protocol(quickmote_protocol::ProtocolError::EmptyPayload)
            .is_connection_lost()
    );
}

#[tokio::test]
async fn quic_session_supports_unlimited_idle_timeout_config() {
    let timeouts = quickmote_transport::TransportTimeouts::with_idle_timeout_secs(0);
    let server = QuicVideoServer::bind_with_timeouts(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            video: VideoStreamParams {
                width: 640,
                height: 360,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
        timeouts,
    )
    .expect("bind server with unlimited idle timeout");

    let addr = server.local_addr().expect("local addr");
    let fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept host session");
        let _ = host.handle_control_once().await.expect("handle ping");
        let _ = host.handle_control_once().await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect_with_timeouts(
        addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 640,
            preferred_height: 360,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
        timeouts,
    )
    .await
    .expect("connect client with unlimited idle timeout");

    let rtt = client.ping_rtt(7).await.expect("ping ok");
    assert!(rtt < Duration::from_secs(5));
    client.close();
    host_task.await.expect("host task done");
}

#[test]
fn effective_reassembly_age_scales_for_wan_rtt_without_inflating_lan() {
    use quickmote_transport::effective_reassembly_age_us;

    // LAN (1 ms RTT): 2 * 1 ms + 40 ms jitter margin = 42 ms -> keeps 60 ms base without inflation.
    assert_eq!(
        effective_reassembly_age_us(60_000, Duration::from_millis(1)),
        60_000
    );
    // Tailscale Direct / WAN (31 ms RTT): 2 * 31 ms + 40 ms = 102 ms.
    assert_eq!(
        effective_reassembly_age_us(60_000, Duration::from_millis(31)),
        102_000
    );
    // High-latency WAN (150 ms RTT): capped at 300 ms.
    assert_eq!(
        effective_reassembly_age_us(60_000, Duration::from_millis(150)),
        300_000
    );
    // Caller-supplied larger base budget is never shrunk.
    assert_eq!(
        effective_reassembly_age_us(500_000, Duration::from_millis(31)),
        500_000
    );
}

#[test]
fn direct_35ms_link_avoids_blind_pacing_stalls_when_send_buffer_is_healthy() {
    use quickmote_transport::session::should_pace_video_burst;
    use quickmote_transport::wan_pacing_burst_fragments;

    let healthy_buffer_bytes = 512 * 1024;
    let low_buffer_bytes = 128 * 1024;

    // Direct Tailscale links (< 40 ms RTT) rely on Quinn's BBR pacer when buffer space is healthy.
    for rtt_ms in [1, 15, 34, 35, 39] {
        let rtt = Duration::from_millis(rtt_ms);
        assert_eq!(wan_pacing_burst_fragments(rtt), None);
        for sent in [1, 32, 64, 96, 128, 256] {
            assert!(
                !should_pace_video_burst(rtt, healthy_buffer_bytes, sent),
                "healthy {rtt_ms}ms direct link must not sleep at fragment {sent}"
            );
        }
        // When Quinn's send buffer headroom genuinely drops below 256 KiB, pace every 64 fragments.
        assert!(!should_pace_video_burst(rtt, low_buffer_bytes, 32));
        assert!(should_pace_video_burst(rtt, low_buffer_bytes, 64));
        assert!(should_pace_video_burst(rtt, low_buffer_bytes, 128));
    }

    // High-RTT WAN / DERP links (>= 40 ms RTT) pace every 64 fragments even with healthy buffer.
    for rtt_ms in [40, 65, 120] {
        let rtt = Duration::from_millis(rtt_ms);
        assert_eq!(wan_pacing_burst_fragments(rtt), Some(64));
        assert!(!should_pace_video_burst(rtt, healthy_buffer_bytes, 32));
        assert!(should_pace_video_burst(rtt, healthy_buffer_bytes, 64));
        assert!(should_pace_video_burst(rtt, healthy_buffer_bytes, 128));
    }
}

fn sample_hevc_packet(seq: u64, payload_size: usize) -> EncodedPacket {
    let mut payload = if seq == 0 {
        vec![
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x01, // VPS
            0x00, 0x00, 0x00, 0x01, 0x42, 0x01, 0x02, // SPS
            0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0x03, // PPS
            0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0x04, // IDR
        ]
    } else {
        vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0x05]
    };
    payload.resize(payload_size, (seq as u8).wrapping_mul(29).wrapping_add(7));
    EncodedPacket {
        sequence: seq,
        codec: Codec::Hevc,
        backend: EncoderBackendKind::VideoToolbox,
        is_keyframe: seq == 0,
        capture_start_us: seq * 16_666,
        capture_done_us: seq * 16_666 + 400,
        encode_start_us: seq * 16_666 + 400,
        encode_done_us: seq * 16_666 + 8_000,
        payload,
    }
}

#[tokio::test]
async fn large_ultrawide_frames_stream_cleanly_over_tailscale_safe_quic_with_fec() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let features = FeatureFlags::VIDEO_HEVC
        .union(FeatureFlags::VIDEO_FEC)
        .union(FeatureFlags::KEYFRAME_REQUEST);
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features,
        codecs: vec![Codec::Hevc, Codec::H264],
        app_version: "0.1.0".to_string(),
    };

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: offer.clone(),
            video: VideoStreamParams {
                width: 5120,
                height: 1440,
                fps: 60,
                encoder_backend: EncoderBackendKind::VideoToolbox,
                hardware_accelerated: true,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // Realistic 5120x1440 frame sizes: 1x 500 KB HEVC keyframe + 5x 250 KB P-frames.
    let packets: Vec<_> = (0..6)
        .map(|seq| sample_hevc_packet(seq, if seq == 0 { 500_000 } else { 250_000 }))
        .collect();

    let expected = packets.clone();
    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept");
        assert_eq!(host.negotiated().codec, Codec::Hevc);
        assert!(host.max_datagram_size() <= usize::from(TAILSCALE_SAFE_QUIC_MTU));
        let mut total_dgrams = 0usize;
        for pkt in &packets {
            total_dgrams += host.send_video_packet_paced(pkt).await.expect("send large");
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = host.send_session_end("stream complete").await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        host.close();
        server.close();
        total_dgrams
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer,
            preferred_width: 5120,
            preferred_height: 1440,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await
    .expect("connect");
    assert_eq!(client.negotiated().codec, Codec::Hevc);

    let mut received = Vec::new();
    while let ClientRecvEvent::Frame { frame, .. } = client.recv_next_frame().await.expect("recv") {
        received.push(frame);
        if received.len() == expected.len() {
            break;
        }
    }

    let total_dgrams = host_task.await.expect("host done");
    assert!(
        total_dgrams > 1_500,
        "5120x1440 test frames must span >1500 Tailscale-safe datagrams"
    );
    assert_eq!(received.len(), expected.len());
    assert!(received[0].has_param_sets);
    for (got, want) in received.iter().zip(expected.iter()) {
        assert_eq!(got.sequence, want.sequence);
        assert_eq!(got.payload, want.payload);
    }
    assert_eq!(
        quickmote_transport::wan_pacing_burst_fragments(Duration::from_micros(500)),
        None
    );
    assert_eq!(
        quickmote_transport::wan_pacing_burst_fragments(Duration::from_millis(35)),
        None
    );
    assert_eq!(
        quickmote_transport::wan_pacing_burst_fragments(Duration::from_millis(45)),
        Some(64)
    );
    client.close();
}

#[tokio::test]
async fn mutual_tls_session_extracts_peer_fingerprint_and_authorizer_strips_view_only_features() {
    let raw_server_id = EphemeralIdentity::generate("host.quickmote.local").unwrap();
    let persisted_server_id = EphemeralIdentity::from_der(
        raw_server_id.cert_der().to_vec(),
        raw_server_id.key_der().to_vec(),
    )
    .unwrap();
    let expected_server_fp = persisted_server_id.fingerprint();
    let client_id = EphemeralIdentity::generate("viewer.quickmote.local").unwrap();
    let expected_client_fp = client_id.fingerprint();

    let full_features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::INPUT_CONTROL)
        .union(FeatureFlags::CLIPBOARD_TEXT);

    let server = QuicVideoServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                full_features,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
        TransportTimeouts::default(),
        persisted_server_id,
        ClientAuthPolicy::AcceptAnyClientCert,
    )
    .expect("server bind_with_identity succeeds");
    assert_eq!(server.fingerprint(), expected_server_fp);
    let server_addr = server.local_addr().unwrap();

    let host_task = tokio::spawn(async move {
        let mut host = server
            .accept_session_with_authorizer(|peer_fp, client_offer| {
                assert_eq!(peer_fp, Some(expected_client_fp));
                assert!(client_offer.features.contains(FeatureFlags::INPUT_CONTROL));
                assert!(client_offer.features.contains(FeatureFlags::CLIPBOARD_TEXT));
                // View-only authorization: strip INPUT_CONTROL and CLIPBOARD_TEXT.
                Ok(FeatureFlags::VIDEO_H264)
            })
            .await
            .expect("authorized view-only session should succeed");

        assert_eq!(host.peer_fingerprint(), Some(expected_client_fp));
        assert!(!host.input_enabled());
        assert!(!host.clipboard_enabled());
        assert!(matches!(
            host.take_input_receiver(),
            Err(TransportError::InputDisabled)
        ));

        let _ = host.handle_control_once().await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect_with_identity(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                full_features,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(expected_server_fp),
            reassembler: FrameReassemblerConfig::default(),
        },
        TransportTimeouts::default(),
        Some(&client_id),
    )
    .await
    .expect("mTLS client connect succeeds");

    assert!(!client.input_enabled());
    assert!(!client.clipboard_enabled());
    assert!(matches!(
        client.open_clipboard_channel().await,
        Err(TransportError::ClipboardDisabled)
    ));

    client.send_session_end("done").await.unwrap();
    host_task.await.unwrap();
    client.close();
}

#[tokio::test]
async fn authorizer_rejects_revoked_or_untrusted_client_with_access_denied() {
    let server_id = EphemeralIdentity::generate("host.quickmote.local").unwrap();
    let revoked_client_id = EphemeralIdentity::generate("revoked.quickmote.local").unwrap();
    let revoked_fp = revoked_client_id.fingerprint();

    let server = QuicVideoServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
        TransportTimeouts::default(),
        server_id.clone(),
        ClientAuthPolicy::AcceptAnyClientCert,
    )
    .unwrap();
    let server_addr = server.local_addr().unwrap();

    let host_task = tokio::spawn(async move {
        let err = server
            .accept_session_with_authorizer(|peer_fp, _offer| {
                assert_eq!(peer_fp, Some(revoked_fp));
                Err("device revoked by host owner".to_string())
            })
            .await
            .expect_err("revoked peer must be rejected with AccessDenied");
        assert_eq!(
            err,
            TransportError::AccessDenied("device revoked by host owner".to_string())
        );
        server.close();
    });

    let client_err = ClientVideoSession::connect_with_identity(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
            reassembler: FrameReassemblerConfig::default(),
        },
        TransportTimeouts::default(),
        Some(&revoked_client_id),
    )
    .await
    .expect_err("client must receive AccessDenied error on rejection");

    assert_eq!(
        client_err,
        TransportError::AccessDenied("device revoked by host owner".to_string())
    );
    host_task.await.unwrap();
}

#[tokio::test]
async fn session_cancel_is_distinct_from_session_end_and_mid_session_access_denied_is_surfaced() {
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
            ),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // Session 1: Client sends explicit SessionCancel (distinct from SessionEnd).
    let host_cancel_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.unwrap();
        let event = host
            .handle_control_once()
            .await
            .expect("host receives SessionCancel");
        assert!(
            !matches!(event, HostControlEvent::SessionEnded { .. }),
            "SessionCancel must be distinct from SessionEnded"
        );
        assert_eq!(event.session_cancel_reason(), Some("user clicked cancel"));
        assert_eq!(
            event,
            HostControlEvent::Other(ControlMessage::SessionCancel {
                reason: "user clicked cancel".to_string(),
            })
        );
        host.close();

        // Session 2: Host pushes PermissionUpdate then revokes mid-session via send_access_denied.
        let mut host2 = server.accept_session().await.unwrap();
        host2
            .send_permission_update(0x0000_0001)
            .await
            .expect("host sends PermissionUpdate");
        host2
            .send_access_denied("live revocation by owner")
            .await
            .expect("host sends mid-session AccessDenied");
        tokio::time::sleep(Duration::from_millis(50)).await;
        host2.close();
        server.close();
    });

    let mut client1 = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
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
    .unwrap();
    client1
        .send_session_cancel("user clicked cancel")
        .await
        .expect("client sends SessionCancel");
    tokio::time::sleep(Duration::from_millis(30)).await;
    client1.close();

    let mut client2 = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(
                ProtocolVersion::CURRENT,
                ProtocolVersion::CURRENT,
                FeatureFlags::VIDEO_H264,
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
    .unwrap();
    let recv_err = client2
        .recv_next_frame()
        .await
        .expect_err("mid-session AccessDenied must surface as TransportError::AccessDenied");
    assert_eq!(
        recv_err,
        TransportError::AccessDenied("live revocation by owner".to_string())
    );
    assert_eq!(client2.latest_permissions_bits(), Some(0x0000_0001));

    host_cancel_task.await.unwrap();
    client2.close();
}

#[test]
fn keyframe_fec_reinforcement_policy_targets_elevated_rtt_and_lossy_links_only() {
    use quickmote_transport::session::should_reinforce_keyframe_fec;

    // Clean LAN (< 15 ms RTT, 0 lost packets): zero extra overhead for both keyframes and deltas.
    for rtt_ms in [0, 1, 5, 14] {
        let rtt = Duration::from_millis(rtt_ms);
        assert!(
            !should_reinforce_keyframe_fec(true, rtt, 0),
            "clean {rtt_ms} ms LAN keyframe should not reinforce FEC"
        );
        assert!(
            !should_reinforce_keyframe_fec(false, rtt, 0),
            "clean {rtt_ms} ms LAN delta frame should not reinforce FEC"
        );
    }

    // Sub-15 ms fractional RTT (14.999 ms) stays below the 15 ms threshold.
    assert!(!should_reinforce_keyframe_fec(
        true,
        Duration::from_micros(14_999),
        0
    ));

    // Wi-Fi / elevated RTT (>= 15 ms): reinforce keyframes only, never delta frames.
    for rtt_ms in [15, 20, 35, 80] {
        let rtt = Duration::from_millis(rtt_ms);
        assert!(
            should_reinforce_keyframe_fec(true, rtt, 0),
            "{rtt_ms} ms keyframe must reinforce FEC parity"
        );
        assert!(
            !should_reinforce_keyframe_fec(false, rtt, 0),
            "{rtt_ms} ms delta frame must never reinforce FEC parity"
        );
    }

    // Any observed packet loss triggers keyframe reinforcement even on low-RTT links,
    // while delta frames remain unreinforced.
    for rtt_ms in [0, 2, 14, 30] {
        let rtt = Duration::from_millis(rtt_ms);
        assert!(
            should_reinforce_keyframe_fec(true, rtt, 1),
            "lossy {rtt_ms} ms keyframe must reinforce FEC parity"
        );
        assert!(
            !should_reinforce_keyframe_fec(false, rtt, 5),
            "lossy {rtt_ms} ms delta frame must never reinforce FEC parity"
        );
    }
}

#[test]
fn duplicate_keyframe_fec_parity_datagrams_reassemble_cleanly_and_survive_parity_burst_loss() {
    use quickmote_protocol::{
        fragment_encoded_packet_with_fec, parse_video_datagram, FrameReassembler, FLAG_FEC_PARITY,
    };

    let keyframe = sample_keyframe_packet(1, 24_000);
    let fragments = fragment_encoded_packet_with_fec(&keyframe, TAILSCALE_SAFE_DATAGRAM_BYTES)
        .expect("fragment keyframe with FEC");
    let parity_only: Vec<Vec<u8>> = fragments
        .iter()
        .filter(|frag| {
            parse_video_datagram(frag)
                .is_ok_and(|(header, _)| (header.flags & FLAG_FEC_PARITY) != 0)
        })
        .cloned()
        .collect();
    assert!(
        !parity_only.is_empty(),
        "multi-fragment keyframe must include XOR FEC parity datagrams"
    );

    // Case 1: Full keyframe + second pass of duplicate parity datagrams reassembles cleanly
    // with zero errors, zero drops, and no spurious keyframe requests.
    let mut reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut delivered = Vec::new();
    let mut now_us = 1_000u64;
    for dgram in fragments.iter().chain(parity_only.iter()) {
        let out = reassembler
            .push_datagram(dgram, now_us)
            .expect("duplicate parity datagram must be accepted cleanly");
        assert!(
            out.dropped.is_empty(),
            "duplicate parity datagrams must not record drops: {:?}",
            out.dropped
        );
        assert!(!out.request_keyframe);
        delivered.extend(out.ready_frames);
        now_us += 10;
    }
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].sequence, keyframe.sequence);
    assert!(delivered[0].is_keyframe);
    assert_eq!(delivered[0].payload, keyframe.payload);

    // Case 2: Burst drop hits both data fragment 0 AND the first pass of parity datagram 0;
    // the reinforced second pass of parity datagrams still recovers the keyframe intact.
    let mut burst_reassembler = FrameReassembler::new(FrameReassemblerConfig::low_latency());
    let mut burst_delivered = Vec::new();
    let mut burst_now_us = 1_000u64;
    let mut dropped_first_parity_zero = false;
    for dgram in &fragments {
        let (header, _) = parse_video_datagram(dgram).expect("valid datagram");
        if !header.is_fec_parity() && header.frag_idx == 0 {
            continue;
        }
        if header.is_fec_parity() && header.frag_idx == 0 && !dropped_first_parity_zero {
            dropped_first_parity_zero = true;
            continue;
        }
        let out = burst_reassembler
            .push_datagram(dgram, burst_now_us)
            .expect("first pass datagram accepted");
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        burst_delivered.extend(out.ready_frames);
        burst_now_us += 10;
    }
    assert!(dropped_first_parity_zero);
    assert!(
        burst_delivered.is_empty(),
        "keyframe cannot complete before reinforced parity pass arrives"
    );

    for dgram in &parity_only {
        let out = burst_reassembler
            .push_datagram(dgram, burst_now_us)
            .expect("reinforced parity pass accepted");
        assert!(out.dropped.is_empty());
        assert!(!out.request_keyframe);
        burst_delivered.extend(out.ready_frames);
        burst_now_us += 10;
    }
    assert_eq!(burst_delivered.len(), 1);
    assert_eq!(burst_delivered[0].sequence, keyframe.sequence);
    assert!(burst_delivered[0].is_keyframe);
    assert_eq!(burst_delivered[0].payload, keyframe.payload);
}

#[tokio::test]
async fn selective_nack_retransmits_only_two_missing_fragments_in_same_fec_block() {
    use quickmote_transport::{ImpairedDatagramShaper, NetworkImpairmentConfig};

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::VIDEO_FEC);

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server for NACK test");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    // 12 KiB keyframe spans ~12 data fragments + 2 interleaved XOR FEC parity datagrams.
    // Dropping data fragments 0 and 2 hits the SAME even-lane XOR FEC group so FEC alone cannot
    // recover frame 1, exercising client NACK emission and host RetransmitCache retransmission.
    let keyframe = sample_keyframe_packet(1, 12_000);
    let followup_pframe = sample_pframe_packet(2, 400);
    let expected_packets = [keyframe.clone(), followup_pframe.clone()];

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept host session");
        let mut shaper =
            ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0, 2]))
                .expect("valid partial loss shaper");

        let sent_kf = host
            .send_video_packet_impaired(&keyframe, &mut shaper)
            .await
            .expect("send impaired keyframe");
        assert!(sent_kf >= 10, "expected >= 10 transmitted datagrams");

        // Wait > 10 ms so the client's 10 ms gap threshold elapses, then send frame 2 so the
        // client processes a datagram and emits ControlMessage::Nack for frame 1.
        tokio::time::sleep(Duration::from_millis(12)).await;
        host.send_video_packet(&followup_pframe)
            .expect("send follow-up p-frame");

        // Host must receive ControlMessage::Nack for frame 1 requesting ONLY fragments [0, 2]
        // and retransmit exactly those 2 fragments from its RetransmitCache.
        let nack_event = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("host should receive Nack promptly")
            .expect("handle_control_once ok");
        assert_eq!(
            nack_event,
            HostControlEvent::NackRequested {
                frame_seq: 1,
                missing_fragments: vec![0, 2],
                retransmitted: 2,
            }
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        host.send_session_end("nack recovery complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(40)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect");

    let mut received = Vec::new();
    let ended_reason = loop {
        match tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
            .await
            .expect("recv_next_frame should not hang")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame {
                frame,
                dropped,
                keyframe_requested,
                ..
            } => {
                assert!(
                    dropped.is_empty(),
                    "NACK recovery must avoid dependency/incomplete drops, got {dropped:?}"
                );
                assert!(
                    !keyframe_requested,
                    "NACK recovery must complete frame without triggering KeyframeRequest"
                );
                received.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(ended_reason, "nack recovery complete");
    assert_eq!(client.nack_requests_sent(), 1);
    // Once the first retransmitted fragment arrives, the buffered XOR FEC parity can immediately
    // recover the second missing fragment in the same lane without waiting for the second packet.
    assert!(client.fec_recovered_frames() <= 1);
    assert_eq!(received.len(), expected_packets.len());
    for (got, expected) in received.iter().zip(expected_packets.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.payload, expected.payload);
    }

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[tokio::test]
async fn trailing_loss_without_subsequent_frame_wakes_nack_timer_and_recovers_frame() {
    use quickmote_transport::{ImpairedDatagramShaper, NetworkImpairmentConfig};

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    // Disable FEC so dropping the final two trailing fragments requires timer-driven NACK recovery.
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST);

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server for trailing-loss NACK timer test");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let keyframe = sample_keyframe_packet(1, 12_000);
    let expected_keyframe = keyframe.clone();

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept host session");
        let total_frags = fragment_encoded_packet(&keyframe, host.max_datagram_size())
            .expect("fragment keyframe")
            .len();
        assert!(total_frags >= 4, "expected multi-fragment keyframe");
        let trailing_indices = vec![total_frags - 2, total_frags - 1];
        let expected_missing: Vec<u16> = trailing_indices
            .iter()
            .map(|&idx| u16::try_from(idx).unwrap())
            .collect();

        let mut shaper = ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(
            trailing_indices,
        ))
        .expect("valid partial loss shaper");

        let sent = host
            .send_video_packet_impaired(&keyframe, &mut shaper)
            .await
            .expect("send impaired keyframe");
        assert_eq!(sent, total_frags - 2);

        // Do NOT send any subsequent frame: client must wake up via its NACK timer on its own.
        let nack_event = tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
            .await
            .expect("host should receive timer-driven Nack promptly")
            .expect("handle_control_once ok");
        assert_eq!(
            nack_event,
            HostControlEvent::NackRequested {
                frame_seq: 1,
                missing_fragments: expected_missing,
                retransmitted: 2,
            }
        );

        // Also verify RetransmitCache deduplicates repeated frag_idx values in a single NACK.
        let dup_nack_event =
            tokio::time::timeout(Duration::from_secs(3), host.handle_control_once())
                .await
                .expect("host should receive duplicate-index Nack")
                .expect("handle_control_once ok");
        assert_eq!(
            dup_nack_event,
            HostControlEvent::NackRequested {
                frame_seq: 1,
                missing_fragments: vec![0, 1, 0, 1, 0],
                retransmitted: 2,
            }
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        host.send_session_end("trailing nack recovery complete")
            .await
            .expect("send session end");
        tokio::time::sleep(Duration::from_millis(40)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect");

    let event = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("recv_next_frame should wake on NACK timer and recover frame")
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
                "timer-driven NACK recovery must avoid drops, got {dropped:?}"
            );
            assert!(
                !keyframe_requested,
                "timer-driven NACK recovery must not trigger KeyframeRequest"
            );
            assert_eq!(frame.sequence, expected_keyframe.sequence);
            assert!(frame.is_keyframe);
            assert_eq!(frame.payload, expected_keyframe.payload);
        }
        other => panic!("expected recovered Frame event, got {other:?}"),
    }
    assert_eq!(client.nack_requests_sent(), 1);

    // Send a NACK with duplicate fragment indices to verify RetransmitCache deduplication.
    client
        .send_nack(1, vec![0, 1, 0, 1, 0])
        .await
        .expect("send duplicate-index NACK");

    let end_event = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("recv session end")
        .expect("recv_next_frame ok");
    assert_eq!(
        end_event,
        ClientRecvEvent::Ended {
            reason: "trailing nack recovery complete".to_string(),
        }
    );

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[tokio::test]
async fn split_host_control_session_handles_nack_concurrently_and_increments_nack_recovered_frames()
{
    use quickmote_transport::{
        HostControlSession, ImpairedDatagramShaper, NetworkImpairmentConfig,
    };

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    // Disable FEC so recovery of dropped fragments proves concurrent NACK retransmission
    // and increments `client.nack_recovered_frames()` to 1.
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST);

    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server for split HostControlSession NACK test");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let keyframe = sample_keyframe_packet(1, 12_000);
    let pframe = sample_pframe_packet(2, 1_200);
    let expected_packets = [keyframe.clone(), pframe.clone()];

    let host_task = tokio::spawn(async move {
        let mut host = server.accept_session().await.expect("accept host session");
        let mut control: HostControlSession = host
            .take_control_session()
            .expect("first take_control_session returns Some");
        assert!(
            host.take_control_session().is_none(),
            "second take_control_session must return None"
        );
        assert!(
            matches!(
                host.handle_control_once().await,
                Err(TransportError::SessionEnded(_))
            ),
            "handle_control_once after take_control_session must report SessionEnded"
        );

        let control_task = tokio::spawn(async move {
            let nack_event =
                tokio::time::timeout(Duration::from_secs(3), control.handle_control_once())
                    .await
                    .expect("concurrent control task should receive Nack promptly")
                    .expect("handle_control_once ok");
            assert_eq!(
                nack_event,
                HostControlEvent::NackRequested {
                    frame_seq: 1,
                    missing_fragments: vec![0, 2],
                    retransmitted: 2,
                }
            );
            control
        });

        let mut shaper =
            ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0, 2]))
                .expect("valid partial loss shaper");
        host.send_video_packet_impaired(&keyframe, &mut shaper)
            .await
            .expect("send impaired keyframe");

        // Concurrently continue sending follow-up video while the independent control task
        // services the client's NACK from the shared RetransmitCache.
        tokio::time::sleep(Duration::from_millis(12)).await;
        host.send_video_packet_paced(&pframe)
            .await
            .expect("send follow-up p-frame");

        let mut control = control_task.await.expect("control task completed cleanly");
        tokio::time::sleep(Duration::from_millis(20)).await;
        control
            .send_session_end("split control nack complete")
            .await
            .expect("send session end via HostControlSession");
        tokio::time::sleep(Duration::from_millis(40)).await;
        host.close();
        server.close();
    });

    let mut client = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await
    .expect("client connect");

    let mut received = Vec::new();
    let ended_reason = loop {
        match tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
            .await
            .expect("recv_next_frame should not hang")
            .expect("recv_next_frame ok")
        {
            ClientRecvEvent::Frame {
                frame,
                dropped,
                keyframe_requested,
                ..
            } => {
                assert!(
                    dropped.is_empty(),
                    "concurrent NACK recovery must avoid drops, got {dropped:?}"
                );
                assert!(
                    !keyframe_requested,
                    "concurrent NACK recovery must not trigger KeyframeRequest"
                );
                received.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(ended_reason, "split control nack complete");
    assert_eq!(client.nack_requests_sent(), 1);
    assert_eq!(client.nack_recovered_frames(), 1);
    assert_eq!(client.fec_recovered_frames(), 0);
    assert_eq!(received.len(), expected_packets.len());
    for (got, expected) in received.iter().zip(expected_packets.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.payload, expected.payload);
    }

    client.close();
    host_task.await.expect("host task completed cleanly");
}

#[tokio::test]
async fn idle_nack_timer_recovers_a_completely_lost_delta_from_the_host_cache() {
    use quickmote_transport::{ImpairedDatagramShaper, NetworkImpairmentConfig};

    let features = FeatureFlags::VIDEO_HEVC
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::VIDEO_FEC);
    let mut offer = default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features);
    offer.codecs = vec![Codec::Hevc];
    let server = QuicVideoServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        HostStreamConfig {
            offer: offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let (mut host, mut client) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server.local_addr().unwrap(),
            ClientConnectConfig {
                offer,
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(server.fingerprint()),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .unwrap();
    let key = sample_hevc_packet(0, 500);
    let lost = sample_hevc_packet(1, 400);
    let next = sample_hevc_packet(2, 6_000);
    tokio::time::timeout(Duration::from_secs(3), async {
        host.send_video_packet_paced(&key).await.unwrap();
        assert!(matches!(
            client.recv_next_frame().await.unwrap(),
            ClientRecvEvent::Frame { .. }
        ));
        let mut shaper =
            ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0]))
                .unwrap();
        assert_eq!(
            host.send_video_packet_impaired(&lost, &mut shaper)
                .await
                .unwrap(),
            0
        );
        host.send_video_packet_paced(&next).await.unwrap();

        // No more traffic. Only the receiver timer can ask for the missing frame.
        let handle = async {
            assert_eq!(
                host.handle_control_once().await.unwrap(),
                HostControlEvent::NackRequested {
                    frame_seq: 1,
                    missing_fragments: vec![0],
                    retransmitted: 1,
                }
            );
        };
        let receive = async {
            for packet in [lost, next] {
                let ClientRecvEvent::Frame {
                    frame,
                    dropped,
                    keyframe_requested,
                    ..
                } = client.recv_next_frame().await.unwrap()
                else {
                    panic!("stream ended during recovery");
                };
                assert_eq!(frame.sequence, packet.sequence);
                assert_eq!(frame.payload, packet.payload);
                assert!(dropped.is_empty());
                assert!(!keyframe_requested);
            }
        };
        tokio::join!(handle, receive);
    })
    .await
    .expect("lost delta should be recovered promptly");
    assert_eq!(client.nack_requests_sent(), 1);
    assert_eq!(client.nack_recovered_frames(), 1);
}

#[tokio::test]
async fn stream_resolver_receives_client_hello_stream_preferences() {
    use quickmote_transport::{ClientStreamPreferences, IncomingPeerConnectionWithState};

    let features = FeatureFlags::VIDEO_HEVC.union(FeatureFlags::KEYFRAME_REQUEST);
    let mut offer = default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features);
    offer.codecs = vec![Codec::Hevc];

    let server = QuicVideoServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        HostStreamConfig {
            offer: offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let server_addr = server.local_addr().expect("server addr");
    let server_fp = server.fingerprint();

    let expected_prefs = ClientStreamPreferences {
        preferred_width: 2560,
        preferred_height: 1440,
        preferred_fps: 120,
    };

    let host_offer = offer.clone();
    let accept_fut = server.accept_session_or_pair_with_stream_resolver(
        |_peer_fp, _client_offer| Ok(FeatureFlags::from_bits(u32::MAX)),
        |_peer_fp, _remote, _code, _name| Err("pairing disabled".to_string()),
        move |_peer_fp, _client_offer, client_prefs| async move {
            let resolved_video = VideoStreamParams {
                width: client_prefs.preferred_width,
                height: client_prefs.preferred_height,
                fps: client_prefs.preferred_fps,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            };
            Ok((host_offer, resolved_video, client_prefs))
        },
    );

    let connect_fut = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer,
            preferred_width: expected_prefs.preferred_width,
            preferred_height: expected_prefs.preferred_height,
            preferred_fps: expected_prefs.preferred_fps,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    );

    let (accepted, client) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(accept_fut, connect_fut)
    })
    .await
    .expect("handshake should not time out")
    .expect("handshake should succeed");

    let IncomingPeerConnectionWithState::Session { session, state } = accepted else {
        panic!("expected streaming session outcome");
    };

    assert_eq!(state, expected_prefs);
    assert_eq!(client.video_params().width, expected_prefs.preferred_width);
    assert_eq!(
        client.video_params().height,
        expected_prefs.preferred_height
    );
    assert_eq!(client.video_params().fps, expected_prefs.preferred_fps);

    client.close();
    session.close();
    server.close();
}

#[tokio::test]
async fn initial_sync_retry_recovers_when_first_frame_is_completely_lost() {
    let features = FeatureFlags::VIDEO_HEVC.union(FeatureFlags::KEYFRAME_REQUEST);
    let mut offer = default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features);
    offer.codecs = vec![Codec::Hevc];

    let server = QuicVideoServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        HostStreamConfig {
            offer: offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let (mut host, mut client) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server.local_addr().expect("local addr"),
            ClientConnectConfig {
                offer,
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(server.fingerprint()),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .expect("connect");

    client.set_initial_sync_retry_interval(Some(Duration::from_millis(80)));
    let mut recovery_idr = sample_hevc_packet(0, 2_000);
    recovery_idr.sequence = 1;

    tokio::time::timeout(Duration::from_secs(3), async {
        // Host intentionally sends no initial frame (simulating a dropped Frame 0 on a static
        // host window). Client must automatically emit InitialSync KeyframeRequest and decode
        // the recovery IDR once the host responds.
        let host_task = async {
            assert_eq!(
                host.handle_control_once().await.expect("control"),
                HostControlEvent::KeyframeRequested {
                    reason: KeyframeRequestReason::InitialSync,
                    last_good_sequence: None,
                }
            );
            host.send_video_packet_paced(&recovery_idr)
                .await
                .expect("send recovery IDR");
        };
        let client_task = async {
            let ClientRecvEvent::Frame {
                frame,
                keyframe_requested,
                ..
            } = client.recv_next_frame().await.expect("recv recovery frame")
            else {
                panic!("expected recovered frame");
            };
            assert!(keyframe_requested);
            assert!(frame.is_keyframe);
            assert_eq!(frame.sequence, recovery_idr.sequence);
            assert_eq!(frame.payload, recovery_idr.payload);
        };
        tokio::join!(host_task, client_task);
    })
    .await
    .expect("initial sync retry must recover when first frame is missing");

    // Once the first frame has been delivered, initial-sync retry must stop firing.
    let idle_ctrl = tokio::time::timeout(Duration::from_millis(200), host.handle_control_once());
    let idle_recv = tokio::time::timeout(Duration::from_millis(200), client.recv_next_frame());
    let (ctrl_res, recv_res) = tokio::join!(idle_ctrl, idle_recv);
    assert!(
        ctrl_res.is_err(),
        "no further InitialSync requests should fire after first frame arrives"
    );
    assert!(recv_res.is_err());

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn consumer_retry_survives_deltas_and_a_static_desktop_until_idr_enqueued() {
    let features = FeatureFlags::VIDEO_HEVC.union(FeatureFlags::KEYFRAME_REQUEST);
    let mut offer = default_offer(ProtocolVersion::CURRENT, ProtocolVersion::CURRENT, features);
    offer.codecs = vec![Codec::Hevc];

    let server = QuicVideoServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        HostStreamConfig {
            offer: offer.clone(),
            video: default_video_params(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind server");
    let (mut host, mut client) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server.local_addr().expect("local addr"),
            ClientConnectConfig {
                offer,
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(server.fingerprint()),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .expect("connect");

    host.send_video_packet_paced(&sample_hevc_packet(0, 1000))
        .await
        .unwrap();
    client.recv_next_frame().await.unwrap();
    client.request_consumer_keyframe(Some(0)).await.unwrap();
    let expected = HostControlEvent::KeyframeRequested {
        reason: KeyframeRequestReason::ClientBackpressure,
        last_good_sequence: Some(0),
    };
    assert_eq!(host.handle_control_once().await.unwrap(), expected);
    // Ignore the immediate request. Receiving another frame must not disarm the retry.
    host.send_video_packet_paced(&sample_hevc_packet(1, 1000))
        .await
        .unwrap();
    client.recv_next_frame().await.unwrap();
    assert!(client.awaiting_consumer_keyframe());
    tokio::time::timeout(Duration::from_secs(2), async {
        let respond = async {
            assert_eq!(host.handle_control_once().await.unwrap(), expected);
            let mut idr = sample_hevc_packet(0, 1000);
            idr.sequence = 2;
            host.send_video_packet_paced(&idr).await.unwrap();
        };
        let ((), event) = tokio::join!(respond, client.recv_next_frame());
        let ClientRecvEvent::Frame {
            frame,
            keyframe_requested,
            ..
        } = event.unwrap()
        else {
            panic!("expected replacement keyframe");
        };
        assert!(keyframe_requested && frame.is_keyframe);
    })
    .await
    .unwrap();
    assert!(client.awaiting_consumer_keyframe());
    client.consumer_keyframe_queued();
    assert!(!client.awaiting_consumer_keyframe());
    let idle = Duration::from_millis(400);
    let (control, video) = tokio::join!(
        tokio::time::timeout(idle, host.handle_control_once()),
        tokio::time::timeout(idle, client.recv_next_frame())
    );
    assert!(control.is_err() && video.is_err());
}
