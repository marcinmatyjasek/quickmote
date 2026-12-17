use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use quickmote_transport::{
    build_client_crypto_config, build_client_crypto_config_with_identity,
    build_server_crypto_config, build_server_crypto_config_with_client_auth,
    CertificateFingerprint, ClientAuthPolicy, EphemeralIdentity, TransportError, TrustPolicy,
    QUICKMOTE_ALPN,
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

#[test]
fn ephemeral_identity_from_der_roundtrips_and_rejects_empty_inputs() {
    let generated = EphemeralIdentity::generate("quickmote.local").unwrap();
    assert!(!generated.cert_der().is_empty());
    assert!(!generated.key_der().is_empty());

    let restored =
        EphemeralIdentity::from_der(generated.cert_der().to_vec(), generated.key_der().to_vec())
            .expect("valid DER bytes must restore identity");
    assert_eq!(restored.fingerprint(), generated.fingerprint());
    assert_eq!(restored.cert_der(), generated.cert_der());
    assert_eq!(restored.key_der(), generated.key_der());

    assert!(matches!(
        EphemeralIdentity::from_der(Vec::new(), generated.key_der().to_vec()),
        Err(TransportError::Tls(_))
    ));
    assert!(matches!(
        EphemeralIdentity::from_der(generated.cert_der().to_vec(), Vec::new()),
        Err(TransportError::Tls(_))
    ));
}

#[tokio::test]
async fn mutual_tls_allowlist_accepts_trusted_client_and_rejects_untrusted_or_missing_cert() {
    let server_id = EphemeralIdentity::generate("quickmote.local").unwrap();
    let trusted_client_id = EphemeralIdentity::generate("client-trusted.quickmote.local").unwrap();
    let untrusted_client_id =
        EphemeralIdentity::generate("client-revoked.quickmote.local").unwrap();

    let server_crypto = build_server_crypto_config_with_client_auth(
        &server_id,
        ClientAuthPolicy::PinnedClientAllowList(vec![trusted_client_id.fingerprint()]),
    )
    .expect("mTLS server config should build");
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(server_crypto));
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_endpoint = quinn::Endpoint::server(server_config, bind_addr).unwrap();
    let server_addr = server_endpoint.local_addr().unwrap();

    let mut client_ep = quinn::Endpoint::client(bind_addr).unwrap();

    // 1) Allowlisted client succeeds
    let accept_trusted = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            let incoming = ep.accept().await.expect("incoming trusted connection");
            incoming.await.expect("trusted mTLS handshake must succeed")
        }
    });
    let trusted_crypto = build_client_crypto_config_with_identity(
        TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
        Some(&trusted_client_id),
    )
    .unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(trusted_crypto)));
    let trusted_conn = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .expect("allowlisted client must complete mTLS handshake");
    let server_trusted_conn = accept_trusted.await.unwrap();
    assert!(
        server_trusted_conn.peer_identity().is_some(),
        "server must observe client certificate identity on mTLS connection"
    );
    trusted_conn.close(0u32.into(), b"done");
    server_trusted_conn.close(0u32.into(), b"done");

    // 2) Untrusted / revoked client certificate fails TLS 1.3 handshake
    let accept_untrusted = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            let incoming = ep.accept().await.expect("incoming untrusted connection");
            let res = incoming.await;
            assert!(
                res.is_err(),
                "server must reject untrusted client certificate"
            );
        }
    });
    let untrusted_crypto = build_client_crypto_config_with_identity(
        TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
        Some(&untrusted_client_id),
    )
    .unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(untrusted_crypto)));
    let untrusted_res = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await;
    // In QUIC TLS 1.3, the client may finish sending its Finished flight before receiving the
    // server's TLS certificate alert, so either connect fails directly or the connection closes
    // immediately with a TLS alert before any stream can be used.
    if let Ok(conn) = untrusted_res {
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), conn.closed())
            .await
            .expect("server must promptly close connection for untrusted client cert");
        assert!(
            matches!(closed, quinn::ConnectionError::ConnectionClosed(_)),
            "expected TLS alert ConnectionClosed for untrusted client cert, got {closed:?}"
        );
    }
    accept_untrusted.await.unwrap();

    // 3) Missing client certificate fails TLS 1.3 handshake when allowlist is active
    let accept_missing = tokio::spawn({
        let ep = server_endpoint.clone();
        async move {
            let incoming = ep
                .accept()
                .await
                .expect("incoming unauthenticated connection");
            let res = incoming.await;
            assert!(
                res.is_err(),
                "server must reject missing client cert under PinnedClientAllowList"
            );
        }
    });
    let no_cert_crypto = build_client_crypto_config_with_identity(
        TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
        None,
    )
    .unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(no_cert_crypto)));
    let missing_res = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await;
    if let Ok(conn) = missing_res {
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), conn.closed())
            .await
            .expect("server must promptly close connection for missing client cert");
        assert!(
            matches!(closed, quinn::ConnectionError::ConnectionClosed(_)),
            "expected TLS alert ConnectionClosed for missing client cert, got {closed:?}"
        );
    }
    accept_missing.await.unwrap();

    server_endpoint.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

#[tokio::test]
async fn accept_any_client_cert_requests_identity_and_allows_optional_missing_cert() {
    let server_id = EphemeralIdentity::generate("quickmote.local").unwrap();
    let client_id = EphemeralIdentity::generate("client.quickmote.local").unwrap();

    let server_crypto = build_server_crypto_config_with_client_auth(
        &server_id,
        ClientAuthPolicy::AcceptAnyClientCert,
    )
    .unwrap();
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(server_crypto));
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server_endpoint = quinn::Endpoint::server(server_config, bind_addr).unwrap();
    let server_addr = server_endpoint.local_addr().unwrap();
    let mut client_ep = quinn::Endpoint::client(bind_addr).unwrap();

    // Client presenting a certificate exposes peer_identity on server
    let accept_with_cert = tokio::spawn({
        let ep = server_endpoint.clone();
        async move { ep.accept().await.unwrap().await.unwrap() }
    });
    let with_cert = build_client_crypto_config_with_identity(
        TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
        Some(&client_id),
    )
    .unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(with_cert)));
    let c1 = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .unwrap();
    let s1 = accept_with_cert.await.unwrap();
    assert!(s1.peer_identity().is_some());
    c1.close(0u32.into(), b"done");
    s1.close(0u32.into(), b"done");

    // Client without a certificate still connects with peer_identity == None
    let accept_without_cert = tokio::spawn({
        let ep = server_endpoint.clone();
        async move { ep.accept().await.unwrap().await.unwrap() }
    });
    let without_cert = build_client_crypto_config_with_identity(
        TrustPolicy::PinnedFingerprint(server_id.fingerprint()),
        None,
    )
    .unwrap();
    client_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(without_cert)));
    let c2 = client_ep
        .connect(server_addr, "quickmote.local")
        .unwrap()
        .await
        .unwrap();
    let s2 = accept_without_cert.await.unwrap();
    assert!(s2.peer_identity().is_none());
    c2.close(0u32.into(), b"done");
    s2.close(0u32.into(), b"done");

    server_endpoint.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}
