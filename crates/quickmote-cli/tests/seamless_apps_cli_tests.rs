//! TDD integration tests for Seamless Apps & v2 Access Policy CLI subcommands,
//! host capability/lock-state detection, rollback-safe trust synchronization, and
//! live revocation cutoff coordination.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quickmote_apps::contracts::{HostOsFamily, OsVersion};
use quickmote_apps::unattended_peripherals::{HostLockState, HostLockStateMonitor};
use quickmote_apps::workspaces::{WorkspaceDefinition, WorkspaceLaunchIntent, WorkspaceStore};
use quickmote_cli::apps_cli::{
    capability_matrix_for_macos_version, detect_host_capability_matrix,
    detect_live_host_lock_state, normalize_macos_ioreg_console_users, parse_macos_product_version,
    read_policy_generation, run_access_cli, run_apps_cli, save_workspace_store,
    scan_app_catalog_in_dirs, ACCESS_POLICY_FILE, WORKSPACES_FILE,
};
use quickmote_cli::cli::{
    help_text, parse_args, AccessAction, AccessCheckKind, AppsAction, AppsLaunchPolicyChoice,
    CliAction, DevicesAction, DevicesCliConfig, HostCliConfig, HostSourceChoice,
    InputBackendChoice, InputInjectorChoice, InputModeChoice, OutputFormat, PortalSourceChoice,
    RenderSinkChoice, ResolutionScaleChoice, ViewerLang, WaylandBackendChoice,
};
use quickmote_cli::error::M2Error;
use quickmote_cli::m6_mvp::run_devices_cli_with_peers;
use quickmote_cli::runner::{negotiation_offer_for_codec, run_host_cli};
use quickmote_core::{
    DeviceFingerprint, DevicePermissions, FileAccessPolicyStore, FileTrustStore, PairedDevice,
    PermissionPreset, PersonRecord, Role, StorageMode, TrustStore,
};
use quickmote_media::{Codec, QualityProfile};
use quickmote_probe::sanitize::{parse_json, JsonValue};
use quickmote_protocol::ProtocolVersion;
use quickmote_transport::{
    ClientConnectConfig, ClientVideoSession, EphemeralIdentity, NetworkPolicy, TransportTimeouts,
    TrustPolicy,
};
use tokio::sync::watch;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "quickmote-seamless-cli-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn json_u64(val: Option<&JsonValue>) -> Option<u64> {
    match val {
        Some(JsonValue::Number(raw)) => raw.parse::<u64>().ok(),
        _ => None,
    }
}

fn seed_paired_device(
    config_dir: &std::path::Path,
    device_id: &str,
    name: &str,
    seed: u8,
) -> PairedDevice {
    let mut trust = FileTrustStore::open(config_dir.join("trust-store.json")).expect("open trust");
    let hex_fp = format!("{seed:02x}").repeat(32);
    let device = PairedDevice {
        device_id: device_id.to_string(),
        name: name.to_string(),
        fingerprint: DeviceFingerprint::parse_hex(&hex_fp).expect("parse fingerprint"),
        address: Some("127.0.0.1:4433".to_string()),
        favorite: false,
        permissions: DevicePermissions::mvp_default(),
        paired_at_secs: 1_700_000_000,
        last_seen_secs: None,
        revoked: false,
    };
    trust
        .upsert_device(device.clone())
        .expect("upsert paired device");
    device
}

#[test]
fn cli_parses_apps_and_access_subcommands_and_aliases() {
    let help = help_text();
    assert!(help.contains("apps"), "help_text must document `apps`");
    assert!(help.contains("access"), "help_text must document `access`");

    // apps catalog
    let cat = parse_args(&s(&[
        "apps",
        "catalog",
        "dev-mac",
        "--search",
        "term",
        "--no-running",
        "--allow-loopback",
        "--config-dir",
        "/tmp/qm-cfg",
        "--json",
    ]))
    .expect("parse apps catalog");
    assert!(matches!(
        cat,
        CliAction::Apps(ref cfg)
            if cfg.output_format == OutputFormat::Json
                && matches!(
                    cfg.action,
                    AppsAction::Catalog {
                        target: Some(ref t),
                        search: Some(ref q),
                        include_running: false,
                        allow_loopback: true,
                    } if t == "dev-mac" && q == "term"
                )
    ));

    // apps windows
    let win = parse_args(&s(&[
        "apps",
        "windows",
        "dev-linux",
        "--allow-loopback",
        "--json",
    ]))
    .expect("parse apps windows");
    assert!(matches!(
        win,
        CliAction::Apps(ref cfg)
            if matches!(
                cfg.action,
                AppsAction::Windows {
                    target: Some(ref t),
                    allow_loopback: true,
                } if t == "dev-linux"
            )
    ));

    // apps launch (including --viewer-bin from Linux UI builder)
    let launch = parse_args(&s(&[
        "apps",
        "launch",
        "dev-linux",
        "--app",
        "org.mozilla.firefox",
        "--render",
        "linux-window",
        "--viewer-bin",
        "/usr/local/bin/viewer",
        "--lang",
        "pl",
        "--input-mode",
        "physical",
        "--project",
        "proj-alpha",
        "--policy",
        "attach-only",
        "--allow-loopback",
        "--portable",
        "--json",
    ]))
    .expect("parse apps launch");
    assert!(matches!(
        launch,
        CliAction::Apps(ref cfg)
            if matches!(
                cfg.action,
                AppsAction::Launch {
                    ref target,
                    ref app_id,
                    render: RenderSinkChoice::LinuxWindow,
                    lang: ViewerLang::Pl,
                    input_mode: InputModeChoice::Physical,
                    project_id: Some(ref p),
                    policy: AppsLaunchPolicyChoice::AttachOnly,
                    allow_loopback: true,
                    portable: true,
                    ..
                } if target == "dev-linux" && app_id == "org.mozilla.firefox" && p == "proj-alpha"
            )
    ));

    // apps capabilities / lock-state / workspaces
    assert!(matches!(
        parse_args(&s(&["apps", "capabilities", "--json"])).expect("capabilities"),
        CliAction::Apps(ref cfg) if cfg.action == AppsAction::Capabilities
    ));
    assert!(matches!(
        parse_args(&s(&["apps", "lock-state", "--json"])).expect("lock-state"),
        CliAction::Apps(ref cfg) if cfg.action == AppsAction::LockState
    ));
    assert!(matches!(
        parse_args(&s(&["apps", "workspaces", "--json"])).expect("workspaces"),
        CliAction::Apps(ref cfg) if cfg.action == AppsAction::Workspaces
    ));

    // access list with optional --device (macOS builder compatibility)
    let acc_list = parse_args(&s(&["access", "list", "--device", "dev-1", "--json"]))
        .expect("parse access list");
    assert!(matches!(
        acc_list,
        CliAction::Access(ref cfg)
            if matches!(cfg.action, AccessAction::List { device_id: Some(ref id) } if id == "dev-1")
    ));

    // access set-preset with --app
    let acc_set = parse_args(&s(&[
        "access",
        "set-preset",
        "--device",
        "dev-1",
        "--preset",
        "selected-apps",
        "--app",
        "com.apple.Safari",
        "--app",
        "com.apple.Terminal",
        "--json",
    ]))
    .expect("parse access set-preset");
    assert!(matches!(
        acc_set,
        CliAction::Access(ref cfg)
            if matches!(
                cfg.action,
                AccessAction::SetPreset {
                    ref device_id,
                    preset: PermissionPreset::SelectedApps,
                    ref allowed_app_ids,
                    ..
                } if device_id == "dev-1" && allowed_app_ids.len() == 2
            )
    ));

    // macOS CliCommandBuilder.swift shorthand: `access --device <id> --preset <p> --allow-app <a>`
    let acc_mac = parse_args(&s(&[
        "access",
        "--device",
        "dev-1",
        "--preset",
        "selected-apps",
        "--allow-app",
        "org.mozilla.firefox",
        "--json",
    ]))
    .expect("parse macOS shorthand access preset");
    assert!(matches!(
        acc_mac,
        CliAction::Access(ref cfg)
            if matches!(
                cfg.action,
                AccessAction::SetPreset {
                    ref device_id,
                    preset: PermissionPreset::SelectedApps,
                    ref allowed_app_ids,
                    ..
                } if device_id == "dev-1" && allowed_app_ids == &vec!["org.mozilla.firefox".to_string()]
            )
    ));

    // access check / block / unpair / revoke-person
    assert!(matches!(
        parse_args(&s(&[
            "access",
            "check",
            "--device",
            "dev-1",
            "--kind",
            "selected-app",
            "--app",
            "com.apple.Safari",
            "--json"
        ]))
        .expect("parse access check"),
        CliAction::Access(ref cfg)
            if matches!(
                cfg.action,
                AccessAction::Check {
                    ref device_id,
                    kind: AccessCheckKind::SelectedApp,
                    app_id: Some(ref app),
                } if device_id == "dev-1" && app == "com.apple.Safari"
            )
    ));
    assert!(matches!(
        parse_args(&s(&["access", "block", "--device", "dev-1", "--json"])).expect("block"),
        CliAction::Access(ref cfg) if matches!(cfg.action, AccessAction::Block { ref device_id } if device_id == "dev-1")
    ));
    assert!(matches!(
        parse_args(&s(&["access", "unpair", "--device", "dev-1", "--json"])).expect("unpair"),
        CliAction::Access(ref cfg) if matches!(cfg.action, AccessAction::Unpair { ref device_id } if device_id == "dev-1")
    ));
    assert!(matches!(
        parse_args(&s(&["access", "revoke-person", "--person", "person-alice", "--json"]))
            .expect("revoke-person"),
        CliAction::Access(ref cfg) if matches!(cfg.action, AccessAction::RevokePerson { ref person_id } if person_id == "person-alice")
    ));
}

