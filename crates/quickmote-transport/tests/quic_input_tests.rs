use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    ButtonState, FeatureFlags, FrameReassemblerConfig, InputEvent, InputEventPayload, KeyState,
    ModifierFlags, MouseButton, NegotiationOffer, PointerPositionDatagram, ProtocolError,
    ProtocolVersion, TrafficClass, MAX_INPUT_EVENT_BYTES, POINTER_DATAGRAM_CHANNEL,
};
use quickmote_transport::{
    build_client_crypto_config, build_server_crypto_config, build_transport_config,
    write_input_event, ClientConnectConfig, ClientPointerSender, ClientRecvEvent,
    ClientVideoSession, EphemeralIdentity, HostInputEvent, HostStreamConfig, HostVideoSession,
    InputStreamReader, NetworkPolicy, QuicVideoServer, TransportError, TrustPolicy,
    VideoStreamParams,
};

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
    host_features: FeatureFlags,
    client_features: FeatureFlags,
) -> (QuicVideoServer, HostVideoSession, ClientVideoSession) {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = QuicVideoServer::bind(
        bind_addr,
        HostStreamConfig {
            offer: default_offer(host_features),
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
                offer: default_offer(client_features),
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::default(),
            },
        )
    );

    let host = host_res.expect("host accept_session");
    let client = client_res.expect("client connect");
    (server, host, client)
}

