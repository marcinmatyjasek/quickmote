use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use quickmote_transport::{
    classify_network_path, is_tailscale_ip, validate_socket_addr, NetworkPathKind, NetworkPolicy,
    TransportError,
};

#[test]
fn recognizes_tailscale_ipv4_cgnat_range_boundaries() {
    // Lower and upper boundaries of the RFC 6598 CGNAT /10 block used by Tailscale
    assert!(is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0))));
    assert!(is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
    assert!(is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(
        100, 100, 100, 100
    ))));
    assert!(is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(
        100, 127, 255, 255
    ))));

    // Just outside the RFC 6598 CGNAT /10 block
    assert!(!is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(
        100, 63, 255, 255
    ))));
    assert!(!is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 0))));
    assert!(!is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(99, 64, 0, 1))));
    assert!(!is_tailscale_ip(IpAddr::V4(Ipv4Addr::new(101, 64, 0, 1))));
}

#[test]
fn recognizes_tailscale_ipv6_ula_range_boundaries() {
    // fd7a:115c:a1e0::/48
    assert!(is_tailscale_ip(IpAddr::V6(Ipv6Addr::new(
        0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 1,
    ))));
    assert!(is_tailscale_ip(IpAddr::V6(Ipv6Addr::new(
        0xfd7a, 0x115c, 0xa1e0, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
    ))));

    // Outside prefix
    assert!(!is_tailscale_ip(IpAddr::V6(Ipv6Addr::new(
        0xfd7a, 0x115c, 0xa1e1, 0, 0, 0, 0, 1,
    ))));
    assert!(!is_tailscale_ip(IpAddr::V6(Ipv6Addr::new(
        0xfd7b, 0x115c, 0xa1e0, 0, 0, 0, 0, 1,
    ))));
    assert!(!is_tailscale_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(!is_tailscale_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
}

#[test]
fn tailscale_only_policy_accepts_tailscale_and_rejects_everything_else() {
    let ts_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34)), 4433);
    let ts_v6 = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0xab12, 0, 0, 0, 7)),
        4433,
    );

    assert!(validate_socket_addr(ts_v4, NetworkPolicy::TailscaleOnly).is_ok());
    assert!(validate_socket_addr(ts_v6, NetworkPolicy::TailscaleOnly).is_ok());

    let rejected = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 4433),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4433),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 4433),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 4433),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 4433),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)), 4433),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 4433),
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)),
            4433,
        ),
    ];

    for addr in rejected {
        let err = validate_socket_addr(addr, NetworkPolicy::TailscaleOnly)
            .expect_err("non-Tailscale address must be rejected under TailscaleOnly");
        match err {
            TransportError::DisallowedAddress {
                addr: err_addr,
                policy,
                reason,
            } => {
                assert_eq!(err_addr, addr);
                assert_eq!(policy, NetworkPolicy::TailscaleOnly);
                assert!(!reason.is_empty());
            }
            other => panic!("expected DisallowedAddress, got {other:?}"),
        }
    }
}

#[test]
fn tailscale_or_loopback_policy_accepts_tailscale_and_loopback_only() {
    let allowed = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)), 5000),
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 9)),
            5000,
        ),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5000),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 5000),
    ];

    for addr in allowed {
        assert!(validate_socket_addr(addr, NetworkPolicy::TailscaleOrLoopback).is_ok());
    }

    let rejected = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 5000),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 5000),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 20)), 5000),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)), 5000),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 5000),
    ];

    for addr in rejected {
        let err = validate_socket_addr(addr, NetworkPolicy::TailscaleOrLoopback).expect_err(
            "LAN/public/unspecified address must be rejected under TailscaleOrLoopback",
        );
        assert!(matches!(
            err,
            TransportError::DisallowedAddress {
                policy: NetworkPolicy::TailscaleOrLoopback,
                ..
            }
        ));
    }
}

#[test]
fn classifies_network_paths_and_formats_display_names() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);
    let ts_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 5, 6)), 4433);
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)), 4433);

    assert_eq!(
        classify_network_path(loopback, None),
        NetworkPathKind::Loopback
    );
    assert_eq!(
        classify_network_path(loopback, Some(true)),
        NetworkPathKind::Loopback
    );
    assert_eq!(
        classify_network_path(ts_v4, Some(true)),
        NetworkPathKind::TailscaleDirect
    );
    assert_eq!(
        classify_network_path(ts_v4, Some(false)),
        NetworkPathKind::TailscaleRelayed
    );
    assert_eq!(classify_network_path(ts_v4, None), NetworkPathKind::Unknown);
    assert_eq!(
        classify_network_path(lan, Some(true)),
        NetworkPathKind::Unknown
    );

    assert_eq!(
        NetworkPathKind::TailscaleDirect.as_str(),
        "tailscale-direct"
    );
    assert_eq!(
        NetworkPathKind::TailscaleRelayed.as_str(),
        "tailscale-relayed"
    );
    assert_eq!(NetworkPathKind::Loopback.as_str(), "loopback");
    assert_eq!(NetworkPathKind::Unknown.as_str(), "unknown");
    assert_eq!(
        NetworkPathKind::TailscaleDirect.to_string(),
        "tailscale-direct"
    );
    assert_eq!(NetworkPolicy::TailscaleOnly.to_string(), "tailscale-only");
    assert_eq!(
        NetworkPolicy::TailscaleOrLoopback.to_string(),
        "tailscale-or-loopback"
    );
}