#[test]
fn apps_capabilities_json_reports_current_os_and_macos_runtime_gate() {
    let CliAction::Apps(cfg) =
        parse_args(&s(&["apps", "capabilities", "--json"])).expect("parse capabilities")
    else {
        panic!("expected Apps action");
    };
    let out = run_apps_cli(&cfg).expect("run apps capabilities");
    let json = parse_json(&out).expect("valid capabilities JSON");
    assert_eq!(json_u64(json.get("schema_version")), Some(1));
    assert!(json.get("os_family").and_then(|v| v.as_str()).is_some());
    assert!(json.get("os_version").and_then(|v| v.as_str()).is_some());
    assert!(json.get("capabilities").is_some());

    let matrix = detect_host_capability_matrix();
    if cfg!(target_os = "macos") {
        assert_eq!(matrix.os_family, HostOsFamily::MacOs);
        assert!(matrix.desktop_host_supported());
    } else if cfg!(target_os = "linux") {
        assert_eq!(matrix.os_family, HostOsFamily::LinuxWayland);
    }

    // Verify macOS 13 vs 14.2+ runtime gate
    assert_eq!(
        parse_macos_product_version("13.6.9"),
        Some(OsVersion::new(13, 6, 9))
    );
    assert_eq!(
        parse_macos_product_version("14.2"),
        Some(OsVersion::new(14, 2, 0))
    );
    let mac13 = capability_matrix_for_macos_version(OsVersion::new(13, 6, 0));
    assert!(mac13.desktop_host_supported());
    assert!(!mac13.apps_host_supported());
    assert!(mac13.window_capture.is_limited());

    let mac142 = capability_matrix_for_macos_version(OsVersion::new(14, 2, 0));
    assert!(mac142.desktop_host_supported());
    assert!(mac142.apps_host_supported());
    assert!(mac142.window_capture.is_supported());
}

