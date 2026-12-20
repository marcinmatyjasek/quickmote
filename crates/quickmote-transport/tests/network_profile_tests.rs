use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use quickmote_protocol::FrameReassembler;
use quickmote_transport::{
    bind_tuned_udp_socket, build_client_crypto_config, build_server_crypto_config,
    build_transport_config_for_profile, detect_path_transition, EphemeralIdentity, NetworkPathKind,
    NetworkProfile, PathTransition, TransportTimeouts, TrustPolicy,
};

#[test]
fn classifies_network_profiles_by_path_rtt_and_loss() {
    // Clean loopback and low-RTT direct paths -> Lan
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::Loopback, 0.4, 0.0),
        NetworkProfile::Lan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 4.5, 0.1),
        NetworkProfile::Lan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 9.9, 0.49),
        NetworkProfile::Lan
    );

    // Moderate RTT or moderate loss on direct path -> Wifi
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 10.0, 0.0),
        NetworkProfile::Wifi
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 22.0, 0.8),
        NetworkProfile::Wifi
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 3.0, 0.5),
        NetworkProfile::Wifi
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::Unknown, 18.0, 0.2),
        NetworkProfile::Wifi
    );

    // High RTT or heavy loss on direct path -> Wan
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 35.0, 0.0),
        NetworkProfile::Wan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 80.0, 1.0),
        NetworkProfile::Wan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, 6.0, 2.0),
        NetworkProfile::Wan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::Loopback, 50.0, 3.0),
        NetworkProfile::Wan
    );

    // Relayed path always classifies as DerpRelay regardless of RTT/loss
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleRelayed, 2.0, 0.0),
        NetworkProfile::DerpRelay
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleRelayed, 95.0, 4.5),
        NetworkProfile::DerpRelay
    );

    // Edge inputs (NaN / negative / infinity)
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, f64::NAN, f64::NAN),
        NetworkProfile::Lan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, -5.0, -1.0),
        NetworkProfile::Lan
    );
    assert_eq!(
        NetworkProfile::classify(NetworkPathKind::TailscaleDirect, f64::INFINITY, 0.0),
        NetworkProfile::Wan
    );
}

#[test]
fn network_profile_labels_fec_and_burst_bounds_scale_monotonically() {
    let profiles = [
        (NetworkProfile::Lan, "lan"),
        (NetworkProfile::Wifi, "wifi"),
        (NetworkProfile::Wan, "wan"),
        (NetworkProfile::DerpRelay, "derp-relay"),
    ];

    for (profile, expected) in profiles {
        assert_eq!(profile.as_str(), expected);
        assert_eq!(profile.to_string(), expected);
        assert!(profile.keyframe_fec_redundancy_pct() <= 100);
        assert!(profile.delta_fec_redundancy_pct() <= 100);
        assert!(
            profile.keyframe_fec_redundancy_pct() > profile.delta_fec_redundancy_pct(),
            "keyframe FEC must exceed delta FEC for {profile}"
        );
        assert!(profile.max_keyframe_burst_bytes() > 0);
    }

    // Minimal overhead on clean LAN; progressively stronger FEC on Wi-Fi, WAN, and DERP.
    assert!(NetworkProfile::Lan.keyframe_fec_redundancy_pct() <= 10);
    assert_eq!(NetworkProfile::Lan.delta_fec_redundancy_pct(), 0);
    assert!(
        NetworkProfile::Lan.keyframe_fec_redundancy_pct()
            < NetworkProfile::Wifi.keyframe_fec_redundancy_pct()
    );
    assert!(
        NetworkProfile::Wifi.keyframe_fec_redundancy_pct()
            < NetworkProfile::Wan.keyframe_fec_redundancy_pct()
    );
    assert!(
        NetworkProfile::Wan.keyframe_fec_redundancy_pct()
            < NetworkProfile::DerpRelay.keyframe_fec_redundancy_pct()
    );

    assert!(
        NetworkProfile::Lan.delta_fec_redundancy_pct()
            < NetworkProfile::Wifi.delta_fec_redundancy_pct()
    );
    assert!(
        NetworkProfile::Wifi.delta_fec_redundancy_pct()
            < NetworkProfile::Wan.delta_fec_redundancy_pct()
    );
    assert!(
        NetworkProfile::Wan.delta_fec_redundancy_pct()
            < NetworkProfile::DerpRelay.delta_fec_redundancy_pct()
    );

    // Tighter keyframe burst limits on more constrained paths.
    assert!(
        NetworkProfile::Lan.max_keyframe_burst_bytes()
            > NetworkProfile::Wifi.max_keyframe_burst_bytes()
    );
    assert!(
        NetworkProfile::Wifi.max_keyframe_burst_bytes()
            > NetworkProfile::Wan.max_keyframe_burst_bytes()
    );
    assert!(
        NetworkProfile::Wan.max_keyframe_burst_bytes()
            > NetworkProfile::DerpRelay.max_keyframe_burst_bytes()
    );
}

