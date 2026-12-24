use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use quickmote_cli::cli::{
    help_text, parse_args, CliAction, ConnectCliConfig, DecoderChoice, DevicesAction,
    DevicesCliConfig, DiagnosticsCliConfig, DisconnectCliConfig, InputModeChoice, OutputFormat,
    PairAction, PairCliConfig, RenderSinkChoice, StatusCliConfig, VerifyMvpConfig, ViewerLang,
    WakeCliConfig,
};
use quickmote_cli::error::M2Error;
use quickmote_cli::m6_mvp::{
    format_m6_verify_report, render_m6_verify_json, render_m6_verify_text, run_connect_cli,
    run_devices_cli_with_peers, run_diagnostics_cli, run_disconnect_cli,
    run_disconnect_cli_with_hooks, run_pair_cli, run_status_cli, run_verify_mvp, run_wake_cli,
    ActiveSessionRecord, ActiveSessionRegistry,
};
use quickmote_core::{
    load_or_create_identity, parse_qr_payload, DeviceFingerprint, DevicePermissions,
    FileTrustStore, PairedDevice, StorageMode, TargetCheckStatus, TrustStore,
};
use quickmote_media::{
    EncoderBackendKind, EncoderConfig, FakeVideoEncoder, FrameTimestamps, PixelFormat, RawFrame,
    VideoDimensions, VideoEncoder,
};
use quickmote_probe::sanitize::parse_json;
use quickmote_protocol::{FeatureFlags, NegotiationOffer, ProtocolVersion};
use quickmote_transport::{
    ClientAuthPolicy, EphemeralIdentity, HostStreamConfig, NetworkPolicy, QuicVideoServer,
    TransportTimeouts, VideoStreamParams,
};
use tokio::sync::watch;