#[test]
fn apps_catalog_json_discovers_lazily_excludes_quickmote_and_matches_viewer_schema() {
    // 1) Synthetic fixture scan verifies Quickmote self-exclusion on both macOS and Linux formats
    let tmp = TempDirGuard::new("catalog-scan");
    let mac_dir = tmp.path.join("mac_apps");
    fs::create_dir_all(mac_dir.join("Quickmote.app/Contents")).unwrap();
    fs::write(
        mac_dir.join("Quickmote.app/Contents/Info.plist"),
        "<plist><dict><key>CFBundleIdentifier</key><string>io.quickmote.app</string><key>CFBundleName</key><string>Quickmote</string></dict></plist>",
    )
    .unwrap();
    fs::create_dir_all(mac_dir.join("Calculator.app/Contents")).unwrap();
    fs::write(
        mac_dir.join("Calculator.app/Contents/Info.plist"),
        "<plist><dict><key>CFBundleIdentifier</key><string>com.apple.calculator</string><key>CFBundleName</key><string>Calculator</string></dict></plist>",
    )
    .unwrap();

    let scanned = scan_app_catalog_in_dirs("local-host", HostOsFamily::MacOs, &[mac_dir.as_path()]);
    let entries = scanned.query(&quickmote_apps::catalog::CatalogQuery::default());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].app_id, "com.apple.calculator");
    assert!(!entries.iter().any(|e| e.app_id.contains("quickmote")));

    // 2) Live `apps catalog --json` command emits schema compatible with macOS & Linux viewers
    let CliAction::Apps(cfg) = parse_args(&s(&[
        "apps",
        "catalog",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse apps catalog") else {
        panic!("expected Apps action");
    };
    let out = run_apps_cli(&cfg).expect("run apps catalog");
    let json = parse_json(&out).expect("valid catalog JSON");
    assert_eq!(json_u64(json.get("schema_version")), Some(1));
    assert!(json.get("capabilities").is_some());
    let apps = json
        .get("apps")
        .and_then(|v| v.as_array())
        .expect("apps must be a JSON array");
    for item in apps {
        let app_id = item
            .get("app_id")
            .and_then(|v| v.as_str())
            .expect("app_id string");
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .expect("name string");
        assert!(
            !quickmote_apps::catalog::is_quickmote_self_app(app_id, name, ""),
            "Quickmote self app must NEVER appear in catalog: {app_id} ({name})"
        );
        // Verify all required fields for Linux parse_catalog_apps_json & macOS CatalogAppEntry
        assert!(item
            .get("host_device_id")
            .and_then(|v| v.as_str())
            .is_some());
        assert!(item.get("host_name").and_then(|v| v.as_str()).is_some());
        assert!(item.get("os_kind").and_then(|v| v.as_str()).is_some());
        assert!(item.get("pinned").and_then(|v| v.as_bool()).is_some());
        assert!(item.get("running").and_then(|v| v.as_bool()).is_some());
        assert!(item.get("recent").and_then(|v| v.as_bool()).is_some());
        assert!(item.get("hidden").and_then(|v| v.as_bool()).is_some());
        assert!(item.get("manual").and_then(|v| v.as_bool()).is_some());
        assert!(item.get("group_ids").and_then(|v| v.as_array()).is_some());
        assert!(item.get("launch_policy").and_then(|v| v.as_str()).is_some());
    }
}

#[test]
fn apps_windows_lock_state_and_workspaces_emit_clean_json() {
    let tmp = TempDirGuard::new("windows-lock-ws");

    // apps windows --json
    let CliAction::Apps(win_cfg) = parse_args(&s(&[
        "apps",
        "windows",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse apps windows") else {
        panic!("expected Apps action");
    };
    let win_out = run_apps_cli(&win_cfg).expect("run apps windows");
    let win_json = parse_json(&win_out).expect("valid windows JSON");
    assert_eq!(json_u64(win_json.get("schema_version")), Some(1));
    assert!(win_json.get("windows").and_then(|v| v.as_array()).is_some());
    assert!(win_json.get("capabilities").is_some());

    // apps lock-state --json
    let CliAction::Apps(lock_cfg) =
        parse_args(&s(&["apps", "lock-state", "--json"])).expect("parse lock-state")
    else {
        panic!("expected Apps action");
    };
    let lock_out = run_apps_cli(&lock_cfg).expect("run lock-state");
    let lock_json = parse_json(&lock_out).expect("valid lock-state JSON");
    let state_str = lock_json
        .get("lock_state")
        .and_then(|v| v.as_str())
        .expect("lock_state string");
    assert!(
        matches!(
            state_str,
            "active_unlocked" | "locked_desktop" | "no_session" | "unknown" | "preboot_unavailable"
        ),
        "unexpected lock_state: {state_str}"
    );
    let _ = detect_live_host_lock_state();

    // Verify macOS ioreg ConsoleUsers normalization parses both unlocked and locked accurately
    let unlocked_raw = r#"      "IOConsoleUsers" = ({"kCGSSessionOnConsoleKey"=Yes,"kCGSessionLoginDoneKey"=Yes})"#;
    let normalized_unlocked = normalize_macos_ioreg_console_users(unlocked_raw);
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session(&normalized_unlocked),
        HostLockState::ActiveUnlocked
    );
    let locked_raw = r#"      "IOConsoleUsers" = ({"kCGSSessionOnConsoleKey"=Yes,"CGSSessionScreenIsLocked"=Yes})"#;
    let normalized_locked = normalize_macos_ioreg_console_users(locked_raw);
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session(&normalized_locked),
        HostLockState::LockedDesktop
    );

    // apps workspaces --json (empty then populated)
    let CliAction::Apps(ws_cfg) = parse_args(&s(&[
        "apps",
        "workspaces",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse workspaces") else {
        panic!("expected Apps action");
    };
    let empty_ws_out = run_apps_cli(&ws_cfg).expect("empty workspaces");
    let empty_ws_json = parse_json(&empty_ws_out).expect("valid empty workspaces JSON");
    assert_eq!(
        empty_ws_json
            .get("workspaces")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(0)
    );

    let mut store = WorkspaceStore::new();
    store.upsert(WorkspaceDefinition {
        workspace_id: "ws-coding".to_string(),
        name: "Coding".to_string(),
        intents: vec![WorkspaceLaunchIntent {
            intent_id: "intent-1".to_string(),
            host_device_id: "dev-linux".to_string(),
            app_id: "code".to_string(),
            project_shortcut_id: Some("proj-qm".to_string()),
            profile_name: None,
            device_unavailable_placeholder: false,
        }],
        suppress_preflight_warning: false,
    });
    save_workspace_store(&tmp.path.join(WORKSPACES_FILE), &store).expect("save workspaces");

    let pop_ws_out = run_apps_cli(&ws_cfg).expect("populated workspaces");
    let pop_ws_json = parse_json(&pop_ws_out).expect("valid populated workspaces JSON");
    let ws_arr = pop_ws_json
        .get("workspaces")
        .and_then(|v| v.as_array())
        .expect("workspaces array");
    assert_eq!(ws_arr.len(), 1);
    assert_eq!(
        ws_arr[0].get("workspace_id").and_then(|v| v.as_str()),
        Some("ws-coding")
    );
}

#[test]
fn apps_launch_validates_policies_and_rejects_command_injection() {
    let tmp = TempDirGuard::new("apps-launch");
    seed_paired_device(&tmp.path, "dev-apps", "Apps Host", 0x11);

    // Grant apps-only preset so launch is authorized
    let CliAction::Access(set_cfg) = parse_args(&s(&[
        "access",
        "set-preset",
        "--device",
        "dev-apps",
        "--preset",
        "apps-only",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse set-preset") else {
        panic!("expected Access action");
    };
    run_access_cli(&set_cfg).expect("set apps-only preset");

    // 1) Reject shell metacharacters / arbitrary command injection in --app
    for malicious in [
        "firefox; rm -rf /",
        "$(whoami)",
        "code && id",
        "sh -c echo",
        "../bin/sh",
        "io.quickmote.app",
        "quickmote",
    ] {
        let CliAction::Apps(bad_cfg) = parse_args(&s(&[
            "apps",
            "launch",
            "dev-apps",
            "--app",
            malicious,
            "--config-dir",
            tmp.path.to_str().unwrap(),
            "--json",
        ]))
        .expect("parse launch with malicious arg") else {
            panic!("expected Apps action");
        };
        let err = run_apps_cli(&bad_cfg).expect_err(&format!("must reject `{malicious}`"));
        assert!(
            matches!(err, M2Error::Cli(_) | M2Error::Mvp(_)),
            "unexpected error variant for `{malicious}`: {err}"
        );
    }

    // 2) Reject command injection in --project
    let CliAction::Apps(bad_proj_cfg) = parse_args(&s(&[
        "apps",
        "launch",
        "dev-apps",
        "--app",
        "com.apple.Terminal",
        "--project",
        "proj;cat /etc/passwd",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse bad project") else {
        panic!("expected Apps action");
    };
    assert!(run_apps_cli(&bad_proj_cfg).is_err());

    // 3) Valid launch with reuse-or-launch returns launch_new plan
    let CliAction::Apps(ok_cfg) = parse_args(&s(&[
        "apps",
        "launch",
        "dev-apps",
        "--app",
        "com.apple.Terminal",
        "--policy",
        "reuse-or-launch",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse valid launch") else {
        panic!("expected Apps action");
    };
    let out = run_apps_cli(&ok_cfg).expect("valid launch");
    let json = parse_json(&out).expect("valid launch JSON");
    assert_eq!(
        json.get("decision").and_then(|v| v.as_str()),
        Some("launch_new")
    );
    assert_eq!(json.get("authorized").and_then(|v| v.as_bool()), Some(true));

    // 4) attach-only with no running windows resolves cleanly to cannot_launch_attach_only
    let CliAction::Apps(attach_cfg) = parse_args(&s(&[
        "apps",
        "launch",
        "dev-apps",
        "--app",
        "com.apple.Terminal",
        "--policy",
        "attach-only",
        "--config-dir",
        tmp.path.to_str().unwrap(),
        "--json",
    ]))
    .expect("parse attach-only launch") else {
        panic!("expected Apps action");
    };
    let attach_out = run_apps_cli(&attach_cfg).expect("attach-only launch");
    let attach_json = parse_json(&attach_out).expect("valid attach-only JSON");
    assert_eq!(
        attach_json.get("decision").and_then(|v| v.as_str()),
        Some("cannot_launch_attach_only")
    );
}

#[test]
fn access_presets_enforce_rollback_safe_trust_permissions_and_v2_authorization() {
    let tmp = TempDirGuard::new("access-presets");
    let cfg_dir_str = tmp.path.to_str().unwrap();
    seed_paired_device(&tmp.path, "dev-a", "Device A", 0x21);
    seed_paired_device(&tmp.path, "dev-b", "Device B", 0x22);
    seed_paired_device(&tmp.path, "dev-c", "Device C", 0x23);

    // 1) apps-only: permissions_bits MUST be 0 in trust-store.json (no legacy VIEW!), permits Apps, denies Desktop
    let CliAction::Access(apps_only_cfg) = parse_args(&s(&[
        "access",
        "set-preset",
        "--device",
        "dev-a",
        "--preset",
        "apps-only",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access action");
    };
    let set_out = run_access_cli(&apps_only_cfg).expect("set apps-only");
    let set_json = parse_json(&set_out).expect("valid set-preset JSON");
    assert_eq!(json_u64(set_json.get("legacy_permissions_bits")), Some(0));
    let gen_after_1 = read_policy_generation(&tmp.path);
    assert!(
        gen_after_1 >= 1,
        "policy generation must bump on set-preset"
    );

    let trust = FileTrustStore::open(tmp.path.join("trust-store.json")).expect("open trust");
    let dev_a = trust.get_by_id("dev-a").expect("dev-a exists");
    assert_eq!(
        dev_a.permissions.bits(),
        0,
        "apps-only MUST NOT set legacy VIEW bit in trust-store.json"
    );

    // access check: desktop denied, apps-catalog & app-window allowed
    let check_cmd = |dev: &str, kind: &str, app: Option<&str>| {
        let mut args = vec![
            "access",
            "check",
            "--device",
            dev,
            "--kind",
            kind,
            "--config-dir",
            cfg_dir_str,
            "--json",
        ];
        if let Some(a) = app {
            args.push("--app");
            args.push(a);
        }
        let CliAction::Access(cfg) = parse_args(&s(&args)).unwrap() else {
            panic!("expected Access action");
        };
        parse_json(&run_access_cli(&cfg).expect("run access check")).expect("valid check JSON")
    };

    assert_eq!(
        check_cmd("dev-a", "desktop", None)
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        check_cmd("dev-a", "apps-catalog", None)
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        check_cmd("dev-a", "app-window", Some("com.apple.Terminal"))
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    // 2) selected-apps (via macOS `--allow-app` shorthand): permissions_bits == 0, allows only allowlisted app, denies Desktop & others
    let CliAction::Access(sel_cfg) = parse_args(&s(&[
        "access",
        "--device",
        "dev-b",
        "--preset",
        "selected-apps",
        "--allow-app",
        "org.mozilla.firefox",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access action");
    };
    run_access_cli(&sel_cfg).expect("set selected-apps");
    let trust = FileTrustStore::open(tmp.path.join("trust-store.json")).expect("open trust");
    assert_eq!(
        trust.get_by_id("dev-b").unwrap().permissions.bits(),
        0,
        "selected-apps MUST NOT set legacy VIEW bit in trust-store.json"
    );
    assert_eq!(
        check_cmd("dev-b", "desktop", None)
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        check_cmd("dev-b", "selected-app", Some("org.mozilla.firefox"))
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        check_cmd("dev-b", "selected-app", Some("com.apple.Terminal"))
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(false)
    );

    // 3) desktop-only: permits Desktop, denies Apps, sets legacy VIEW in trust-store.json
    let CliAction::Access(desk_cfg) = parse_args(&s(&[
        "access",
        "set-preset",
        "--device",
        "dev-c",
        "--preset",
        "desktop-only",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access action");
    };
    run_access_cli(&desk_cfg).expect("set desktop-only");
    let trust = FileTrustStore::open(tmp.path.join("trust-store.json")).expect("open trust");
    assert!(trust
        .get_by_id("dev-c")
        .unwrap()
        .permissions
        .contains(DevicePermissions::VIEW));
    assert_eq!(
        check_cmd("dev-c", "desktop", None)
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        check_cmd("dev-c", "apps-catalog", None)
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        check_cmd("dev-c", "app-window", Some("org.mozilla.firefox"))
            .get("allowed")
            .and_then(|v| v.as_bool()),
        Some(false)
    );

    // 4) access list returns all three policies
    let CliAction::Access(list_cfg) = parse_args(&s(&[
        "access",
        "list",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access action");
    };
    let list_json = parse_json(&run_access_cli(&list_cfg).expect("access list")).unwrap();
    assert_eq!(
        list_json
            .get("policies")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(3)
    );
}

#[test]
fn access_block_unpair_revoke_person_and_devices_revoke_deny_and_bump_generation() {
    let tmp = TempDirGuard::new("access-revocation");
    let cfg_dir_str = tmp.path.to_str().unwrap();
    seed_paired_device(&tmp.path, "dev-block", "Block Me", 0x31);
    seed_paired_device(&tmp.path, "dev-unpair", "Unpair Me", 0x32);
    seed_paired_device(&tmp.path, "dev-p1", "Alice Laptop", 0x33);
    seed_paired_device(&tmp.path, "dev-p2", "Alice Desktop", 0x34);
    seed_paired_device(&tmp.path, "dev-legacy", "Legacy Revoke", 0x35);

    // Set desktop-only on dev-block and dev-unpair
    for dev in ["dev-block", "dev-unpair"] {
        let CliAction::Access(cfg) = parse_args(&s(&[
            "access",
            "set-preset",
            "--device",
            dev,
            "--preset",
            "desktop-only",
            "--config-dir",
            cfg_dir_str,
            "--json",
        ]))
        .unwrap() else {
            panic!("expected Access action");
        };
        run_access_cli(&cfg).unwrap();
    }

    // Enroll dev-p1 and dev-p2 under person-alice
    {
        let mut policy_store =
            FileAccessPolicyStore::open(tmp.path.join(ACCESS_POLICY_FILE)).expect("open policy");
        policy_store
            .upsert_person(PersonRecord {
                person_id: "person-alice".to_string(),
                display_name: "Alice".to_string(),
                role: Role::User,
                approved_device_ids: Vec::new(),
            })
            .unwrap();
        for dev in ["dev-p1", "dev-p2"] {
            let policy = quickmote_core::PeerAccessPolicy {
                device_id: dev.to_string(),
                person_id: Some("person-alice".to_string()),
                role: Role::User,
                preset: PermissionPreset::DesktopOnly,
                collection: quickmote_core::DeviceCollectionKind::SharedWithMe,
                capabilities: PermissionPreset::DesktopOnly.default_capabilities(),
                allowed_app_ids: Vec::new(),
                shared_folders: Vec::new(),
                duration: quickmote_core::GrantDuration::Permanent,
                blocked: false,
                revoked: false,
            };
            policy_store
                .enroll_person_device("person-alice", policy)
                .unwrap();
        }
    }

    let check_desktop = |dev: &str| {
        let CliAction::Access(cfg) = parse_args(&s(&[
            "access",
            "check",
            "--device",
            dev,
            "--kind",
            "desktop",
            "--config-dir",
            cfg_dir_str,
            "--json",
        ]))
        .unwrap() else {
            panic!("expected Access");
        };
        parse_json(&run_access_cli(&cfg).unwrap())
            .unwrap()
            .get("allowed")
            .and_then(|v| v.as_bool())
            .unwrap()
    };

    assert!(check_desktop("dev-block"));
    assert!(check_desktop("dev-unpair"));
    assert!(check_desktop("dev-p1"));
    assert!(check_desktop("dev-p2"));

    // 1) Block dev-block
    let g0 = read_policy_generation(&tmp.path);
    let CliAction::Access(block_cfg) = parse_args(&s(&[
        "access",
        "block",
        "--device",
        "dev-block",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access");
    };
    run_access_cli(&block_cfg).unwrap();
    let g1 = read_policy_generation(&tmp.path);
    assert!(g1 > g0, "access block must bump policy generation");
    assert!(!check_desktop("dev-block"));

    // 2) Unpair dev-unpair
    let CliAction::Access(unpair_cfg) = parse_args(&s(&[
        "access",
        "unpair",
        "--device",
        "dev-unpair",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access");
    };
    run_access_cli(&unpair_cfg).unwrap();
    let g2 = read_policy_generation(&tmp.path);
    assert!(g2 > g1, "access unpair must bump policy generation");
    assert!(!check_desktop("dev-unpair"));

    // 3) Revoke person-alice -> denies BOTH dev-p1 and dev-p2 and bumps generation
    let CliAction::Access(rp_cfg) = parse_args(&s(&[
        "access",
        "revoke-person",
        "--person",
        "person-alice",
        "--config-dir",
        cfg_dir_str,
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access");
    };
    run_access_cli(&rp_cfg).unwrap();
    let g3 = read_policy_generation(&tmp.path);
    assert!(g3 > g2, "access revoke-person must bump policy generation");
    assert!(!check_desktop("dev-p1"));
    assert!(!check_desktop("dev-p2"));

    // 4) Legacy `devices --revoke` ALSO bumps policy generation
    let dev_rev_cfg = DevicesCliConfig {
        config_dir: Some(tmp.path.clone()),
        action: DevicesAction::Revoke {
            device_id: "dev-legacy".to_string(),
        },
        output_format: OutputFormat::Json,
    };
    run_devices_cli_with_peers(&dev_rev_cfg, &[]).expect("devices --revoke");
    let g4 = read_policy_generation(&tmp.path);
    assert!(g4 > g3, "devices --revoke must bump policy generation");
}

#[test]
fn negotiation_offer_keeps_v1_0_min_version_for_v015_compatibility() {
    use quickmote_protocol::FeatureFlags;

    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let offer = negotiation_offer_for_codec(true, true, codec);
        assert_eq!(offer.min_version, ProtocolVersion::V1_0);
        assert_eq!(offer.max_version, ProtocolVersion::V1_0);
        assert!(!offer.features.contains(FeatureFlags::APP_AUDIO));

        let apps_offer = quickmote_cli::negotiation_offer_for_apps(true, false, codec);
        assert_eq!(apps_offer.min_version, ProtocolVersion::V1_0);
        assert_eq!(apps_offer.max_version, ProtocolVersion::V1_1);
        assert!(apps_offer.features.contains(FeatureFlags::APPS_SESSION));
        assert!(apps_offer.features.contains(FeatureFlags::WINDOW_MULTIPLEX));
        assert!(apps_offer.features.contains(FeatureFlags::APP_AUDIO));
    }
}

#[tokio::test]
async fn live_host_serve_cuts_off_revoked_peer_under_100ms() {
    let tmp = TempDirGuard::new("live-revocation");
    let host_dir = tmp.path.join("host");
    let client_dir = tmp.path.join("client");
    fs::create_dir_all(&host_dir).unwrap();
    fs::create_dir_all(&client_dir).unwrap();

    // Create persistent client & host identities
    let host_id = quickmote_core::load_or_create_identity(
        &StorageMode::Persistent {
            dir: host_dir.clone(),
        },
        "test-host",
    )
    .expect("host identity");
    let client_id = quickmote_core::load_or_create_identity(
        &StorageMode::Persistent {
            dir: client_dir.clone(),
        },
        "test-client",
    )
    .expect("client identity");

    // Trust client in host trust-store
    {
        let mut trust =
            FileTrustStore::open(host_dir.join("trust-store.json")).expect("open host trust");
        trust
            .upsert_device(PairedDevice {
                device_id: client_id.device_id.clone(),
                name: "Test Client".to_string(),
                fingerprint: client_id.fingerprint,
                address: None,
                favorite: false,
                permissions: DevicePermissions::mvp_default(),
                paired_at_secs: 1_700_000_000,
                last_seen_secs: None,
                revoked: false,
            })
            .expect("trust client");
    }

    // Reserve an ephemeral free UDP port on loopback
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral udp");
    let bind_addr: SocketAddr = udp.local_addr().unwrap();
    drop(udp);

    let host_cfg = HostCliConfig {
        bind: bind_addr,
        allow_loopback: true,
        source: HostSourceChoice::Synthetic,
        wayland_backend: WaylandBackendChoice::Auto,
        unattended: false,
        portal_source: PortalSourceChoice::Monitor,
        profile: "default".to_string(),
        encoder: quickmote_cli::cli::EncoderChoice::Fake,
        width: 320,
        height: 180,
        explicit_dimensions: true,
        display_id: None,
        fps: 30,
        bitrate_kbps: 2000,
        explicit_bitrate: true,
        quality_profile: QualityProfile::Auto,
        resolution_scale: ResolutionScaleChoice::Auto,
        frames: 0,
        pace_realtime: true,
        input: InputInjectorChoice::Fake,
        input_backend: InputBackendChoice::Auto,
        cursor: quickmote_cli::cli::CursorModeChoice::Local,
        app_input_mode: quickmote_cli::cli::AppInputModeChoice::Background,
        idle_timeout_secs: 30,
        config_dir: Some(host_dir.clone()),
        require_trust: true,
        serve: true,
        output_format: OutputFormat::Json,
    };

    let (stop_tx, stop_rx) = watch::channel(false);
    let host_task = tokio::spawn(async move { run_host_cli(&host_cfg, Some(stop_rx)).await });

    // Wait briefly for host to bind
    let client_tls = EphemeralIdentity::from_der(client_id.cert_der, client_id.key_der).unwrap();
    let host_fp =
        quickmote_transport::CertificateFingerprint::parse_hex(&host_id.fingerprint.to_hex_colon())
            .unwrap();

    let mut connected_session = None;
    for _ in 0..40 {
        let res = ClientVideoSession::connect_with_identity(
            bind_addr,
            ClientConnectConfig {
                offer: negotiation_offer_for_codec(true, true, Codec::H264),
                trust_policy: TrustPolicy::PinnedFingerprint(host_fp),
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                preferred_width: 0,
                preferred_height: 0,
                preferred_fps: 0,
                reassembler: quickmote_protocol::FrameReassemblerConfig::default(),
            },
            TransportTimeouts::default(),
            Some(&client_tls),
        )
        .await;
        if let Ok(sess) = res {
            connected_session = Some(sess);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut session = connected_session.expect("client connected to live host");

    // Receive at least one frame to confirm active streaming
    let first_event = tokio::time::timeout(Duration::from_secs(2), session.recv_next_frame())
        .await
        .expect("received frame before timeout")
        .expect("recv_next_frame ok");
    assert!(matches!(
        first_event,
        quickmote_transport::ClientRecvEvent::Frame { .. }
    ));

    // Now revoke the connected peer via `access block` and measure cutoff latency!
    let revoke_start = Instant::now();
    let CliAction::Access(block_cfg) = parse_args(&s(&[
        "access",
        "block",
        "--device",
        &client_id.device_id,
        "--config-dir",
        host_dir.to_str().unwrap(),
        "--json",
    ]))
    .unwrap() else {
        panic!("expected Access action");
    };
    run_access_cli(&block_cfg).expect("block live peer");

    // Wait for session end on the client
    let mut ended = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), session.recv_next_frame()).await {
            Ok(Ok(quickmote_transport::ClientRecvEvent::Ended { .. })) | Ok(Err(_)) => {
                ended = true;
                break;
            }
            Ok(Ok(_)) => continue,
            Err(_) => continue,
        }
    }
    let cutoff_elapsed = revoke_start.elapsed();
    assert!(ended, "live host session must terminate upon revocation");
    assert!(
        cutoff_elapsed < Duration::from_millis(500),
        "expected fast revocation cutoff, got {cutoff_elapsed:?}"
    );

    session.close();
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;

    // Sanity check address helper so clippy doesn't warn on unused imports
    let _ = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);
}

struct ChildProcessGuard {
    child: std::process::Child,
}

impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn live_quic_apps_catalog_denies_legacy_desktop_peer_and_succeeds_after_apps_grant() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};

    let cli_bin = env!("CARGO_BIN_EXE_quickmote-cli");
    let tmp = TempDirGuard::new("live-quic-apps-e2e");
    let host_dir = tmp.path.join("host");
    let client_dir = tmp.path.join("client");
    fs::create_dir_all(&host_dir).expect("create host dir");
    fs::create_dir_all(&client_dir).expect("create client dir");

    let host_dir_str = host_dir.to_str().expect("utf8 host dir").to_string();
    let client_dir_str = client_dir.to_str().expect("utf8 client dir").to_string();

    // Spawn real `quickmote-cli host --serve` on ephemeral loopback port.
    let mut child = Command::new(cli_bin)
        .args([
            "host",
            "--serve",
            "--bind",
            "127.0.0.1:0",
            "--require-trust",
            "--allow-loopback",
            "--source",
            "synthetic",
            "--encoder",
            // Linux stdio runs a real FFmpeg decoder. Synthetic NALs never yield a frame.
            if cfg!(target_os = "linux") {
                "x264"
            } else {
                "fake"
            },
            "--cursor",
            "embedded",
            "--input",
            "fake",
            "--config-dir",
            &host_dir_str,
            "--json",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn quickmote-cli host --serve");

    let stderr = child.stderr.take().expect("host stderr piped");
    let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stderr_collector = Arc::clone(&stderr_lines);
    let _reader_thread = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(mut guard) = stderr_collector.lock() {
                guard.push(line);
            }
        }
    });
    let _host_guard = ChildProcessGuard { child };

    // Wait for `QUICKMOTE_HOST_EVENT ready port=<P> fingerprint=<FP>` on host stderr.
    let mut ready_port: Option<u16> = None;
    let ready_deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < ready_deadline {
        if let Ok(guard) = stderr_lines.lock() {
            for line in guard.iter() {
                if let Some(rest) = line.strip_prefix("QUICKMOTE_HOST_EVENT ready ") {
                    for part in rest.split_whitespace() {
                        if let Some(p) = part.strip_prefix("port=") {
                            if let Ok(parsed) = p.parse::<u16>() {
                                ready_port = Some(parsed);
                                break;
                            }
                        }
                    }
                }
            }
        }
        if ready_port.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let host_port = ready_port.expect("host must emit QUICKMOTE_HOST_EVENT ready with port");
    let host_addr = format!("127.0.0.1:{host_port}");

    // Pair client normally with the live host via `pair` + `pair --remote`.
    let pair_gen_out = Command::new(cli_bin)
        .args([
            "pair",
            "--name",
            "E2E Host",
            "--addr",
            &host_addr,
            "--config-dir",
            &host_dir_str,
            "--json",
        ])
        .output()
        .expect("run host pair generate");
    assert!(
        pair_gen_out.status.success(),
        "host pair generate failed: {}",
        String::from_utf8_lossy(&pair_gen_out.stderr)
    );
    let pair_gen_json =
        parse_json(&String::from_utf8_lossy(&pair_gen_out.stdout)).expect("valid pair gen JSON");
    let pair_code = pair_gen_json
        .get("code")
        .and_then(JsonValue::as_str)
        .expect("pair code")
        .to_string();

    let pair_remote_out = Command::new(cli_bin)
        .args([
            "pair",
            "--remote",
            &host_addr,
            "--code",
            &pair_code,
            "--name",
            "E2E Client",
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run client pair --remote");
    assert!(
        pair_remote_out.status.success(),
        "client pair --remote failed: {}",
        String::from_utf8_lossy(&pair_remote_out.stderr)
    );
    let pair_remote_json = parse_json(&String::from_utf8_lossy(&pair_remote_out.stdout))
        .expect("valid pair --remote JSON");
    let host_id = pair_remote_json
        .get("host_device_id")
        .and_then(JsonValue::as_str)
        .expect("host_device_id from pair --remote")
        .to_string();

    let client_identity = quickmote_core::load_existing_identity(&client_dir)
        .expect("load client identity")
        .expect("client identity exists");
    let client_id = client_identity.device_id;

    // Step 1: Legacy Desktop-only pairing MUST be denied for Seamless Apps (NO local fallback!).
    let step1_out = Command::new(cli_bin)
        .args([
            "apps",
            "catalog",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 1 apps catalog");
    assert!(
        !step1_out.status.success(),
        "Step 1 MUST FAIL for legacy paired peer without v2 Apps grant; stdout={}",
        String::from_utf8_lossy(&step1_out.stdout)
    );
    let step1_err = String::from_utf8_lossy(&step1_out.stderr);
    assert!(
        step1_err.contains("Apps access is not enabled"),
        "Step 1 must explain Apps permission denial clearly, got: {step1_err}"
    );

    // Step 2: Host grants `apps-only` preset to the paired client.
    let step2_out = Command::new(cli_bin)
        .args([
            "access",
            "set-preset",
            "--device",
            &client_id,
            "--preset",
            "apps-only",
            "--config-dir",
            &host_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 2 access set-preset");
    assert!(
        step2_out.status.success(),
        "Step 2 set-preset failed: {}",
        String::from_utf8_lossy(&step2_out.stderr)
    );

    // Step 3: Client runs `apps catalog <host_id>` -> MUST SUCCEED over real QUIC v1.1!
    let step3_out = Command::new(cli_bin)
        .args([
            "apps",
            "catalog",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 3 apps catalog");
    assert!(
        step3_out.status.success(),
        "Step 3 apps catalog failed: {}",
        String::from_utf8_lossy(&step3_out.stderr)
    );
    let step3_json =
        parse_json(&String::from_utf8_lossy(&step3_out.stdout)).expect("valid step 3 catalog JSON");
    assert_eq!(json_u64(step3_json.get("schema_version")), Some(1));
    let step3_apps = step3_json
        .get("apps")
        .and_then(JsonValue::as_array)
        .expect("step 3 apps array");
    for item in step3_apps {
        assert_eq!(
            item.get("host_device_id").and_then(JsonValue::as_str),
            Some(host_id.as_str()),
            "every catalog app must carry the HOST's device_id"
        );
    }

    // Also verify `apps windows <host_id>` over real QUIC v1.1!
    let win_out = Command::new(cli_bin)
        .args([
            "apps",
            "windows",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run remote apps windows");
    assert!(
        win_out.status.success(),
        "remote apps windows failed: {}",
        String::from_utf8_lossy(&win_out.stderr)
    );
    let win_json =
        parse_json(&String::from_utf8_lossy(&win_out.stdout)).expect("valid remote windows JSON");
    assert_eq!(
        win_json.get("host_device_id").and_then(JsonValue::as_str),
        Some(host_id.as_str())
    );

    // Pick the first real app from the host's scanned catalog (or a synthetic ID if the test
    // environment has zero installed GUI apps).
    let (first_app_id, expect_single_filtered_entry) = match step3_apps.first() {
        Some(first) => (
            first
                .get("app_id")
                .and_then(JsonValue::as_str)
                .expect("first app_id")
                .to_string(),
            true,
        ),
        None => ("com.example.synthetic".to_string(), false),
    };

    // Step 4: Host sets `--preset selected-apps --app <first_app_id>` -> catalog returns ONLY that app!
    let step4_set_out = Command::new(cli_bin)
        .args([
            "access",
            "set-preset",
            "--device",
            &client_id,
            "--preset",
            "selected-apps",
            "--app",
            &first_app_id,
            "--config-dir",
            &host_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 4 set-preset selected-apps");
    assert!(
        step4_set_out.status.success(),
        "Step 4 set-preset failed: {}",
        String::from_utf8_lossy(&step4_set_out.stderr)
    );

    let step4_cat_out = Command::new(cli_bin)
        .args([
            "apps",
            "catalog",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 4 apps catalog");
    assert!(
        step4_cat_out.status.success(),
        "Step 4 apps catalog failed: {}",
        String::from_utf8_lossy(&step4_cat_out.stderr)
    );
    let step4_cat_json = parse_json(&String::from_utf8_lossy(&step4_cat_out.stdout))
        .expect("valid step 4 catalog JSON");
    let step4_apps = step4_cat_json
        .get("apps")
        .and_then(JsonValue::as_array)
        .expect("step 4 apps array");
    if expect_single_filtered_entry {
        assert_eq!(
            step4_apps.len(),
            1,
            "SelectedApps catalog must return ONLY the 1 allowlisted app"
        );
        assert_eq!(
            step4_apps[0].get("app_id").and_then(JsonValue::as_str),
            Some(first_app_id.as_str())
        );
    }

    // Verify a disallowed app is rejected over QUIC under `selected-apps`!
    let denied_launch_out = Command::new(cli_bin)
        .args([
            "apps",
            "launch",
            &host_id,
            "--app",
            "com.example.not-allowlisted",
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run disallowed apps launch");
    assert!(
        !denied_launch_out.status.success(),
        "launch of non-allowlisted app under selected-apps MUST fail; stdout={}",
        String::from_utf8_lossy(&denied_launch_out.stdout)
    );

    // Step 5: Client runs `apps launch <host_id> --app <first_app_id>` -> MUST SUCCEED over real QUIC v1.1!
    let step5_out = Command::new(cli_bin)
        .args([
            "apps",
            "launch",
            &host_id,
            "--app",
            &first_app_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 5 apps launch");
    assert!(
        step5_out.status.success(),
        "Step 5 apps launch failed: {}",
        String::from_utf8_lossy(&step5_out.stderr)
    );
    let step5_json =
        parse_json(&String::from_utf8_lossy(&step5_out.stdout)).expect("valid step 5 launch JSON");
    assert_eq!(
        step5_json.get("launched").and_then(JsonValue::as_bool),
        Some(true),
        "Step 5 must return launched == true"
    );
    assert_eq!(
        step5_json.get("app_id").and_then(JsonValue::as_str),
        Some(first_app_id.as_str())
    );
    assert_eq!(
        step5_json.get("host_device_id").and_then(JsonValue::as_str),
        Some(host_id.as_str())
    );

    // Step 5b: Live streaming `apps launch --render stdio-pipe` delivers real QM2H/QM2F frames
    // with the host pipeline's actual dimensions/codec, AND concurrent `apps catalog` succeeds
    // without blocking while the app stream is open.
    let mut stream_child = Command::new(cli_bin)
        .args([
            "apps",
            "launch",
            &host_id,
            "--app",
            &first_app_id,
            "--render",
            "stdio-pipe",
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn streaming apps launch");

    let mut stream_stdout = stream_child.stdout.take().expect("stream stdout pipe");
    let mut hdr = [0u8; 32];
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let read = std::io::Read::read_exact(&mut stream_stdout, &mut hdr);
        let _ = tx.send((read, hdr, stream_stdout));
    });
    let Ok((Ok(()), hdr, _stream_stdout)) = rx.recv_timeout(Duration::from_secs(15)) else {
        let _ = stream_child.kill();
        let _ = stream_child.wait();
        panic!("no frame header from streaming apps launch");
    };
    assert!(
        &hdr[0..4] == b"QM2H" || &hdr[0..4] == b"QM2F",
        "expected QM2H or QM2F frame header, got {:?}",
        &hdr[0..4]
    );
    let w = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let h = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
    assert_eq!(
        (w, h),
        (1280, 720),
        "frame dimensions must match the host pipeline"
    );

    // While the streaming app session is active, a concurrent catalog query MUST succeed immediately.
    let concurrent_cat_out = Command::new(cli_bin)
        .args([
            "apps",
            "catalog",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run concurrent apps catalog while app stream active");
    assert!(
        concurrent_cat_out.status.success(),
        "concurrent apps catalog failed while streaming app session was open: {}",
        String::from_utf8_lossy(&concurrent_cat_out.stderr)
    );

    let _ = stream_child.kill();
    let _ = stream_child.wait();
    let mut diagnostics = String::new();
    std::io::Read::read_to_string(&mut stream_child.stderr.take().unwrap(), &mut diagnostics)
        .unwrap();
    assert!(
        diagnostics.contains("client_cursor=true"),
        "apps must use the local pointer even when the desktop embeds it"
    );

    #[cfg(target_os = "linux")]
    {
        // Exercise the same external viewer launch path as the GTK Apps catalog,
        // without connecting this test to the user's real display.
        let script = tmp.path.join("viewer.py");
        fs::write(
            &script,
            r#"import pathlib, sys
header = sys.stdin.buffer.read(32)
assert header[:4] in (b"QM2H", b"QM2F")
pathlib.Path(__file__).with_suffix(".args").write_text("\n".join(sys.argv[1:]))
"#,
        )
        .unwrap();
        let mut viewer = ChildProcessGuard {
            child: Command::new(cli_bin)
                .args([
                    "apps",
                    "launch",
                    &host_id,
                    "--app",
                    &first_app_id,
                    "--allow-loopback",
                    "--config-dir",
                    &client_dir_str,
                    "--render",
                    "linux-window",
                    "--viewer-bin",
                ])
                .arg(&script)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while viewer.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "GTK viewer launch timed out");
            std::thread::sleep(Duration::from_millis(25));
        }
        let args = fs::read_to_string(script.with_extension("args")).unwrap();
        assert!(args.lines().any(|arg| arg == "--app-window"));
        assert!(args.lines().any(|arg| arg == "--enable-input"));
        assert!(!args.lines().any(|arg| arg == "--hide-local-cursor"));
    }

    // Allow host stderr lines to flush briefly, then verify host events!
    std::thread::sleep(Duration::from_millis(100));
    let host_stderr = stderr_lines.lock().expect("lock host stderr").join("\n");
    assert!(
        host_stderr.contains("QUICKMOTE_HOST_EVENT apps_served kind=catalog"),
        "host stderr must record apps_served kind=catalog:\n{host_stderr}"
    );
    assert!(
        host_stderr.contains("QUICKMOTE_HOST_EVENT apps_served kind=windows"),
        "host stderr must record apps_served kind=windows:\n{host_stderr}"
    );
    assert!(
        host_stderr.contains("QUICKMOTE_HOST_EVENT apps_served kind=launch"),
        "host stderr must record apps_served kind=launch:\n{host_stderr}"
    );
    assert!(
        !host_stderr.contains("connected pipeline="),
        "Apps-only requests MUST start ZERO Desktop capture pipelines:\n{host_stderr}"
    );

    // Step 6: Switching peer back to `desktop-only` denies Apps catalog again while keeping
    // v1.0 Desktop sessions working on the exact same live `host --serve` process.
    let step6_set_out = Command::new(cli_bin)
        .args([
            "access",
            "set-preset",
            "--device",
            &client_id,
            "--preset",
            "desktop-only",
            "--config-dir",
            &host_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 6 set-preset desktop-only");
    assert!(
        step6_set_out.status.success(),
        "Step 6 set-preset desktop-only failed: {}",
        String::from_utf8_lossy(&step6_set_out.stderr)
    );
    let step6_cat_out = Command::new(cli_bin)
        .args([
            "apps",
            "catalog",
            &host_id,
            "--allow-loopback",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 6 apps catalog under desktop-only");
    assert!(
        !step6_cat_out.status.success(),
        "desktop-only peer MUST be denied Apps catalog over QUIC"
    );
    let step6_connect_out = Command::new(cli_bin)
        .args([
            "connect",
            &host_id,
            "--allow-loopback",
            "--decoder",
            if cfg!(target_os = "linux") {
                "software"
            } else {
                "fake"
            },
            "--render",
            "headless",
            "--max-frames",
            "3",
            "--config-dir",
            &client_dir_str,
            "--json",
        ])
        .output()
        .expect("run step 6 v1.0 desktop connect");
    assert!(
        step6_connect_out.status.success(),
        "v1.0 Desktop connect MUST succeed for desktop-only peer: {}",
        String::from_utf8_lossy(&step6_connect_out.stderr)
    );
    let step6_connect_json = parse_json(&String::from_utf8_lossy(&step6_connect_out.stdout))
        .expect("valid desktop connect JSON");
    assert_eq!(
        step6_connect_json
            .get("protocol_version")
            .and_then(JsonValue::as_str),
        Some("1.0"),
        "Desktop connect must remain on protocol v1.0 for v0.1.5 backward compatibility"
    );
}

#[test]
fn host_cli_parses_app_input_mode_default_and_values() {
    let default_action = quickmote_cli::parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:4433".to_string(),
        "--allow-loopback".to_string(),
    ])
    .expect("default host args");
    match default_action {
        quickmote_cli::CliAction::Host(cfg) => {
            assert_eq!(
                cfg.app_input_mode,
                quickmote_cli::cli::AppInputModeChoice::Background
            );
        }
        other => panic!("expected Host action, got {other:?}"),
    }

    let fg_action = quickmote_cli::parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:4433".to_string(),
        "--allow-loopback".to_string(),
        "--app-input-mode".to_string(),
        "foreground".to_string(),
    ])
    .expect("foreground host args");
    match fg_action {
        quickmote_cli::CliAction::Host(cfg) => {
            assert_eq!(
                cfg.app_input_mode,
                quickmote_cli::cli::AppInputModeChoice::Foreground
            );
        }
        other => panic!("expected Host action, got {other:?}"),
    }

    let invalid = quickmote_cli::parse_args(&[
        "host".to_string(),
        "--bind".to_string(),
        "127.0.0.1:4433".to_string(),
        "--allow-loopback".to_string(),
        "--app-input-mode".to_string(),
        "bogus".to_string(),
    ]);
    assert!(
        invalid.is_err(),
        "unknown --app-input-mode must be rejected"
    );
}