#[test]
fn network_profile_produces_bounded_reassembly_configs() {
    let lan_cfg = NetworkProfile::Lan.reassembly_config(3.0);
    assert!((25_000..=40_000).contains(&lan_cfg.max_frame_age_us));
    assert_eq!(lan_cfg.max_inflight_frames, 6);

    // Even when Wi-Fi is triggered by packet loss at low RTT, deadline stays in Wi-Fi range.
    let wifi_loss_cfg = NetworkProfile::Wifi.reassembly_config(4.0);
    assert!((60_000..=90_000).contains(&wifi_loss_cfg.max_frame_age_us));
    let wifi_rtt_cfg = NetworkProfile::Wifi.reassembly_config(20.0);
    assert!((60_000..=90_000).contains(&wifi_rtt_cfg.max_frame_age_us));

    // Even when WAN is triggered by heavy loss at low RTT, deadline stays in WAN range.
    let wan_loss_cfg = NetworkProfile::Wan.reassembly_config(12.0);
    assert!((120_000..=200_000).contains(&wan_loss_cfg.max_frame_age_us));
    let wan_rtt_cfg = NetworkProfile::Wan.reassembly_config(75.0);
    assert!((120_000..=200_000).contains(&wan_rtt_cfg.max_frame_age_us));

    let derp_cfg = NetworkProfile::DerpRelay.reassembly_config(15.0);
    assert!((120_000..=200_000).contains(&derp_cfg.max_frame_age_us));

    // Reassembler accepts all produced configs cleanly.
    let reassembler = FrameReassembler::new(derp_cfg);
    assert_eq!(reassembler.max_frame_age_us(), derp_cfg.max_frame_age_us);
}