fn temp_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "quickmote-m6-test-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn m6_cli_parses_devices_subcommand_variants_and_rejects_invalid() {
    let list_default = parse_args(&s(&["devices"])).expect("devices defaults");
    let CliAction::Devices(cfg) = list_default else {
        panic!("expected CliAction::Devices");
    };
    assert_eq!(cfg.config_dir, None);
    assert_eq!(cfg.output_format, OutputFormat::Text);
    assert_eq!(
        cfg.action,
        DevicesAction::List {
            search: None,
            favorites_only: false,
        }
    );

    let search = parse_args(&s(&[
        "devices",
        "--config-dir",
        "/tmp/qm-test",
        "--search",
        "ubuntu",
        "--favorites",
        "--json",
    ]))
    .expect("devices search + favorites");
    let CliAction::Devices(cfg) = search else {
        panic!("expected CliAction::Devices");
    };
    assert_eq!(cfg.config_dir, Some(PathBuf::from("/tmp/qm-test")));
    assert_eq!(cfg.output_format, OutputFormat::Json);
    assert_eq!(
        cfg.action,
        DevicesAction::List {
            search: Some("ubuntu".to_string()),
            favorites_only: true,
        }
    );

    let hex_fp = "11".repeat(32);
    let add = parse_args(&s(&[
        "devices",
        "--add",
        "ubuntu-desktop",
        "--addr",
        "127.0.0.1:4433",
        "--fingerprint",
        &hex_fp,
        "--permissions",
        "view,control",
        "--favorite",
        "--json",
    ]))
    .expect("devices --add");
    let CliAction::Devices(cfg) = add else {
        panic!("expected CliAction::Devices");
    };
    assert!(matches!(
        cfg.action,
        DevicesAction::Add {
            ref name,
            ref addr,
            permissions,
            favorite: true,
            ..
        } if name == "ubuntu-desktop"
            && addr == "127.0.0.1:4433"
            && permissions == DevicePermissions::VIEW.union(DevicePermissions::CONTROL)
    ));

    let set_perms = parse_args(&s(&["devices", "--set-permissions", "qm-1234", "view"]))
        .expect("devices --set-permissions");
    let CliAction::Devices(cfg) = set_perms else {
        panic!("expected CliAction::Devices");
    };
    assert_eq!(
        cfg.action,
        DevicesAction::SetPermissions {
            device_id: "qm-1234".to_string(),
            permissions: DevicePermissions::VIEW,
        }
    );

    let fav = parse_args(&s(&["devices", "--favorite-set", "qm-1234", "true"]))
        .expect("devices --favorite-set");
    let CliAction::Devices(cfg) = fav else {
        panic!("expected CliAction::Devices");
    };
    assert_eq!(
        cfg.action,
        DevicesAction::SetFavorite {
            device_id: "qm-1234".to_string(),
            favorite: true,
        }
    );

    let revoke = parse_args(&s(&["devices", "--revoke", "qm-1234"])).expect("devices --revoke");
    let CliAction::Devices(cfg) = revoke else {
        panic!("expected CliAction::Devices");
    };
    assert_eq!(
        cfg.action,
        DevicesAction::Revoke {
            device_id: "qm-1234".to_string(),
        }
    );

    // Validation errors: --add without --addr or --fingerprint, invalid bool, conflicting actions
    assert!(matches!(
        parse_args(&s(&["devices", "--add", "host-a"])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&["devices", "--favorite-set", "qm-1234", "maybe"])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&[
            "devices",
            "--revoke",
            "qm-1",
            "--set-permissions",
            "qm-1",
            "view"
        ])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn m6_cli_parses_pair_subcommand_generate_and_accept() {
    let default_pair = parse_args(&s(&["pair"])).expect("pair defaults");
    let CliAction::Pair(cfg) = default_pair else {
        panic!("expected CliAction::Pair");
    };
    assert!(!cfg.portable);
    assert_eq!(cfg.output_format, OutputFormat::Text);
    assert!(matches!(
        cfg.action,
        PairAction::Generate { ttl_secs: 300, .. }
    ));

    let custom_gen = parse_args(&s(&[
        "pair",
        "--config-dir",
        "/tmp/qm-pair",
        "--name",
        "workstation",
        "--addr",
        "127.0.0.1:5433",
        "--ttl-secs",
        "120",
        "--portable",
        "--json",
    ]))
    .expect("pair generate custom");
    let CliAction::Pair(cfg) = custom_gen else {
        panic!("expected CliAction::Pair");
    };
    assert!(cfg.portable);
    assert_eq!(cfg.output_format, OutputFormat::Json);
    assert_eq!(
        cfg.action,
        PairAction::Generate {
            require_approval: false,
            name: "workstation".to_string(),
            addr: "127.0.0.1:5433".to_string(),
            ttl_secs: 120,
        }
    );

    let fp = "22".repeat(32);
    let accept = parse_args(&s(&[
        "pair",
        "--accept-code",
        "2345-6789",
        "--peer-name",
        "laptop",
        "--peer-fingerprint",
        &fp,
        "--permissions",
        "view,clipboard",
        "--json",
    ]))
    .expect("pair --accept-code");
    let CliAction::Pair(cfg) = accept else {
        panic!("expected CliAction::Pair");
    };
    assert!(matches!(
        cfg.action,
        PairAction::Accept {
            ref code,
            ref peer_name,
            permissions,
            ..
        } if code == "2345-6789"
            && peer_name == "laptop"
            && permissions == DevicePermissions::VIEW.union(DevicePermissions::CLIPBOARD)
    ));

    // --accept-code without --peer-name or --peer-fingerprint fails
    assert!(matches!(
        parse_args(&s(&["pair", "--accept-code", "2345-6789"])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn m6_cli_parses_connect_status_disconnect_diagnostics_wake_and_verify_mvp() {
    let connect = parse_args(&s(&[
        "connect",
        "ubuntu-desktop",
        "--config-dir",
        "/tmp/qm-cfg",
        "--portable",
        "--remember-pairing",
        "--reconnect-window-secs",
        "90",
        "--allow-loopback",
        "--decoder",
        "software",
        "--render",
        "linux-window",
        "--lang",
        "pl",
        "--max-frames",
        "10",
        "--no-input",
        "--input-mode",
        "physical",
        "--idle-timeout-secs",
        "60",
        "--json",
    ]))
    .expect("connect full options");
    let CliAction::Connect(ccfg) = connect else {
        panic!("expected CliAction::Connect");
    };
    assert_eq!(ccfg.target, "ubuntu-desktop");
    assert!(ccfg.portable);
    assert!(ccfg.remember_pairing);
    assert_eq!(ccfg.reconnect_window_secs, 90);
    assert!(ccfg.allow_loopback);
    assert_eq!(ccfg.decoder, DecoderChoice::Software);
    assert_eq!(ccfg.render, RenderSinkChoice::LinuxWindow);
    assert_eq!(ccfg.lang, ViewerLang::Pl);
    assert_eq!(ccfg.max_frames, 10);
    assert!(!ccfg.enable_input);
    assert_eq!(ccfg.input_mode, InputModeChoice::Physical);
    assert_eq!(ccfg.idle_timeout_secs, 60);
    assert_eq!(ccfg.output_format, OutputFormat::Json);

    // connect requires target
    assert!(matches!(parse_args(&s(&["connect"])), Err(M2Error::Cli(_))));

    let status = parse_args(&s(&["status", "--portable", "--json"])).expect("status");
    let CliAction::Status(scfg) = status else {
        panic!("expected CliAction::Status");
    };
    assert!(scfg.portable);
    assert_eq!(scfg.output_format, OutputFormat::Json);

    let disconnect_any = parse_args(&s(&["disconnect"])).expect("disconnect no target");
    let CliAction::Disconnect(dcfg) = disconnect_any else {
        panic!("expected CliAction::Disconnect");
    };
    assert_eq!(dcfg.target, None);

    let disconnect_target =
        parse_args(&s(&["disconnect", "ubuntu-desktop", "--json"])).expect("disconnect target");
    let CliAction::Disconnect(dcfg) = disconnect_target else {
        panic!("expected CliAction::Disconnect");
    };
    assert_eq!(dcfg.target.as_deref(), Some("ubuntu-desktop"));
    assert_eq!(dcfg.output_format, OutputFormat::Json);

    let diag = parse_args(&s(&["diagnostics", "--json"])).expect("diagnostics");
    let CliAction::Diagnostics(diag_cfg) = diag else {
        panic!("expected CliAction::Diagnostics");
    };
    assert_eq!(diag_cfg.output_format, OutputFormat::Json);

    let wake = parse_args(&s(&["wake", "ubuntu-desktop", "--json"])).expect("wake");
    let CliAction::Wake(wcfg) = wake else {
        panic!("expected CliAction::Wake");
    };
    assert_eq!(wcfg.target, "ubuntu-desktop");
    assert_eq!(wcfg.output_format, OutputFormat::Json);
    assert!(matches!(parse_args(&s(&["wake"])), Err(M2Error::Cli(_))));

    let verify_default = parse_args(&s(&["verify-mvp"])).expect("verify-mvp defaults");
    let CliAction::VerifyMvp(vcfg) = verify_default else {
        panic!("expected CliAction::VerifyMvp");
    };
    assert_eq!(vcfg.width, 1280);
    assert_eq!(vcfg.height, 720);
    assert_eq!(vcfg.fps, 60);
    assert_eq!(vcfg.frames, 20);
    assert_eq!(vcfg.clicks, 8);
    assert_eq!(vcfg.bitrate_kbps, 6000);
    assert!(!vcfg.pace_realtime);
    assert_eq!(vcfg.output_format, OutputFormat::Text);

    let verify_custom = parse_args(&s(&[
        "verify-mvp",
        "--width",
        "2560",
        "--height",
        "1440",
        "--fps",
        "60",
        "--frames",
        "15",
        "--clicks",
        "6",
        "--bitrate-kbps",
        "12000",
        "--pace-realtime",
        "--json",
    ]))
    .expect("verify-mvp custom");
    let CliAction::VerifyMvp(vcfg) = verify_custom else {
        panic!("expected CliAction::VerifyMvp");
    };
    assert_eq!(vcfg.width, 2560);
    assert_eq!(vcfg.height, 1440);
    assert_eq!(vcfg.frames, 15);
    assert_eq!(vcfg.clicks, 6);
    assert_eq!(vcfg.bitrate_kbps, 12000);
    assert!(vcfg.pace_realtime);
    assert_eq!(vcfg.output_format, OutputFormat::Json);

    let help = help_text();
    for token in [
        "devices",
        "pair",
        "connect",
        "status",
        "disconnect",
        "diagnostics",
        "wake",
        "verify-mvp",
    ] {
        assert!(help.contains(token), "help_text missing `{token}`");
    }
}

#[test]
fn devices_cli_manages_paired_devices_favorites_permissions_search_and_revocation() {
    let dir = temp_test_dir("devices");
    let fp_a = DeviceFingerprint::parse_hex(&"aa".repeat(32)).unwrap();
    let fp_b = DeviceFingerprint::parse_hex(&"bb".repeat(32)).unwrap();

    // Add favorite device A
    let add_a_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::Add {
                name: "ubuntu-desktop".to_string(),
                addr: "127.0.0.1:4433".to_string(),
                fingerprint: fp_a,
                permissions: DevicePermissions::mvp_default(),
                favorite: true,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("add device A");
    let add_a_json = parse_json(&add_a_out).expect("valid JSON");
    let id_a = add_a_json
        .get("device")
        .and_then(|d| d.get("device_id"))
        .and_then(|v| v.as_str())
        .expect("device_id")
        .to_string();

    // Add non-favorite device B
    let add_b_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::Add {
                name: "mac-studio".to_string(),
                addr: "127.0.0.1:4434".to_string(),
                fingerprint: fp_b,
                permissions: DevicePermissions::view_only(),
                favorite: false,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("add device B");
    let add_b_json = parse_json(&add_b_out).expect("valid JSON");
    let id_b = add_b_json
        .get("device")
        .and_then(|d| d.get("device_id"))
        .and_then(|v| v.as_str())
        .expect("device_id")
        .to_string();

    // List favorites only -> 1 device
    let fav_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::List {
                search: None,
                favorites_only: true,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("list favorites");
    let fav_json = parse_json(&fav_out).expect("valid JSON");
    let fav_devices = fav_json
        .get("devices")
        .and_then(|v| v.as_array())
        .expect("devices array");
    assert_eq!(fav_devices.len(), 1);
    assert_eq!(
        fav_devices[0].get("name").and_then(|v| v.as_str()),
        Some("ubuntu-desktop")
    );

    // Search "mac" -> 1 device
    let search_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::List {
                search: Some("mac".to_string()),
                favorites_only: false,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("search mac");
    let search_json = parse_json(&search_out).expect("valid JSON");
    assert_eq!(
        search_json
            .get("devices")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(1)
    );

    // Update permissions & favorite on device B
    let perm_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::SetPermissions {
                device_id: id_b.clone(),
                permissions: DevicePermissions::VIEW.union(DevicePermissions::CONTROL),
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("set permissions");
    let perm_json = parse_json(&perm_out).expect("valid JSON");
    assert_eq!(
        perm_json
            .get("device")
            .and_then(|d| d.get("permissions"))
            .and_then(|v| v.as_str()),
        Some("view,control")
    );

    let fav_set_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::SetFavorite {
                device_id: id_b.clone(),
                favorite: true,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("set favorite");
    assert_eq!(
        parse_json(&fav_set_out)
            .unwrap()
            .get("device")
            .and_then(|d| d.get("favorite"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    // Revoke device A
    let revoke_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::Revoke { device_id: id_a },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("revoke device A");
    assert_eq!(
        parse_json(&revoke_out)
            .unwrap()
            .get("device")
            .and_then(|d| d.get("revoked"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    // Listing active devices now shows only device B
    let active_out = run_devices_cli_with_peers(
        &DevicesCliConfig {
            config_dir: Some(dir.clone()),
            action: DevicesAction::List {
                search: None,
                favorites_only: false,
            },
            output_format: OutputFormat::Json,
        },
        &[],
    )
    .expect("list active");
    let active_json = parse_json(&active_out).unwrap();
    let active_devices = active_json
        .get("devices")
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(active_devices.len(), 1);
    assert_eq!(
        active_devices[0].get("device_id").and_then(|v| v.as_str()),
        Some(id_b.as_str())
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pair_cli_persists_challenges_across_invocations_and_portable_writes_zero_files() {
    let dir = temp_test_dir("pair");
    let gen_out = run_pair_cli(&PairCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        action: PairAction::Generate {
            require_approval: false,
            name: "ubuntu-host".to_string(),
            addr: "127.0.0.1:4433".to_string(),
            ttl_secs: 300,
        },
        output_format: OutputFormat::Json,
    })
    .expect("pair generate");

    let gen_json = parse_json(&gen_out).expect("valid JSON");
    let code = gen_json
        .get("code")
        .and_then(|v| v.as_str())
        .expect("pairing code")
        .to_string();
    let qr_uri = gen_json
        .get("qr_uri")
        .and_then(|v| v.as_str())
        .expect("qr_uri");
    let parsed_qr = parse_qr_payload(qr_uri).expect("valid QR payload");
    assert_eq!(parsed_qr.code.as_str(), code.as_str());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join("pending-pairings.json"))
            .expect("pending-pairings.json exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Redeem in a separate invocation
    let peer_fp = DeviceFingerprint::parse_hex(&"cc".repeat(32)).unwrap();
    let accept_out = run_pair_cli(&PairCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        action: PairAction::Accept {
            code: code.clone(),
            peer_name: "mac-client".to_string(),
            peer_fingerprint: peer_fp,
            permissions: DevicePermissions::mvp_default(),
        },
        output_format: OutputFormat::Json,
    })
    .expect("pair accept");
    let accept_json = parse_json(&accept_out).expect("valid JSON");
    assert_eq!(
        accept_json.get("paired").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        accept_json
            .get("confirmation_code")
            .and_then(|v| v.as_str())
            .map(str::len),
        Some(6)
    );

    // Replaying single-use code MUST fail
    assert!(run_pair_cli(&PairCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        action: PairAction::Accept {
            code,
            peer_name: "mac-client-replay".to_string(),
            peer_fingerprint: peer_fp,
            permissions: DevicePermissions::mvp_default(),
        },
        output_format: OutputFormat::Json,
    })
    .is_err());

    // Portable mode writes ZERO files
    let portable_dir = temp_test_dir("pair-portable");
    let portable_out = run_pair_cli(&PairCliConfig {
        config_dir: Some(portable_dir.clone()),
        portable: true,
        action: PairAction::Generate {
            require_approval: false,
            name: "ephemeral-host".to_string(),
            addr: "127.0.0.1:4433".to_string(),
            ttl_secs: 300,
        },
        output_format: OutputFormat::Json,
    })
    .expect("portable pair");
    assert!(parse_json(&portable_out).is_ok());
    assert!(
        !portable_dir.exists(),
        "portable pair must not create any directory or files"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn status_disconnect_diagnostics_and_wake_cli_behave_honestly() {
    let portable_dir = temp_test_dir("status-portable");
    let portable_status = run_status_cli(&StatusCliConfig {
        config_dir: Some(portable_dir.clone()),
        portable: true,
        output_format: OutputFormat::Json,
    })
    .expect("portable status");
    let pjson = parse_json(&portable_status).expect("valid JSON");
    assert_eq!(
        pjson.get("storage_mode").and_then(|v| v.as_str()),
        Some("portable")
    );
    assert!(
        !portable_dir.exists(),
        "portable status must write zero files"
    );

    let dir = temp_test_dir("status-persist");
    let uninit = run_status_cli(&StatusCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        output_format: OutputFormat::Json,
    })
    .expect("read-only status on fresh dir");
    assert!(
        !dir.exists(),
        "status on an uninitialized directory must be strictly read-only and write zero files"
    );
    let j_uninit = parse_json(&uninit).unwrap();
    assert!(j_uninit
        .get("fingerprint")
        .is_some_and(|v| v.as_str().is_none()));
    assert_eq!(
        j_uninit.get("storage_mode").and_then(|v| v.as_str()),
        Some("persistent")
    );

    let created =
        load_or_create_identity(&StorageMode::Persistent { dir: dir.clone() }, "custom-host")
            .expect("create persistent identity");
    let s1 = run_status_cli(&StatusCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        output_format: OutputFormat::Json,
    })
    .expect("persistent status 1");
    let s2 = run_status_cli(&StatusCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        output_format: OutputFormat::Json,
    })
    .expect("persistent status 2");
    let j1 = parse_json(&s1).unwrap();
    let j2 = parse_json(&s2).unwrap();
    assert_eq!(
        j1.get("fingerprint").and_then(|v| v.as_str()),
        Some(created.fingerprint.to_hex_colon().as_str())
    );
    assert_eq!(
        j1.get("fingerprint").and_then(|v| v.as_str()),
        j2.get("fingerprint").and_then(|v| v.as_str())
    );

    // Session registry & disconnect rules (target required when >1 active)
    let mut reg = ActiveSessionRegistry::open(dir.join("sessions.json")).expect("open registry");
    reg.register(ActiveSessionRecord {
        record_id: "sess-1".to_string(),
        target: "ubuntu-desktop".to_string(),
        device_id: Some("qm-ubuntu".to_string()),
        address: "127.0.0.1:4433".to_string(),
        started_at_secs: 1000,
        pid: std::process::id(),
    })
    .expect("register 1");
    reg.register(ActiveSessionRecord {
        record_id: "sess-2".to_string(),
        target: "mac-studio".to_string(),
        device_id: Some("qm-mac".to_string()),
        address: "127.0.0.1:4434".to_string(),
        started_at_secs: 1001,
        pid: std::process::id(),
    })
    .expect("register 2");

    // Multiple active sessions + omitted target MUST fail explicitly
    let err = run_disconnect_cli(&DisconnectCliConfig {
        target: None,
        config_dir: Some(dir.clone()),
        output_format: OutputFormat::Json,
    })
    .expect_err("disconnect without target must fail when >1 sessions active");
    assert!(err.to_string().contains("multiple active sessions"));

    // Targeted disconnect removes sess-1
    let disc1 = run_disconnect_cli(&DisconnectCliConfig {
        target: Some("ubuntu-desktop".to_string()),
        config_dir: Some(dir.clone()),
        output_format: OutputFormat::Json,
    })
    .expect("targeted disconnect");
    assert_eq!(
        parse_json(&disc1)
            .unwrap()
            .get("disconnected")
            .and_then(|d| d.get("session_id"))
            .and_then(|v| v.as_str()),
        Some("sess-1")
    );

    // Now only 1 session remains -> disconnect without target succeeds
    let disc2 = run_disconnect_cli(&DisconnectCliConfig {
        target: None,
        config_dir: Some(dir.clone()),
        output_format: OutputFormat::Json,
    })
    .expect("single-session disconnect");
    assert_eq!(
        parse_json(&disc2)
            .unwrap()
            .get("disconnected")
            .and_then(|d| d.get("session_id"))
            .and_then(|v| v.as_str()),
        Some("sess-2")
    );

    // Diagnostics snapshot
    let diag_out = run_diagnostics_cli(&DiagnosticsCliConfig {
        config_dir: Some(dir.clone()),
        output_format: OutputFormat::Json,
    })
    .expect("diagnostics");
    let diag_json = parse_json(&diag_out).expect("valid diagnostics JSON");
    assert!(diag_json.get("platform").and_then(|v| v.as_str()).is_some());
    assert!(diag_json.get("binary_size_mb").is_some());

    // Wake command honestly reports planned post-MVP 0.3
    let wake_out = run_wake_cli(&WakeCliConfig {
        target: "ubuntu-desktop".to_string(),
        config_dir: Some(dir.clone()),
        output_format: OutputFormat::Json,
    })
    .expect("wake");
    let wake_json = parse_json(&wake_out).expect("valid wake JSON");
    assert_eq!(
        wake_json.get("can_wake").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        wake_json.get("planned_release").and_then(|v| v.as_str()),
        Some("0.3")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn connect_cli_resolves_paired_target_streams_over_loopback_and_honors_cancel() {
    let host_dir = temp_test_dir("connect-host");
    let client_dir = temp_test_dir("connect-client");

    let host_id = load_or_create_identity(
        &StorageMode::Persistent {
            dir: host_dir.clone(),
        },
        "host-node",
    )
    .expect("host identity");
    let client_id = load_or_create_identity(
        &StorageMode::Persistent {
            dir: client_dir.clone(),
        },
        "client-node",
    )
    .expect("client identity");

    let host_tls = EphemeralIdentity::from_der(host_id.cert_der.clone(), host_id.key_der.clone())
        .expect("host tls");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS)
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::CLIPBOARD_TEXT),
        codecs: vec![quickmote_media::Codec::H264],
        app_version: "0.1.0-test".to_string(),
    };
    let server = QuicVideoServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer,
            video: VideoStreamParams {
                width: 64,
                height: 64,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
        TransportTimeouts::default(),
        host_tls,
        ClientAuthPolicy::AcceptAnyClientCert,
    )
    .expect("bind server");
    let addr = server.local_addr().expect("local addr");

    // Register host in client's trust store by name "ubuntu-lab"
    let mut client_trust =
        FileTrustStore::open(client_dir.join("trust-store.json")).expect("client trust");
    client_trust
        .upsert_device(PairedDevice {
            device_id: host_id.device_id.clone(),
            name: "ubuntu-lab".to_string(),
            fingerprint: host_id.fingerprint,
            address: Some(addr.to_string()),
            favorite: true,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 1000,
            last_seen_secs: None,
            revoked: false,
        })
        .expect("upsert host");

    let expected_client_fp = client_id.fingerprint;
    let server_task = tokio::spawn(async move {
        let mut session = server
            .accept_session_with_authorizer(move |peer_fp, client_offer| {
                let Some(fp) = peer_fp else {
                    return Err("missing client cert".to_string());
                };
                if fp.as_bytes() != expected_client_fp.as_bytes() {
                    return Err("unpaired client".to_string());
                }
                Ok(client_offer.features)
            })
            .await
            .expect("accept authorized client");

        let dims = VideoDimensions::new(64, 64).unwrap();
        let mut enc = FakeVideoEncoder::new(EncoderConfig {
            dimensions: dims,
            fps: 60,
            bitrate_kbps: 1000,
            keyframe_interval: 30,
            input_format: PixelFormat::Rgb24,
            vaapi_device: None,
        })
        .unwrap();
        for seq in 0u64..10 {
            let raw = RawFrame::new(
                seq,
                dims,
                PixelFormat::Rgb24,
                FrameTimestamps {
                    capture_start_us: seq * 16_666,
                    capture_done_us: seq * 16_666 + 100,
                },
                vec![0x42; 64 * 64 * 3],
            )
            .unwrap();
            let pkts = enc.encode(&raw).unwrap();
            for pkt in pkts {
                let _ = session.send_video_packet(&pkt);
            }
            if matches!(
                tokio::time::timeout(Duration::from_millis(15), session.handle_control_once())
                    .await,
                Ok(Ok(quickmote_transport::HostControlEvent::SessionEnded { .. }) | Err(_))
            ) {
                break;
            }
        }
        let _ = session.send_session_end("done").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.close();
        server.close();
    });

    let report = run_connect_cli(
        &ConnectCliConfig {
            target: "ubuntu-lab".to_string(),
            config_dir: Some(client_dir.clone()),
            portable: false,
            remember_pairing: false,
            pair_code_stdin: false,
            reconnect_window_secs: 5,
            allow_loopback: true,
            fingerprint: None,
            decoder: DecoderChoice::Fake,
            render: RenderSinkChoice::Headless,
            viewer_bin: None,
            lang: ViewerLang::En,
            max_frames: 3,
            preferred_width: 0,
            preferred_height: 0,
            enable_input: true,
            input_mode: InputModeChoice::AutoTranslate,
            idle_timeout_secs: 30,
            output_format: OutputFormat::Json,
        },
        None,
    )
    .await
    .expect("connect by paired device name");

    server_task.await.expect("server task");
    assert_eq!(report.metrics.frames_rendered, 3);
    // Session registry cleaned up after session completes
    let reg = ActiveSessionRegistry::open(client_dir.join("sessions.json")).unwrap();
    assert!(reg.list().is_empty());

    // Pre-cancelled shutdown immediately halts reconnect loop against unreachable port
    let (tx, rx) = watch::channel(true);
    let _keep = tx;
    let dummy_fp =
        quickmote_transport::CertificateFingerprint::parse_hex(&"cc".repeat(32)).unwrap();
    let cancel_err = run_connect_cli(
        &ConnectCliConfig {
            target: "127.0.0.1:1".to_string(),
            config_dir: Some(client_dir.clone()),
            portable: true,
            remember_pairing: false,
            pair_code_stdin: false,
            reconnect_window_secs: 120,
            allow_loopback: true,
            fingerprint: Some(dummy_fp),
            decoder: DecoderChoice::Fake,
            render: RenderSinkChoice::Headless,
            viewer_bin: None,
            lang: ViewerLang::En,
            max_frames: 1,
            preferred_width: 0,
            preferred_height: 0,
            enable_input: false,
            input_mode: InputModeChoice::AutoTranslate,
            idle_timeout_secs: 5,
            output_format: OutputFormat::Json,
        },
        Some(rx),
    )
    .await
    .expect_err("pre-cancelled connect must stop immediately");
    assert!(cancel_err.to_string().contains("cancelled"));

    let _ = fs::remove_dir_all(&host_dir);
    let _ = fs::remove_dir_all(&client_dir);
}

#[tokio::test]
async fn verify_mvp_runs_live_quic_trust_reconnect_clipboard_bidirectional_and_resource_checks() {
    let report = run_verify_mvp(&VerifyMvpConfig {
        width: 640,
        height: 360,
        fps: 60,
        frames: 8,
        clicks: 4,
        bitrate_kbps: 4000,
        pace_realtime: false,
        output_format: OutputFormat::Json,
    })
    .await
    .expect("verify-mvp should complete cleanly");

    assert_eq!(report.mode, "verify-mvp");
    assert!(report.trust_and_pairing.all_passed());
    assert!(report.reconnect_and_restore.all_passed());
    assert!(report.clipboard_sync.all_passed());
    assert!(report.bidirectional_readiness.all_passed());
    let perf = &report.performance_and_resources;
    assert!(perf.achieved_fps > 0.0, "no decoded loopback frames");
    assert!(
        perf.time_to_usable_ms > 0.0 && perf.time_to_usable_ms < 1000.0,
        "expected the first decoded frame within 1000 ms, got {:.2} ms",
        perf.time_to_usable_ms
    );
    assert!(report.performance_and_resources.binary_size_mb < 50.0);
    assert_eq!(report.performance_and_resources.click_timeouts, 0);
    assert!(
        report
            .performance_and_resources
            .resource_evaluations
            .iter()
            .any(|ev| ev.status == TargetCheckStatus::Unverified),
        "unmeasured resource targets must be reported honestly as Unverified"
    );
    assert!(!report.unverified_items.is_empty());

    let json = render_m6_verify_json(&report);
    let parsed = parse_json(&json).expect("verify-mvp JSON must be valid RFC 8259");
    assert_eq!(
        parsed.get("mode").and_then(|v| v.as_str()),
        Some("verify-mvp")
    );
    assert_eq!(
        parsed
            .get("trust_and_pairing")
            .and_then(|v| v.get("all_passed"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("reconnect_and_restore")
            .and_then(|v| v.get("all_passed"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("clipboard_sync")
            .and_then(|v| v.get("all_passed"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    let text = render_m6_verify_text(&report);
    assert!(text.contains("Quickmote M6 Complete MVP Verification Report"));
    assert!(text.contains("UNVERIFIED"));
    assert_eq!(format_m6_verify_report(&report, OutputFormat::Json), json);
    assert_eq!(format_m6_verify_report(&report, OutputFormat::Text), text);
}

#[test]
fn resolve_connect_target_rejects_revoked_and_unknown_devices() {
    let dir = temp_test_dir("resolve-revoked");
    let fp = DeviceFingerprint::parse_hex(&"dd".repeat(32)).unwrap();
    let mut store = FileTrustStore::open(dir.join("trust-store.json")).unwrap();
    store
        .upsert_device(PairedDevice {
            device_id: "qm-revoked-host".to_string(),
            name: "revoked-box".to_string(),
            fingerprint: fp,
            address: Some("127.0.0.1:4433".to_string()),
            favorite: false,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 1000,
            last_seen_secs: None,
            revoked: true,
        })
        .unwrap();

    let base_cfg =
        |target: &str, fingerprint: Option<quickmote_transport::CertificateFingerprint>| {
            ConnectCliConfig {
                target: target.to_string(),
                config_dir: Some(dir.clone()),
                portable: false,
                remember_pairing: false,
                pair_code_stdin: false,
                reconnect_window_secs: 120,
                allow_loopback: true,
                fingerprint,
                decoder: DecoderChoice::Auto,
                render: RenderSinkChoice::Headless,
                viewer_bin: None,
                lang: ViewerLang::En,
                max_frames: 0,
                preferred_width: 0,
                preferred_height: 0,
                enable_input: true,
                input_mode: InputModeChoice::AutoTranslate,
                idle_timeout_secs: 120,
                output_format: OutputFormat::Text,
            }
        };

    let err = quickmote_cli::resolve_connect_target(&base_cfg("revoked-box", None))
        .expect_err("revoked paired device must be rejected");
    assert!(err.to_string().contains("revoked"));

    // Direct ip:port matching a revoked trust-store entry MUST also be rejected
    let revoked_direct = quickmote_cli::resolve_connect_target(&base_cfg("127.0.0.1:4433", None))
        .expect_err("direct ip:port matching revoked device must be rejected");
    assert!(revoked_direct.to_string().contains("revoked"));

    let unknown_err = quickmote_cli::resolve_connect_target(&base_cfg("does-not-exist", None))
        .expect_err("unknown non-socket target must be rejected");
    assert!(unknown_err.to_string().contains("unknown target"));

    // Direct ip:port without pairing or --fingerprint MUST be rejected (no silent TOFU)
    let unpinned_err = quickmote_cli::resolve_connect_target(&base_cfg("127.0.0.1:5555", None))
        .expect_err("unpaired direct ip:port without --fingerprint must be rejected");
    assert!(unpinned_err.to_string().contains("fingerprint"));

    let explicit_fp =
        quickmote_transport::CertificateFingerprint::parse_hex(&"ee".repeat(32)).unwrap();
    let direct =
        quickmote_cli::resolve_connect_target(&base_cfg("127.0.0.1:5555", Some(explicit_fp)))
            .expect("direct socket addr with explicit --fingerprint should resolve");
    assert_eq!(direct.socket_addr.port(), 5555);
    assert_eq!(direct.pinned_fingerprint, Some(explicit_fp));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pair_qr_uri_preserves_tailscale_address_without_redaction() {
    let dir = temp_test_dir("pair-qr-ts");
    let ts_addr = format!("{}:4433", Ipv4Addr::new(100, 64, 10, 20));
    let json_out = run_pair_cli(&PairCliConfig {
        config_dir: Some(dir.clone()),
        portable: false,
        action: PairAction::Generate {
            require_approval: false,
            name: "ubuntu-host".to_string(),
            addr: ts_addr.clone(),
            ttl_secs: 300,
        },
        output_format: OutputFormat::Json,
    })
    .expect("generate pairing QR for Tailscale address");

    let parsed_json = parse_json(&json_out).expect("valid JSON");
    let qr_uri = parsed_json
        .get("qr_uri")
        .and_then(|v| v.as_str())
        .expect("qr_uri field");
    assert!(
        !qr_uri.contains("redacted"),
        "operational QR URI must not redact the host Tailscale address: {qr_uri}"
    );
    let decoded = quickmote_core::parse_qr_payload(qr_uri).expect("parse emitted QR URI");
    assert_eq!(decoded.host_addr, ts_addr);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn disconnect_prunes_dead_pids_and_signals_live_client_process() {
    let dir = temp_test_dir("disconnect-hooks");
    let mut reg = ActiveSessionRegistry::open(dir.join("sessions.json")).unwrap();
    reg.register(ActiveSessionRecord {
        record_id: "sess-dead".to_string(),
        target: "dead-host".to_string(),
        device_id: None,
        address: "127.0.0.1:4431".to_string(),
        started_at_secs: 1000,
        pid: 999_991,
    })
    .unwrap();
    reg.register(ActiveSessionRecord {
        record_id: "sess-live".to_string(),
        target: "live-host".to_string(),
        device_id: None,
        address: "127.0.0.1:4432".to_string(),
        started_at_secs: 1001,
        pid: 999_992,
    })
    .unwrap();

    let mut signaled_pids = Vec::new();
    let out = run_disconnect_cli_with_hooks(
        &DisconnectCliConfig {
            target: None,
            config_dir: Some(dir.clone()),
            output_format: OutputFormat::Json,
        },
        |pid| pid == 999_992,
        |pid| {
            signaled_pids.push(pid);
            true
        },
    )
    .expect("dead PID should be pruned so remaining live session disconnects cleanly");

    assert_eq!(signaled_pids, vec![999_992]);
    let parsed = parse_json(&out).expect("valid JSON");
    assert_eq!(
        parsed
            .get("disconnected")
            .and_then(|v| v.get("session_id"))
            .and_then(|v| v.as_str()),
        Some("sess-live")
    );
    assert_eq!(
        parsed
            .get("disconnected")
            .and_then(|v| v.get("signaled_pid"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(out.contains("\"remaining_sessions\": 0"));
    assert!(ActiveSessionRegistry::open(dir.join("sessions.json"))
        .unwrap()
        .list()
        .is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn one_step_quic_pairing_mutually_trusts_host_and_client_and_allows_immediate_connect() {
    let host_dir = temp_test_dir("one-step-pair-host");
    let client_dir = temp_test_dir("one-step-pair-client");

    // 1. Host generates a single-use pairing code in host_dir
    let pair_gen_json = run_pair_cli(&PairCliConfig {
        config_dir: Some(host_dir.clone()),
        portable: false,
        action: PairAction::Generate {
            require_approval: false,
            name: "ubuntu-host".to_string(),
            addr: "127.0.0.1:4433".to_string(),
            ttl_secs: 300,
        },
        output_format: OutputFormat::Json,
    })
    .expect("generate host pairing code");
    let gen_parsed = parse_json(&pair_gen_json).expect("valid JSON");
    let code = gen_parsed
        .get("code")
        .and_then(|v| v.as_str())
        .expect("code")
        .to_string();

    // 2. Host starts QUIC server using its persistent identity & accept_session_or_pair
    let host_identity = load_or_create_identity(
        &StorageMode::Persistent {
            dir: host_dir.clone(),
        },
        "ubuntu-host",
    )
    .expect("load host identity");
    let host_tls = EphemeralIdentity::from_der(
        host_identity.cert_der.clone(),
        host_identity.key_der.clone(),
    )
    .unwrap();
    let dims = VideoDimensions::new(64, 64).unwrap();
    let server = QuicVideoServer::bind_with_identity(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: quickmote_cli::negotiation_offer(true),
            video: VideoStreamParams {
                width: dims.width,
                height: dims.height,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
        TransportTimeouts::default(),
        host_tls,
        ClientAuthPolicy::AcceptAnyClientCert,
    )
    .unwrap();
    let host_addr = server.local_addr().unwrap();

    let host_dir_task = host_dir.clone();
    let server_task = tokio::spawn(async move {
        // First connection: 1-step PairRequest
        let incoming = server
            .accept_session_or_pair(
                |_fp, _offer| Err("expected PairRequest first".to_string()),
                move |peer_fp, _peer_remote_addr, req_code, req_client_name| {
                    let fp = peer_fp.ok_or_else(|| "missing client cert".to_string())?;
                    let dev_fp = DeviceFingerprint::parse_hex(&fp.to_hex_colon())
                        .map_err(|e| e.to_string())?;
                    // Redeem through pair --accept-code flow
                    let accept_out = run_pair_cli(&PairCliConfig {
                        config_dir: Some(host_dir_task.clone()),
                        portable: false,
                        action: PairAction::Accept {
                            code: req_code.to_string(),
                            peer_name: req_client_name.to_string(),
                            peer_fingerprint: dev_fp,
                            permissions: DevicePermissions::mvp_default(),
                        },
                        output_format: OutputFormat::Json,
                    })
                    .map_err(|e| e.to_string())?;
                    assert!(accept_out.contains("\"paired\": true"));
                    Ok(quickmote_transport::QuicPairApproval {
                        host_device_id: "qm-ubuntu-host".to_string(),
                        host_name: "ubuntu-host".to_string(),
                        permissions_bits: DevicePermissions::mvp_default().bits(),
                    })
                },
            )
            .await
            .expect("accept pairing");
        assert!(matches!(
            incoming,
            quickmote_transport::IncomingPeerConnection::Paired { .. }
        ));
        server.close();
    });

    // 3. Client runs one-step `pair --remote <host_addr> --code <code>`
    let pair_remote_out = quickmote_cli::run_pair_cli_async(&PairCliConfig {
        config_dir: Some(client_dir.clone()),
        portable: false,
        action: PairAction::Remote {
            remote_addr: host_addr,
            code,
            client_name: "mac-client".to_string(),
            host_name_override: Some("ubuntu-host".to_string()),
            expected_fingerprint: None,
            favorite: true,
            allow_loopback: true,
        },
        output_format: OutputFormat::Json,
    })
    .await
    .expect("1-step remote QUIC pairing must succeed");
    server_task.await.expect("server task");

    let remote_parsed = parse_json(&pair_remote_out).expect("valid JSON");
    assert_eq!(
        remote_parsed.get("paired").and_then(|v| v.as_bool()),
        Some(true)
    );

    // 4. Verify BOTH host and client trust stores now contain each other
    let host_store = FileTrustStore::open(host_dir.join("trust-store.json")).unwrap();
    assert_eq!(host_store.list_active().len(), 1);
    assert_eq!(host_store.list_active()[0].name, "mac-client");

    let client_store = FileTrustStore::open(client_dir.join("trust-store.json")).unwrap();
    assert_eq!(client_store.list_active().len(), 1);
    assert_eq!(client_store.list_active()[0].name, "ubuntu-host");
    assert!(client_store.list_active()[0].favorite);
    assert_eq!(
        client_store.list_active()[0].fingerprint,
        host_identity.fingerprint
    );

    let _ = fs::remove_dir_all(&host_dir);
    let _ = fs::remove_dir_all(&client_dir);
}

#[test]
fn resolve_paired_device_address_falls_back_to_tailscale_peer_discovery() {
    let ts_ip = Ipv4Addr::new(100, 64, 42, 7).to_string();
    let device = PairedDevice {
        device_id: "qm-linux-1".to_string(),
        name: "ubuntu-box".to_string(),
        fingerprint: DeviceFingerprint::parse_hex(&"ab".repeat(32)).unwrap(),
        address: None,
        favorite: false,
        permissions: DevicePermissions::mvp_default(),
        paired_at_secs: 1000,
        last_seen_secs: None,
        revoked: false,
    };
    let peers = vec![quickmote_core::TailscalePeer {
        id: "node-1".to_string(),
        hostname: "ubuntu-box".to_string(),
        dns_name: "ubuntu-box.example.invalid".to_string(),
        tailscale_ips: vec![ts_ip.clone()],
        online: true,
        direct_path: Some(true),
        relay: None,
        os: "linux".to_string(),
        latency_ms: Some(1.5),
    }];
    let resolved =
        quickmote_cli::m6_mvp::resolve_paired_device_socket_addr_from_peers(&device, &peers)
            .expect("should resolve paired device address from Tailscale peer hostname");
    assert_eq!(resolved.ip().to_string(), ts_ip);
    assert_eq!(resolved.port(), 4433);
}

#[test]
fn collect_decoder_capabilities_from_probes_includes_hw_ffmpeg_and_gst_alongside_software() {
    use quickmote_cli::m6_mvp::{
        collect_decoder_capabilities_from_probes, probe_decoder_capabilities,
    };
    use quickmote_media::DecoderBackendKind;

    // Linux host with VA-API, NVDEC/CUDA, and GStreamer hardware decoders; Fake must be filtered out
    let linux_caps = collect_decoder_capabilities_from_probes(
        false,
        &[
            DecoderBackendKind::VaApi,
            DecoderBackendKind::Nvdec,
            DecoderBackendKind::Fake,
            DecoderBackendKind::VaApi,
        ],
        &[
            "gst-nvdec".to_string(),
            "gst-vaapi".to_string(),
            "gst-vulkan".to_string(),
            "gst-vaapi".to_string(),
        ],
    );
    assert_eq!(
        linux_caps,
        vec![
            "vaapi".to_string(),
            "nvdec".to_string(),
            "gst-nvdec".to_string(),
            "gst-vaapi".to_string(),
            "gst-vulkan".to_string(),
            "software-h264".to_string(),
        ]
    );

    // macOS host includes videotoolbox-inproc plus probed accelerators and software-h264
    let mac_caps =
        collect_decoder_capabilities_from_probes(true, &[DecoderBackendKind::VideoToolbox], &[]);
    assert_eq!(
        mac_caps,
        vec![
            "videotoolbox-inproc".to_string(),
            "videotoolbox".to_string(),
            "software-h264".to_string(),
        ]
    );

    // Host with no hardware decoders still retains software-h264 fallback
    let sw_only = collect_decoder_capabilities_from_probes(false, &[DecoderBackendKind::Fake], &[]);
    assert_eq!(sw_only, vec!["software-h264".to_string()]);

    // Live probe always includes software-h264 and never includes fake
    let live_caps = probe_decoder_capabilities();
    assert!(live_caps.iter().any(|c| c == "software-h264"));
    assert!(!live_caps.iter().any(|c| c == "fake"));
}
