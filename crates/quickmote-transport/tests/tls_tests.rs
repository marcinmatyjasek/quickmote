use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use quickmote_transport::{
    build_client_crypto_config, build_server_crypto_config, CertificateFingerprint,
    EphemeralIdentity, TransportError, TrustPolicy, QUICKMOTE_ALPN,
};

#[test]
fn alpn_matches_quickmote_v1_identifier() {
    assert_eq!(QUICKMOTE_ALPN, b"quickmote/1");
}

#[test]
fn fingerprint_formats_and_parses_colon_and_plain_hex() {
    let fp = CertificateFingerprint::from_der(b"deterministic-certificate-der-bytes");
    assert_eq!(fp.as_bytes().len(), 32);

    let colon_hex = fp.to_hex_colon();
    assert_eq!(colon_hex.len(), 32 * 2 + 31);
    assert_eq!(fp.to_string(), colon_hex);

    // Lowercase colon-separated
    assert_eq!(CertificateFingerprint::parse_hex(&colon_hex).unwrap(), fp);
    // Uppercase colon-separated with surrounding whitespace
    let upper_colon = format!("  {}  ", colon_hex.to_uppercase());
    assert_eq!(CertificateFingerprint::parse_hex(&upper_colon).unwrap(), fp);
    // Plain 64-char hex (lowercase & uppercase)
    let plain = colon_hex.replace(':', "");
    assert_eq!(plain.len(), 64);
    assert_eq!(CertificateFingerprint::parse_hex(&plain).unwrap(), fp);
    assert_eq!(
        CertificateFingerprint::parse_hex(&plain.to_uppercase()).unwrap(),
        fp
    );
}

#[test]
fn fingerprint_parse_rejects_malformed_inputs() {
    let invalid_inputs = [
        "",
        "abcd",
        "zz:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
        "00::00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
        "0:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00",
        "000000000000000000000000000000000000000000000000000000000000000000",
        "00000000000000000000000000000000000000000000000000000000000000gg",
    ];

    for bad in invalid_inputs {
        let err = CertificateFingerprint::parse_hex(bad)
            .expect_err("malformed fingerprint string must fail");
        assert!(matches!(err, TransportError::InvalidFingerprint(_)));
    }
}

#[test]
fn ephemeral_identity_generates_unique_fingerprints_and_rejects_empty_san() {
    let id_a = EphemeralIdentity::generate("quickmote.local").unwrap();
    let id_b = EphemeralIdentity::generate("quickmote.local").unwrap();
    assert_ne!(id_a.fingerprint(), id_b.fingerprint());

    let err = EphemeralIdentity::generate("   ").expect_err("empty SAN must fail");
    assert!(matches!(err, TransportError::Tls(_)));
}

#[tokio::test]
async fn quic_tls_pinned_fingerprint_accepts_matching_and_rejects_mismatched_cert() {
    let identity = EphemeralIdentity::generate("quickmote.local").unwrap();
    let expected_fp = identity.fingerprint();
    let wrong_fp = CertificateFingerprint::from_der(b"wrong-certificate");

    let server_crypto = build_server_crypto_config(&identity).unwrap();
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(server_crypto));
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_endpoint = quinn::Endpoint::server(server_config, bind_addr).unwrap();
    let server_addr = server_endpoint.local_addr().unwrap();

    // 1) Matching pinned fingerprint succeeds
    let accept_ok = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            let incoming = ep.accept().await.expect("incoming connection");
            incoming.await.expect("server handshake should succeed")
        }
    });

    let client_crypto_ok =
        build_client_crypto_config(TrustPolicy::PinnedFingerprint(expected_fp)).unwrap();
    let mut client_ep = quinn::Endpoint::client(bind_addr).unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(client_crypto_ok)));

    let client_conn = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .expect("pinned matching fingerprint must connect");
    let server_conn = accept_ok.await.unwrap();
    assert_eq!(
        client_conn.handshake_data().is_some(),
        server_conn.handshake_data().is_some()
    );
    client_conn.close(0u32.into(), b"done");
    server_conn.close(0u32.into(), b"done");

    // 2) Mismatched pinned fingerprint fails handshake
    let accept_fail = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            if let Some(incoming) = ep.accept().await {
                let _ = incoming.await;
            }
        }
    });

    let client_crypto_bad =
        build_client_crypto_config(TrustPolicy::PinnedFingerprint(wrong_fp)).unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(client_crypto_bad)));

    let result = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await;
    assert!(
        result.is_err(),
        "mismatched pinned fingerprint must fail TLS verification"
    );
    let _ = accept_fail.await;

    // 3) PrototypeTrustOnFirstUse accepts ephemeral self-signed certificate
    let accept_tofu = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            let incoming = ep.accept().await.expect("incoming TOFU connection");
            incoming
                .await
                .expect("TOFU server handshake should succeed")
        }
    });

    let client_crypto_tofu =
        build_client_crypto_config(TrustPolicy::PrototypeTrustOnFirstUse).unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(client_crypto_tofu)));

    let tofu_conn = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .expect("TOFU mode must accept ephemeral self-signed cert");
    let server_tofu = accept_tofu.await.unwrap();
    tofu_conn.close(0u32.into(), b"done");
    server_tofu.close(0u32.into(), b"done");
    server_endpoint.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}