#[test]
fn detects_all_direct_and_relay_path_transitions() {
    assert_eq!(PathTransition::Unchanged.as_str(), "unchanged");
    assert_eq!(
        PathTransition::DegradedToRelay.as_str(),
        "degraded-to-relay"
    );
    assert_eq!(
        PathTransition::UpgradedToDirect.as_str(),
        "upgraded-to-direct"
    );
    assert_eq!(
        PathTransition::DegradedToRelay.to_string(),
        "degraded-to-relay"
    );

    // Degradations to DERP relay
    assert_eq!(
        detect_path_transition(
            NetworkPathKind::TailscaleDirect,
            NetworkPathKind::TailscaleRelayed
        ),
        PathTransition::DegradedToRelay
    );
    assert_eq!(
        detect_path_transition(NetworkPathKind::Loopback, NetworkPathKind::TailscaleRelayed),
        PathTransition::DegradedToRelay
    );
    assert_eq!(
        detect_path_transition(NetworkPathKind::Unknown, NetworkPathKind::TailscaleRelayed),
        PathTransition::DegradedToRelay
    );

    // Upgrades back to direct
    assert_eq!(
        detect_path_transition(
            NetworkPathKind::TailscaleRelayed,
            NetworkPathKind::TailscaleDirect
        ),
        PathTransition::UpgradedToDirect
    );
    assert_eq!(
        detect_path_transition(NetworkPathKind::TailscaleRelayed, NetworkPathKind::Loopback),
        PathTransition::UpgradedToDirect
    );

    // Unchanged cases (including relay -> relay and relay -> unknown)
    for (prev, curr) in [
        (
            NetworkPathKind::TailscaleDirect,
            NetworkPathKind::TailscaleDirect,
        ),
        (
            NetworkPathKind::TailscaleRelayed,
            NetworkPathKind::TailscaleRelayed,
        ),
        (NetworkPathKind::Loopback, NetworkPathKind::Loopback),
        (NetworkPathKind::Unknown, NetworkPathKind::Unknown),
        (NetworkPathKind::Unknown, NetworkPathKind::TailscaleDirect),
        (NetworkPathKind::TailscaleDirect, NetworkPathKind::Unknown),
        (NetworkPathKind::TailscaleRelayed, NetworkPathKind::Unknown),
    ] {
        assert_eq!(
            detect_path_transition(prev, curr),
            PathTransition::Unchanged,
            "expected Unchanged for {prev} -> {curr}"
        );
    }
}

#[tokio::test]
async fn profile_transport_configs_complete_quic_handshake_and_exchange_datagrams() {
    let identity = EphemeralIdentity::generate("quickmote.local").expect("generate identity");
    let server_tls: Arc<dyn quinn::crypto::ServerConfig> =
        Arc::new(build_server_crypto_config(&identity).expect("server tls"));
    let client_tls: Arc<dyn quinn::crypto::ClientConfig> = Arc::new(
        build_client_crypto_config(TrustPolicy::PinnedFingerprint(identity.fingerprint()))
            .expect("client tls"),
    );

    for profile in [
        NetworkProfile::Lan,
        NetworkProfile::Wifi,
        NetworkProfile::Wan,
        NetworkProfile::DerpRelay,
    ] {
        let transport = Arc::new(build_transport_config_for_profile(
            profile,
            TransportTimeouts::default(),
        ));

        let mut server_config = quinn::ServerConfig::with_crypto(Arc::clone(&server_tls));
        server_config.transport_config(Arc::clone(&transport));

        let server_sock =
            bind_tuned_udp_socket(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("bind server socket");
        let server_addr = server_sock.local_addr().expect("server local addr");
        let server_ep = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server_config),
            server_sock,
            Arc::new(quinn::TokioRuntime),
        )
        .expect("server endpoint");

        let mut client_config = quinn::ClientConfig::new(Arc::clone(&client_tls));
        client_config.transport_config(transport);

        let client_sock =
            bind_tuned_udp_socket(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("bind client socket");
        let mut client_ep = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            client_sock,
            Arc::new(quinn::TokioRuntime),
        )
        .expect("client endpoint");
        client_ep.set_default_client_config(client_config);

        let accept_task = tokio::spawn(async move {
            let incoming = server_ep.accept().await.expect("incoming connection");
            let conn = incoming.await.expect("accept connection");
            let dgram = conn.read_datagram().await.expect("read datagram");
            conn.send_datagram(dgram).expect("echo datagram");
            server_ep.wait_idle().await;
        });

        let client_conn = client_ep
            .connect(server_addr, "quickmote.local")
            .expect("start connect")
            .await
            .expect("client connected");
        let payload = format!("profile:{profile}").into_bytes();
        client_conn
            .send_datagram(payload.clone().into())
            .expect("send datagram");
        let echoed = client_conn.read_datagram().await.expect("read echoed");
        assert_eq!(echoed.as_ref(), payload.as_slice());

        client_conn.close(0u32.into(), b"done");
        client_ep.wait_idle().await;
        accept_task.await.expect("server task finished");
    }
}