#[tokio::test]
async fn input_control_negotiated_when_both_peers_advertise_feature() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    assert!(host.input_enabled());
    assert!(client.input_enabled());
    assert!(host
        .negotiated()
        .active_features
        .contains(FeatureFlags::INPUT_CONTROL));
    assert!(client
        .negotiated()
        .active_features
        .contains(FeatureFlags::INPUT_CONTROL));

    let receiver = host
        .take_input_receiver()
        .expect("host input receiver available");
    let sender = client
        .take_input_sender()
        .expect("client input sender available");
    assert!(receiver.is_enabled());
    assert!(sender.is_enabled());
    assert_eq!(receiver.dropped_out_of_order_pointers(), 0);
    assert_eq!(sender.stream_priority(), None);

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn input_control_disabled_when_host_omits_feature_without_affecting_video() {
    let host_features = FeatureFlags::VIDEO_H264;
    let client_features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(host_features, client_features).await;

    assert!(!host.input_enabled());
    assert!(!client.input_enabled());
    assert!(matches!(
        host.take_input_receiver(),
        Err(TransportError::InputDisabled)
    ));
    assert!(matches!(
        client.take_input_sender(),
        Err(TransportError::InputDisabled)
    ));

    // Video streaming continues to work cleanly with input disabled.
    let keyframe = sample_keyframe_packet(1, 2_400);
    host.send_video_packet(&keyframe)
        .expect("send video packet");
    let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("recv_next_frame timed out")
        .expect("recv_next_frame ok");
    match evt {
        ClientRecvEvent::Frame { frame, .. } => {
            assert_eq!(frame.sequence, 1);
            assert!(frame.is_keyframe);
            assert_eq!(frame.payload, keyframe.payload);
        }
        other => panic!("expected Frame, got {other:?}"),
    }

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn input_control_disabled_when_client_omits_feature_without_affecting_video() {
    let host_features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let client_features = FeatureFlags::VIDEO_H264;
    let (server, mut host, mut client) = connect_pair(host_features, client_features).await;

    assert!(!host.input_enabled());
    assert!(!client.input_enabled());
    assert!(matches!(
        host.take_input_receiver(),
        Err(TransportError::InputDisabled)
    ));
    assert!(matches!(
        client.take_input_sender(),
        Err(TransportError::InputDisabled)
    ));

    let keyframe = sample_keyframe_packet(7, 1_500);
    host.send_video_packet(&keyframe)
        .expect("send video packet");
    let evt = tokio::time::timeout(Duration::from_secs(3), client.recv_next_frame())
        .await
        .expect("recv_next_frame timed out")
        .expect("recv_next_frame ok");
    assert!(matches!(
        evt,
        ClientRecvEvent::Frame { frame, .. } if frame.sequence == 7 && frame.payload == keyframe.payload
    ));

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn pointer_position_datagrams_deliver_exact_coords_and_timestamps_on_channel_1() {
    assert_eq!(
        TrafficClass::PointerPosition.datagram_channel_id(),
        Some(POINTER_DATAGRAM_CHANNEL)
    );

    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut receiver = host.take_input_receiver().expect("take receiver");
    let sender = client.take_input_sender().expect("take sender");

    let samples = vec![
        PointerPositionDatagram {
            sequence: 1,
            x_norm: 0,
            y_norm: 0,
            client_ts_us: 10_000,
        },
        PointerPositionDatagram {
            sequence: 2,
            x_norm: 32_768,
            y_norm: 16_384,
            client_ts_us: 18_000,
        },
        PointerPositionDatagram {
            sequence: 3,
            x_norm: u16::MAX,
            y_norm: u16::MAX,
            client_ts_us: 26_000,
        },
        PointerPositionDatagram {
            sequence: 4,
            x_norm: 12_345,
            y_norm: 54_321,
            client_ts_us: 34_000,
        },
    ];

    // Send pointer datagrams before any reliable stream is opened (must not deadlock accept_uni).
    for &sample in &samples {
        sender
            .send_pointer_position(sample)
            .expect("send pointer datagram");
    }

    let mut received = Vec::with_capacity(samples.len());
    for _ in 0..samples.len() {
        let evt = tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
            .await
            .expect("recv_input timed out")
            .expect("recv_input ok");
        match evt {
            HostInputEvent::Pointer(pos) => received.push(pos),
            other => panic!("expected Pointer, got {other:?}"),
        }
    }

    assert_eq!(received, samples);
    assert_eq!(receiver.dropped_out_of_order_pointers(), 0);
    assert_eq!(sender.stream_priority(), None);

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn out_of_order_and_duplicate_pointer_datagrams_are_dropped_by_host_receiver() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut receiver = host.take_input_receiver().expect("take receiver");
    let sender = client.take_input_sender().expect("take sender");

    let sent = [
        PointerPositionDatagram {
            sequence: 10,
            x_norm: 1_000,
            y_norm: 2_000,
            client_ts_us: 100_000,
        },
        // Stale sequence (older than 10)
        PointerPositionDatagram {
            sequence: 5,
            x_norm: 500,
            y_norm: 500,
            client_ts_us: 90_000,
        },
        // Duplicate sequence (equal to 10)
        PointerPositionDatagram {
            sequence: 10,
            x_norm: 1_000,
            y_norm: 2_000,
            client_ts_us: 100_000,
        },
        PointerPositionDatagram {
            sequence: 11,
            x_norm: 3_000,
            y_norm: 4_000,
            client_ts_us: 108_000,
        },
        // Stale sequence (older than 11)
        PointerPositionDatagram {
            sequence: 9,
            x_norm: 900,
            y_norm: 900,
            client_ts_us: 99_000,
        },
        PointerPositionDatagram {
            sequence: 12,
            x_norm: 5_000,
            y_norm: 6_000,
            client_ts_us: 116_000,
        },
    ];

    for &pos in &sent {
        sender.send_pointer_position(pos).expect("send pointer");
    }

    let mut accepted = Vec::new();
    for _ in 0..3 {
        let evt = tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
            .await
            .expect("recv_input timed out")
            .expect("recv_input ok");
        match evt {
            HostInputEvent::Pointer(pos) => accepted.push(pos),
            other => panic!("expected Pointer, got {other:?}"),
        }
    }

    let accepted_seqs: Vec<u64> = accepted.iter().map(|p| p.sequence).collect();
    assert_eq!(accepted_seqs, vec![10, 11, 12]);
    assert_eq!(receiver.dropped_out_of_order_pointers(), 3);

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn reliable_input_stream_delivers_all_variants_including_polish_utf8_with_priority_30() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut receiver = host.take_input_receiver().expect("take receiver");
    let mut sender = client.take_input_sender().expect("take sender");

    let expected_events = vec![
        InputEvent {
            sequence: 1,
            client_ts_us: 1_000,
            payload: InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x_norm: 10_000,
                y_norm: 20_000,
            },
        },
        InputEvent {
            sequence: 2,
            client_ts_us: 1_500,
            payload: InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Released,
                x_norm: 10_000,
                y_norm: 20_000,
            },
        },
        InputEvent {
            sequence: 3,
            client_ts_us: 2_000,
            payload: InputEventPayload::MouseScroll {
                dx_120: -60,
                dy_120: 240,
            },
        },
        InputEvent {
            sequence: 4,
            client_ts_us: 2_500,
            payload: InputEventPayload::KeyEvent {
                evdev_code: 30, // KEY_A
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL.union(ModifierFlags::SHIFT),
            },
        },
        InputEvent {
            sequence: 5,
            client_ts_us: 2_800,
            payload: InputEventPayload::KeyEvent {
                evdev_code: 30,
                state: KeyState::Repeat,
                modifiers: ModifierFlags::CTRL.union(ModifierFlags::SHIFT),
            },
        },
        InputEvent {
            sequence: 6,
            client_ts_us: 3_000,
            payload: InputEventPayload::KeyEvent {
                evdev_code: 30,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        },
        InputEvent {
            sequence: 7,
            client_ts_us: 3_500,
            payload: InputEventPayload::UnicodeText {
                text: "zażółć gęślą jaźń".to_string(),
            },
        },
        InputEvent {
            sequence: 8,
            client_ts_us: 4_000,
            payload: InputEventPayload::UnicodeText {
                text: "ZAŻÓŁĆ GĘŚLĄ JAŹŃ".to_string(),
            },
        },
        InputEvent {
            sequence: 9,
            client_ts_us: 4_500,
            payload: InputEventPayload::ReleaseAll,
        },
    ];

    for event in &expected_events {
        sender
            .send_input_event(event)
            .await
            .expect("send reliable input event");
    }

    // Verify QUIC stream priority matches TrafficClass::InputEvents (30) and exceeds SessionControl (20).
    let input_priority = TrafficClass::InputEvents
        .quic_stream_priority()
        .expect("InputEvents has stream priority");
    let control_priority = TrafficClass::SessionControl
        .quic_stream_priority()
        .expect("SessionControl has stream priority");
    assert_eq!(input_priority, 30);
    assert!(input_priority > control_priority);
    assert_eq!(sender.stream_priority(), Some(input_priority));

    sender.finish();

    let mut received = Vec::with_capacity(expected_events.len());
    loop {
        let evt = tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
            .await
            .expect("recv_input timed out")
            .expect("recv_input ok");
        match evt {
            HostInputEvent::Event(ev) => received.push(ev),
            HostInputEvent::Closed { .. } => break,
            other => panic!("unexpected event: {other:?}"),
        }
    }

    assert_eq!(received, expected_events);

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn interleaved_pointer_datagrams_and_reliable_events_flow_without_starvation() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut receiver = host.take_input_receiver().expect("take receiver");
    let mut sender = client.take_input_sender().expect("take sender");

    let host_task = tokio::spawn(async move {
        let mut pointers = Vec::new();
        let mut events = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), receiver.recv_input())
                .await
                .expect("host recv_input timeout")
                .expect("host recv_input ok")
            {
                HostInputEvent::Pointer(pos) => pointers.push(pos),
                HostInputEvent::Event(ev) => events.push(ev),
                HostInputEvent::Closed { .. } => break,
            }
        }
        (pointers, events, receiver.dropped_out_of_order_pointers())
    });

    let mut expected_events = Vec::new();
    for i in 1u64..=10 {
        sender
            .send_pointer_position(PointerPositionDatagram {
                sequence: i,
                x_norm: (i as u16) * 5_000,
                y_norm: (i as u16) * 4_000,
                client_ts_us: i * 1_000,
            })
            .expect("send pointer");

        let ev = InputEvent {
            sequence: i,
            client_ts_us: i * 1_000 + 500,
            payload: if i % 2 == 0 {
                InputEventPayload::UnicodeText {
                    text: format!("łódź-{i}"),
                }
            } else {
                InputEventPayload::MouseButton {
                    button: MouseButton::Right,
                    state: ButtonState::Pressed,
                    x_norm: (i as u16) * 5_000,
                    y_norm: (i as u16) * 4_000,
                }
            },
        };
        sender
            .send_input_event(&ev)
            .await
            .expect("send reliable event");
        expected_events.push(ev);
    }

    // Wait briefly so loopback datagrams arrive before stream FIN triggers Closed.
    tokio::time::sleep(Duration::from_millis(20)).await;
    sender.finish();

    let (pointers, events, dropped) = host_task.await.expect("host task joined");
    assert_eq!(events, expected_events);
    assert_eq!(pointers.len(), 10);
    assert!(pointers.windows(2).all(|w| w[0].sequence < w[1].sequence));
    assert_eq!(dropped, 0);

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn concurrent_video_streaming_and_remote_input_over_same_quic_connection() {
    let features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut host_input_rx = host.take_input_receiver().expect("take host receiver");
    let mut client_input_tx = client.take_input_sender().expect("take client sender");

    let video_packets: Vec<EncodedPacket> = (1u64..=20)
        .map(|seq| {
            if seq == 1 || seq == 11 {
                sample_keyframe_packet(seq, 5_600)
            } else {
                sample_pframe_packet(seq, 1_900)
            }
        })
        .collect();
    let expected_video = video_packets.clone();

    let expected_input_events: Vec<InputEvent> = (1u64..=15)
        .map(|seq| InputEvent {
            sequence: seq,
            client_ts_us: seq * 2_000,
            payload: match seq % 5 {
                0 => InputEventPayload::ReleaseAll,
                1 => InputEventPayload::MouseButton {
                    button: MouseButton::Left,
                    state: ButtonState::Pressed,
                    x_norm: (seq as u16) * 3_000,
                    y_norm: (seq as u16) * 2_000,
                },
                2 => InputEventPayload::MouseScroll {
                    dx_120: 120,
                    dy_120: -120,
                },
                3 => InputEventPayload::KeyEvent {
                    evdev_code: 28, // KEY_ENTER
                    state: KeyState::Pressed,
                    modifiers: ModifierFlags::ALT_GR,
                },
                _ => InputEventPayload::UnicodeText {
                    text: format!("zażółć gęślą jaźń #{seq}"),
                },
            },
        })
        .collect();
    let input_events_to_send = expected_input_events.clone();

    // Task 1: Host streams 20 multi-fragment video frames to client.
    let host_video_task = tokio::spawn(async move {
        for packet in &video_packets {
            host.send_video_packet_paced(packet)
                .await
                .expect("send paced video packet");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        host.send_session_end("concurrent test done")
            .await
            .expect("send session end");
        host
    });

    // Task 2: Host receives pointer datagrams and reliable input events concurrently.
    let host_input_task = tokio::spawn(async move {
        let mut pointers = Vec::new();
        let mut events = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(10), host_input_rx.recv_input())
                .await
                .expect("host_input_rx timeout")
                .expect("host_input_rx ok")
            {
                HostInputEvent::Pointer(pos) => pointers.push(pos),
                HostInputEvent::Event(ev) => events.push(ev),
                HostInputEvent::Closed { .. } => break,
            }
        }
        (pointers, events)
    });

    // Task 3: Client sends 25 pointer datagrams + 15 reliable input events concurrently.
    let client_input_task = tokio::spawn(async move {
        for seq in 1u64..=25 {
            client_input_tx
                .send_pointer_position(PointerPositionDatagram {
                    sequence: seq,
                    x_norm: (seq as u16) * 2_500,
                    y_norm: (seq as u16) * 1_800,
                    client_ts_us: seq * 1_000,
                })
                .expect("send pointer position");
            if let Some(ev) = input_events_to_send.get((seq - 1) as usize) {
                client_input_tx
                    .send_input_event(ev)
                    .await
                    .expect("send input event");
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        client_input_tx.finish();
    });

    // Task 4 (current task): Client receives all 20 video frames.
    let mut received_frames = Vec::new();
    let end_reason = loop {
        match tokio::time::timeout(Duration::from_secs(10), client.recv_next_frame())
            .await
            .expect("client recv_next_frame timeout")
            .expect("client recv_next_frame ok")
        {
            ClientRecvEvent::Frame { frame, dropped, .. } => {
                assert!(dropped.is_empty());
                received_frames.push(frame);
            }
            ClientRecvEvent::Ended { reason } => break reason,
        }
    };

    assert_eq!(end_reason, "concurrent test done");
    assert_eq!(received_frames.len(), expected_video.len());
    for (got, expected) in received_frames.iter().zip(expected_video.iter()) {
        assert_eq!(got.sequence, expected.sequence);
        assert_eq!(got.is_keyframe, expected.is_keyframe);
        assert_eq!(got.payload, expected.payload);
    }

    client_input_task.await.expect("client input task");
    let (received_pointers, received_events) = host_input_task.await.expect("host input task");
    let host = host_video_task.await.expect("host video task");

    assert_eq!(received_events, expected_input_events);
    assert_eq!(received_pointers.len(), 25);
    assert!(received_pointers
        .windows(2)
        .all(|w| w[0].sequence < w[1].sequence));

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn taking_sender_or_receiver_twice_returns_error() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let _receiver = host
        .take_input_receiver()
        .expect("first take_input_receiver succeeds");
    let second_rx_err = host
        .take_input_receiver()
        .expect_err("second take_input_receiver must fail");
    assert!(matches!(second_rx_err, TransportError::InputStream(_)));

    let _sender = client
        .take_input_sender()
        .expect("first take_input_sender succeeds");
    let second_tx_err = client
        .take_input_sender()
        .expect_err("second take_input_sender must fail");
    assert!(matches!(second_tx_err, TransportError::InputStream(_)));

    client.close();
    host.close();
    server.close();
}

#[tokio::test]
async fn clean_stream_finish_and_connection_shutdown_produce_host_input_closed() {
    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);

    // Case A: Client opens stream, sends an event, then finishes stream cleanly.
    {
        let (server, mut host, mut client) = connect_pair(features, features).await;
        let mut receiver = host.take_input_receiver().expect("take receiver");
        let mut sender = client.take_input_sender().expect("take sender");

        let ev = InputEvent {
            sequence: 1,
            client_ts_us: 42,
            payload: InputEventPayload::ReleaseAll,
        };
        sender.send_input_event(&ev).await.expect("send event");
        sender.finish();

        // Calling send_input_event after finish returns SessionEnded rather than opening a second stream.
        let after_finish_err = sender
            .send_input_event(&ev)
            .await
            .expect_err("sending after finish must fail");
        assert!(matches!(after_finish_err, TransportError::SessionEnded(_)));

        let first = tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
            .await
            .expect("recv first")
            .expect("recv ok");
        assert_eq!(first, HostInputEvent::Event(ev));

        let closed = tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
            .await
            .expect("recv closed")
            .expect("closed ok");
        assert!(matches!(closed, HostInputEvent::Closed { .. }));

        client.close();
        host.close();
        server.close();
    }

    // Case B: Client closes the QUIC connection without ever opening the reliable input stream.
    {
        let (server, mut host, mut client) = connect_pair(features, features).await;
        let mut receiver = host.take_input_receiver().expect("take receiver");
        let _sender = client.take_input_sender().expect("take sender");

        let recv_task = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), receiver.recv_input())
                .await
                .expect("recv_input should observe connection close")
                .expect("clean connection close yields Ok(Closed)")
        });

        tokio::time::sleep(Duration::from_millis(15)).await;
        client.close();

        let closed = recv_task.await.expect("recv_task joined");
        assert!(matches!(closed, HostInputEvent::Closed { .. }));

        host.close();
        server.close();
    }
}

