use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use quickmote_media::{Codec, EncoderBackendKind};
use quickmote_protocol::{
    ClipboardMessage, FeatureFlags, FrameReassemblerConfig, NegotiationOffer, ProtocolError,
    ProtocolVersion, TrafficClass, MAX_CLIPBOARD_TEXT_BYTES,
};
use quickmote_transport::{
    ClientConnectConfig, ClientVideoSession, ClipboardChannel, HostStreamConfig, NetworkPolicy,
    QuicVideoServer, TransportError, TrustPolicy, VideoStreamParams,
};

fn offer_with_features(features: FeatureFlags) -> NegotiationOffer {
    NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features,
        codecs: vec![Codec::H264],
        app_version: "0.1.0-m6".to_string(),
    }
}

fn default_video() -> VideoStreamParams {
    VideoStreamParams {
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::Fake,
        hardware_accelerated: false,
    }
}

#[tokio::test]
async fn bidirectional_clipboard_channel_syncs_host_first_client_second_and_max_payload() {
    assert_eq!(TrafficClass::Clipboard.quic_stream_priority(), Some(10));
    assert!(
        TrafficClass::SessionControl.quic_stream_priority()
            > TrafficClass::Clipboard.quic_stream_priority()
    );
    assert!(
        TrafficClass::Clipboard.quic_stream_priority()
            > TrafficClass::FileTransfer.quic_stream_priority()
    );

    let features = FeatureFlags::VIDEO_H264.union(FeatureFlags::CLIPBOARD_TEXT);
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer_with_features(features),
            video: default_video(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("server bind succeeds");
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host_session = server.accept_session().await.expect("host accept");
        assert!(host_session.clipboard_enabled());

        let mut host_clip: ClipboardChannel = host_session
            .accept_clipboard_channel()
            .await
            .expect("host accepts clipboard channel immediately");

        // Host sends first before client sends anything (verifies zero-deadlock bi stream open).
        host_clip
            .send_text_update(1, 0x1111, "Host initial clipboard: Zażółć gęślą jaźń")
            .await
            .expect("host sends initial clipboard text");

        // Host receives client update.
        let from_client = host_clip
            .recv_message()
            .await
            .expect("host receives client clipboard text");
        assert_eq!(
            from_client,
            ClipboardMessage::TextUpdate {
                seq: 1,
                origin_id: 0x2222,
                text: "Client clipboard reply: ąćęłńóśźż".to_string(),
            }
        );

        // Split into sender/receiver and exchange exact 1 MiB text concurrently.
        let (mut host_tx, mut host_rx) = host_clip.into_split();
        let max_text = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES);
        let send_fut = host_tx.send_text_update(2, 0x1111, max_text.clone());
        let recv_fut = host_rx.recv_message();
        let (send_res, recv_res) = tokio::join!(send_fut, recv_fut);
        send_res.expect("host sends exact 1 MiB text");
        assert_eq!(
            recv_res.expect("host receives concurrent client text"),
            ClipboardMessage::TextUpdate {
                seq: 2,
                origin_id: 0x2222,
                text: "concurrent-from-client".to_string(),
            }
        );

        // Oversized (> 1 MiB) text must fail before hitting the wire.
        let oversized_err = host_tx
            .send_text_update(3, 0x1111, "y".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1))
            .await
            .expect_err("oversized clipboard text must be rejected");
        assert!(matches!(
            oversized_err,
            TransportError::Protocol(
                ProtocolError::FieldTooLarge { .. } | ProtocolError::FrameTooLarge { .. }
            )
        ));

        host_tx.finish().expect("finish host clipboard stream");
        // Wait for client to acknowledge receipt by ending the session cleanly.
        let _ = host_session.handle_control_once().await;
        host_session.close();
    });

    let mut client_session = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with_features(features),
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
    assert!(client_session.clipboard_enabled());

    let mut client_clip = client_session
        .open_clipboard_channel()
        .await
        .expect("client opens clipboard channel");

    let from_host = client_clip
        .recv_message()
        .await
        .expect("client receives host-first clipboard update");
    assert_eq!(
        from_host,
        ClipboardMessage::TextUpdate {
            seq: 1,
            origin_id: 0x1111,
            text: "Host initial clipboard: Zażółć gęślą jaźń".to_string(),
        }
    );

    client_clip
        .send_text_update(1, 0x2222, "Client clipboard reply: ąćęłńóśźż")
        .await
        .expect("client sends reply");

    let (mut client_tx, mut client_rx) = client_clip.into_split();
    let (send_res, recv_res) = tokio::join!(
        client_tx.send_text_update(2, 0x2222, "concurrent-from-client"),
        client_rx.recv_message()
    );
    send_res.expect("client sends concurrent update");
    let big_msg = recv_res.expect("client receives 1 MiB clipboard text");
    match big_msg {
        ClipboardMessage::TextUpdate {
            seq,
            origin_id,
            text,
        } => {
            assert_eq!(seq, 2);
            assert_eq!(origin_id, 0x1111);
            assert_eq!(text.len(), MAX_CLIPBOARD_TEXT_BYTES);
        }
    }

    // Confirm peer stream EOF is surfaced cleanly as SessionEnded.
    let eof_err = client_rx
        .recv_message()
        .await
        .expect_err("finished host clipboard stream should surface SessionEnded");
    assert!(matches!(eof_err, TransportError::SessionEnded(_)));

    client_session
        .send_session_end("clipboard test done")
        .await
        .unwrap();
    host_task.await.unwrap();
    client_session.close();
}

#[tokio::test]
async fn clipboard_channel_is_rejected_when_feature_not_negotiated() {
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer_with_features(FeatureFlags::VIDEO_H264),
            video: default_video(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .unwrap();
    let server_addr = server.local_addr().unwrap();
    let server_fp = server.fingerprint();

    let host_task = tokio::spawn(async move {
        let mut host_session = server.accept_session().await.unwrap();
        assert!(!host_session.clipboard_enabled());
        let err = host_session
            .accept_clipboard_channel()
            .await
            .expect_err("accept_clipboard_channel must fail when CLIPBOARD_TEXT is not negotiated");
        assert!(matches!(err, TransportError::ClipboardDisabled));
        let _ = host_session.handle_control_once().await;
        host_session.close();
    });

    let mut client_session = ClientVideoSession::connect(
        server_addr,
        ClientConnectConfig {
            offer: offer_with_features(
                FeatureFlags::VIDEO_H264.union(FeatureFlags::CLIPBOARD_TEXT),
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
    assert!(!client_session.clipboard_enabled());
    let err = client_session
        .open_clipboard_channel()
        .await
        .expect_err("open_clipboard_channel must fail when CLIPBOARD_TEXT is not negotiated");
    assert!(matches!(err, TransportError::ClipboardDisabled));

    client_session.send_session_end("done").await.unwrap();
    host_task.await.unwrap();
    client_session.close();
}
