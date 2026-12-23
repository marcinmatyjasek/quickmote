use std::net::Ipv4Addr;

use quickmote_core::discovery::{parse_tailscale_status_json, DeviceCatalog, TailscalePeer};
use quickmote_core::error::MvpError;
use quickmote_core::identity::DeviceFingerprint;
use quickmote_core::trust::{DevicePermissions, PairedDevice};

fn ts_ip(c: u8, d: u8) -> String {
    Ipv4Addr::new(100, 64, c, d).to_string()
}

fn ts_dns(host: &str) -> String {
    let suffix = ["ts", "net"].join(".");
    format!("{host}.example-tailnet.{suffix}.")
}

#[test]
fn parses_tailscale_status_json_peers_paths_and_skips_self() {
    let ubuntu_ip = ts_ip(10, 1);
    let mac_ip = ts_ip(10, 2);
    let idle_ip = ts_ip(10, 3);
    let self_ip = ts_ip(10, 99);

    let ubuntu_dns = ts_dns("ubuntu-desktop");
    let mac_dns = ts_dns("mac-studio");
    let idle_dns = ts_dns("spare-laptop");
    let self_dns = ts_dns("this-host");

    let raw_json = format!(
        r#"{{
  "BackendState": "Running",
  "Self": {{
    "ID": "node-self",
    "HostName": "this-host",
    "DNSName": "{self_dns}",
    "TailscaleIPs": ["{self_ip}"]
  }},
  "Peer": {{
    "nodekey:self": {{
      "ID": "node-self",
      "HostName": "this-host",
      "DNSName": "{self_dns}",
      "TailscaleIPs": ["{self_ip}"],
      "Online": true,
      "CurAddr": "192.0.2.9:41641",
      "Relay": "",
      "OS": "macos"
    }},
    "nodekey:ubuntu": {{
      "ID": "node-ubuntu",
      "HostName": "ubuntu-desktop",
      "DNSName": "{ubuntu_dns}",
      "TailscaleIPs": ["{ubuntu_ip}"],
      "Online": true,
      "CurAddr": "192.0.2.10:41641",
      "Relay": "waw",
      "OS": "linux",
      "LatencyMs": 1.8
    }},
    "nodekey:mac": {{
      "ID": "node-mac",
      "HostName": "mac-studio",
      "DNSName": "{mac_dns}",
      "TailscaleIPs": ["{mac_ip}"],
      "Online": true,
      "CurAddr": "",
      "Relay": "fra",
      "OS": "macos"
    }},
    "nodekey:idle": {{
      "ID": "node-idle",
      "HostName": "spare-laptop",
      "DNSName": "{idle_dns}",
      "TailscaleIPs": ["{idle_ip}"],
      "Online": false,
      "CurAddr": "",
      "Relay": "",
      "OS": "linux"
    }}
  }}
}}"#
    );

    let peers = parse_tailscale_status_json(&raw_json).expect("valid status json must parse");
    assert_eq!(peers.len(), 3, "self node must be excluded");

    let ubuntu = peers
        .iter()
        .find(|p| p.id == "node-ubuntu")
        .expect("ubuntu peer present");
    assert_eq!(ubuntu.hostname, "ubuntu-desktop");
    assert_eq!(ubuntu.dns_name, ubuntu_dns.trim_end_matches('.'));
    assert_eq!(ubuntu.tailscale_ips, vec![ubuntu_ip]);
    assert!(ubuntu.online);
    assert_eq!(ubuntu.direct_path, Some(true));
    assert_eq!(ubuntu.relay.as_deref(), Some("waw"));
    assert_eq!(ubuntu.os, "linux");
    assert_eq!(ubuntu.latency_ms, Some(1.8));

    let mac = peers
        .iter()
        .find(|p| p.id == "node-mac")
        .expect("mac peer present");
    assert!(mac.online);
    assert_eq!(mac.direct_path, Some(false));
    assert_eq!(mac.relay.as_deref(), Some("fra"));

    let idle = peers
        .iter()
        .find(|p| p.id == "node-idle")
        .expect("idle peer present");
    assert!(!idle.online);
    assert_eq!(idle.direct_path, None);
    assert_eq!(idle.relay, None);

    // Null or missing Peer map returns empty list without failing.
    let empty_peers = parse_tailscale_status_json(r#"{"BackendState":"Running","Peer":null}"#)
        .expect("null Peer");
    assert!(empty_peers.is_empty());

    // Malformed JSON and non-object Peer return InvalidInput.
    assert!(matches!(
        parse_tailscale_status_json("{not valid"),
        Err(MvpError::InvalidInput(_))
    ));
    assert!(matches!(
        parse_tailscale_status_json(r#"{"Peer": []}"#),
        Err(MvpError::InvalidInput(_))
    ));
}

#[test]
fn device_catalog_merges_without_duplicates_and_supports_favorites_and_search() {
    let ubuntu_ip = ts_ip(20, 1);
    let mac_ip = ts_ip(20, 2);
    let stranger_ip = ts_ip(20, 3);
    let revoked_ip = ts_ip(20, 4);
    let manual_ip = ts_ip(20, 50);

    let paired = vec![
        PairedDevice {
            device_id: "qm-ubuntu".to_string(),
            name: "Ubuntu Workstation".to_string(),
            fingerprint: DeviceFingerprint::from_der(b"ubuntu-cert"),
            address: Some(format!("{ubuntu_ip}:4433")),
            favorite: true,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 100,
            last_seen_secs: Some(200),
            revoked: false,
        },
        PairedDevice {
            device_id: "qm-mac".to_string(),
            name: "mac-studio".to_string(),
            fingerprint: DeviceFingerprint::from_der(b"mac-cert"),
            address: None,
            favorite: false,
            permissions: DevicePermissions::view_only(),
            paired_at_secs: 100,
            last_seen_secs: None,
            revoked: false,
        },
        PairedDevice {
            device_id: "qm-manual".to_string(),
            name: "Lab Server".to_string(),
            fingerprint: DeviceFingerprint::from_der(b"manual-cert"),
            address: Some(format!("{manual_ip}:4433")),
            favorite: true,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 100,
            last_seen_secs: None,
            revoked: false,
        },
        PairedDevice {
            device_id: "qm-revoked".to_string(),
            name: "Old Laptop".to_string(),
            fingerprint: DeviceFingerprint::from_der(b"revoked-cert"),
            address: Some(format!("{revoked_ip}:4433")),
            favorite: true,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 100,
            last_seen_secs: None,
            revoked: true,
        },
    ];

    let discovered = vec![
        TailscalePeer {
            id: "ts-ubuntu".to_string(),
            hostname: "ubuntu-desktop".to_string(),
            dns_name: ts_dns("ubuntu-desktop").trim_end_matches('.').to_string(),
            tailscale_ips: vec![ubuntu_ip.clone()],
            online: true,
            direct_path: Some(true),
            relay: None,
            os: "linux".to_string(),
            latency_ms: Some(2.4),
        },
        TailscalePeer {
            id: "ts-mac".to_string(),
            hostname: "mac-studio".to_string(),
            dns_name: ts_dns("mac-studio").trim_end_matches('.').to_string(),
            tailscale_ips: vec![mac_ip.clone()],
            online: true,
            direct_path: Some(false),
            relay: Some("fra".to_string()),
            os: "macos".to_string(),
            latency_ms: Some(18.5),
        },
        TailscalePeer {
            id: "ts-stranger".to_string(),
            hostname: "unpaired-box".to_string(),
            dns_name: ts_dns("unpaired-box").trim_end_matches('.').to_string(),
            tailscale_ips: vec![stranger_ip.clone()],
            online: true,
            direct_path: Some(true),
            relay: None,
            os: "linux".to_string(),
            latency_ms: Some(3.1),
        },
        TailscalePeer {
            id: "ts-revoked".to_string(),
            hostname: "old-laptop".to_string(),
            dns_name: ts_dns("old-laptop").trim_end_matches('.').to_string(),
            tailscale_ips: vec![revoked_ip.clone()],
            online: true,
            direct_path: Some(true),
            relay: None,
            os: "linux".to_string(),
            latency_ms: Some(5.0),
        },
    ];

    let catalog = DeviceCatalog::build(&paired, &discovered);

    // 3 active paired (ubuntu merged by IP, mac merged by hostname, manual standalone)
    // + 2 unpaired discovered (stranger + revoked peer now treated as unpaired) = 5 unique entries.
    assert_eq!(catalog.entries().len(), 5);

    let favs = catalog.favorites();
    assert_eq!(favs.len(), 2);
    assert!(favs.iter().all(|e| e.favorite));

    let others = catalog.other_devices();
    assert_eq!(others.len(), 3);
    assert!(others.iter().all(|e| !e.favorite));

    // Verify Ubuntu merged by IP: direct, online, paired, connectable, no WoL in MVP.
    let ubuntu_entry = catalog
        .search("workstation")
        .into_iter()
        .next()
        .expect("ubuntu entry found by name");
    assert_eq!(ubuntu_entry.device_id, "qm-ubuntu");
    assert!(ubuntu_entry.paired);
    assert!(ubuntu_entry.online);
    assert_eq!(ubuntu_entry.connection_type, "direct");
    assert_eq!(ubuntu_entry.latency_ms, Some(2.4));
    assert!(ubuntu_entry.can_connect);
    assert!(!ubuntu_entry.can_wake);

    // Verify Mac merged by hostname: relayed, picked up Tailscale IP, view-only permissions.
    let mac_entry = catalog
        .search(&mac_ip)
        .into_iter()
        .next()
        .expect("mac entry found by discovered IP");
    assert_eq!(mac_entry.device_id, "qm-mac");
    assert!(mac_entry.paired);
    assert_eq!(mac_entry.connection_type, "relayed");
    assert_eq!(mac_entry.permissions, Some(DevicePermissions::view_only()));
    assert!(mac_entry.can_connect);

    // Verify manual device.
    let manual_entry = catalog
        .search("qm-manual")
        .into_iter()
        .next()
        .expect("manual entry found by device_id");
    assert!(manual_entry.paired);
    assert!(!manual_entry.online);
    assert_eq!(manual_entry.connection_type, "manual");
    assert!(manual_entry.can_connect);
    assert!(!manual_entry.can_wake);

    // Verify unpaired peer cannot connect without pairing.
    let stranger_entry = catalog
        .search("UNPAIRED-BOX")
        .into_iter()
        .next()
        .expect("case-insensitive search matches unpaired peer");
    assert!(!stranger_entry.paired);
    assert!(stranger_entry.online);
    assert!(!stranger_entry.can_connect);
    assert_eq!(stranger_entry.permissions, None);

    // Verify revoked device is no longer paired/connectable.
    let revoked_entry = catalog
        .search("old-laptop")
        .into_iter()
        .next()
        .expect("revoked host still visible only as unpaired peer");
    assert!(!revoked_entry.paired);
    assert!(!revoked_entry.can_connect);

    // Empty search returns all entries.
    assert_eq!(catalog.search("   ").len(), 5);
}

#[test]
fn device_catalog_marks_offline_paired_tailscale_peer_non_connectable_and_matches_ipv6() {
    let ipv6 = "fd7a:115c:a1e0::1234";
    let paired = vec![PairedDevice {
        device_id: "qm-ipv6-offline".to_string(),
        name: "Sleeping Studio".to_string(),
        fingerprint: DeviceFingerprint::from_der(b"ipv6-cert"),
        address: Some(format!("[{ipv6}]:4433")),
        favorite: false,
        permissions: DevicePermissions::mvp_default(),
        paired_at_secs: 500,
        last_seen_secs: Some(600),
        revoked: false,
    }];

    let discovered = vec![TailscalePeer {
        id: "ts-ipv6".to_string(),
        hostname: "studio-sleep".to_string(),
        dns_name: ts_dns("studio-sleep").trim_end_matches('.').to_string(),
        tailscale_ips: vec![ipv6.to_string()],
        online: false,
        direct_path: None,
        relay: None,
        os: "macos".to_string(),
        latency_ms: None,
    }];

    let catalog = DeviceCatalog::build(&paired, &discovered);
    assert_eq!(catalog.entries().len(), 1, "IPv6 peer must deduplicate");
    let entry = &catalog.entries()[0];
    assert!(entry.paired);
    assert!(!entry.online);
    assert_eq!(entry.connection_type, "unknown");
    assert!(!entry.can_connect);
    assert!(!entry.can_wake);
}