#[tokio::test]
async fn input_stream_reader_and_write_input_event_validate_framing_and_bounds() {
    let identity = EphemeralIdentity::generate("quickmote.local").expect("identity");
    let fp = identity.fingerprint();
    let transport = Arc::new(build_transport_config());

    let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(
        build_server_crypto_config(&identity).expect("server crypto"),
    ));
    server_cfg.transport_config(Arc::clone(&transport));

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_ep = quinn::Endpoint::server(server_cfg, bind_addr).expect("server endpoint");
    let server_addr = server_ep.local_addr().expect("server addr");

    let expected = InputEvent {
        sequence: 99,
        client_ts_us: 77_777,
        payload: InputEventPayload::UnicodeText {
            text: "ąćęłńóśźż".to_string(),
        },
    };
    let expected_clone = expected.clone();

    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap().await.unwrap();

        // Stream 1: valid event followed by zero-length prefix.
        let recv1 = conn.accept_uni().await.unwrap();
        let mut reader1 = InputStreamReader::new(recv1);
        let decoded = reader1.read_message().await.expect("read valid event");
        assert_eq!(decoded, expected_clone);

        let zero_err = reader1
            .read_message()
            .await
            .expect_err("zero length prefix must fail");
        assert!(matches!(
            zero_err,
            TransportError::Protocol(ProtocolError::EmptyPayload)
        ));

        // Stream 2: oversized length prefix (> MAX_INPUT_EVENT_BYTES).
        let recv2 = conn.accept_uni().await.unwrap();
        let mut reader2 = InputStreamReader::new(recv2);
        let big_err = reader2
            .read_message()
            .await
            .expect_err("oversized prefix must fail");
        assert!(matches!(
            big_err,
            TransportError::Protocol(ProtocolError::FrameTooLarge { .. })
        ));

        // Stream 3: truncated frame ending mid-payload.
        let recv3 = conn.accept_uni().await.unwrap();
        let mut reader3 = InputStreamReader::new(recv3);
        let trunc_err = reader3
            .read_message()
            .await
            .expect_err("mid-frame EOF must fail");
        assert!(matches!(trunc_err, TransportError::InputStream(_)));

        conn.close(0u32.into(), b"done");
        server_ep.close(0u32.into(), b"done");
    });

    let mut client_cfg = quinn::ClientConfig::new(Arc::new(
        build_client_crypto_config(TrustPolicy::PinnedFingerprint(fp)).expect("client crypto"),
    ));
    client_cfg.transport_config(transport);
    let mut client_ep = quinn::Endpoint::client(bind_addr).expect("client endpoint");
    client_ep.set_default_client_config(client_cfg);

    let conn = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .unwrap();

    // Stream 1
    let mut send1 = conn.open_uni().await.unwrap();
    write_input_event(&mut send1, &expected)
        .await
        .expect("write valid input event");
    send1.write_all(&0u32.to_be_bytes()).await.unwrap();
    let _ = send1.finish();

    // Stream 2
    let mut send2 = conn.open_uni().await.unwrap();
    let oversized = u32::try_from(MAX_INPUT_EVENT_BYTES + 1).unwrap();
    send2.write_all(&oversized.to_be_bytes()).await.unwrap();
    let _ = send2.finish();

    // Stream 3: declare 20 bytes, write only 5 bytes, then FIN.
    let mut send3 = conn.open_uni().await.unwrap();
    send3.write_all(&20u32.to_be_bytes()).await.unwrap();
    send3.write_all(&[1, 2, 3, 4, 5]).await.unwrap();
    let _ = send3.finish();

    server_task.await.expect("server task joined");
    conn.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

#[tokio::test]
async fn client_pointer_sender_sends_from_os_thread_concurrently_with_reliable_events() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<ClientPointerSender>();

    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL);
    let (server, mut host, mut client) = connect_pair(features, features).await;

    let mut receiver = host.take_input_receiver().expect("take receiver");
    let mut sender = client.take_input_sender().expect("take sender");
    let pointer_sender = sender.pointer_sender();
    assert!(pointer_sender.is_enabled());

    let host_task = tokio::spawn(async move {
        let mut pointers = Vec::new();
        let mut events = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), receiver.recv_input())
                .await
                .expect("host recv_input timeout")
                .expect("host recv_input ok")
            {
                HostInputEvent::Pointer(pos) => pointers.push(pos),
                HostInputEvent::Event(ev) => events.push(ev),
                HostInputEvent::Closed { .. } => break,
            }
        }
        (pointers, events, receiver.dropped_out_of_order_pointers())
    });

    // Spawn a plain OS thread (no Tokio runtime handle) to exercise the zero-hop datagram path
    // concurrently with reliable InputEvents from this Tokio task.
    let thread_pointer_sender = pointer_sender.clone();
    let pointer_thread = std::thread::spawn(move || {
        let mut assigned_sequences = Vec::with_capacity(20);
        for i in 1u16..=20 {
            let seq = thread_pointer_sender
                .send_pointer_position(i * 2_000, i * 1_500, u64::from(i) * 1_000)
                .expect("send pointer datagram from OS thread");
            assigned_sequences.push(seq);
            std::thread::sleep(Duration::from_millis(1));
        }
        assigned_sequences
    });

    let mut expected_events = Vec::with_capacity(10);
    for i in 1u64..=10 {
        let ev = InputEvent {
            sequence: i,
            client_ts_us: i * 2_000,
            payload: if i % 2 == 0 {
                InputEventPayload::UnicodeText {
                    text: format!("żółć-{i}"),
                }
            } else {
                InputEventPayload::MouseButton {
                    button: MouseButton::Left,
                    state: ButtonState::Pressed,
                    x_norm: (i as u16) * 4_000,
                    y_norm: (i as u16) * 3_000,
                }
            },
        };
        sender
            .send_input_event(&ev)
            .await
            .expect("send reliable input event");
        expected_events.push(ev);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let os_thread_sequences = pointer_thread.join().expect("pointer OS thread joined");
    assert_eq!(os_thread_sequences, (1u64..=20).collect::<Vec<_>>());

    // Sending an explicit pointer via ClientInputSender advances the shared atomic sequence counter
    // so subsequent ClientPointerSender datagrams remain strictly monotonic.
    sender
        .send_pointer_position(PointerPositionDatagram {
            sequence: 50,
            x_norm: 40_000,
            y_norm: 30_000,
            client_ts_us: 999_000,
        })
        .expect("send explicit pointer via ClientInputSender");
    let next_seq = pointer_sender
        .send_pointer_position(41_000, 31_000, 999_500)
        .expect("send follow-up pointer via ClientPointerSender");
    assert_eq!(next_seq, 51);

    // Wait briefly so loopback datagrams arrive before stream FIN triggers Closed.
    tokio::time::sleep(Duration::from_millis(25)).await;
    sender.finish();

    let (pointers, events, dropped) = host_task.await.expect("host task joined");
    assert_eq!(events, expected_events);
    assert_eq!(pointers.len(), 22);
    assert!(pointers.windows(2).all(|w| w[0].sequence < w[1].sequence));
    assert_eq!(pointers.first().expect("first pointer").sequence, 1);
    assert_eq!(pointers.last().expect("last pointer").sequence, 51);
    assert_eq!(dropped, 0);

    client.close();
    host.close();
    server.close();
}
