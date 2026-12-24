use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_core::error::MvpError;
use quickmote_core::identity::{
    default_config_dir, load_or_create_identity, resolve_config_dir, DeviceFingerprint, StorageMode,
};
use quickmote_core::pairing::{
    derive_confirmation_code, format_qr_payload, parse_qr_payload, PairingCode, PairingManager,
    DEFAULT_PAIRING_TTL_SECS,
};
use quickmote_core::trust::{
    DevicePermissions, FileTrustStore, InMemoryTrustStore, PairedDevice, TrustStore,
};
use quickmote_protocol::FeatureFlags;

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "quickmote-core-test-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        Self(unique_temp_dir(label))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn device_fingerprint_computes_formats_and_parses_hex() {
    let fp = DeviceFingerprint::from_der(b"quickmote-test-der-certificate");
    assert_eq!(fp.as_bytes().len(), 32);

    let colon = fp.to_hex_colon();
    assert_eq!(colon.len(), 32 * 2 + 31);
    assert_eq!(fp.to_string(), colon);

    let parsed_colon =
        DeviceFingerprint::parse_hex(&colon.to_ascii_uppercase()).expect("colon hex must parse");
    assert_eq!(parsed_colon, fp);

    let plain = colon.replace(':', "");
    let parsed_plain = DeviceFingerprint::parse_hex(&plain).expect("plain 64-char hex must parse");
    assert_eq!(parsed_plain, fp);

    assert!(matches!(
        DeviceFingerprint::parse_hex(""),
        Err(MvpError::Identity(_))
    ));
    assert!(matches!(
        DeviceFingerprint::parse_hex("abcd"),
        Err(MvpError::Identity(_))
    ));
    assert!(matches!(
        DeviceFingerprint::parse_hex("zz:bb:cc"),
        Err(MvpError::Identity(_))
    ));
}

#[test]
fn portable_ephemeral_identity_stays_in_memory_and_rotates_between_runs() {
    let first = load_or_create_identity(&StorageMode::PortableEphemeral, "Guest Laptop")
        .expect("ephemeral identity should generate");
    let second = load_or_create_identity(&StorageMode::PortableEphemeral, "Guest Laptop")
        .expect("second ephemeral identity should generate");

    assert!(!first.persistent);
    assert!(!second.persistent);
    assert_eq!(first.device_name, "Guest Laptop");
    assert!(!first.cert_der.is_empty());
    assert!(!first.key_der.is_empty());
    assert_eq!(
        first.fingerprint,
        DeviceFingerprint::from_der(&first.cert_der)
    );
    assert_ne!(first.fingerprint, second.fingerprint);
    assert_ne!(first.device_id, second.device_id);
}

#[test]
fn persistent_identity_preserves_fingerprint_across_restarts_with_strict_permissions() {
    let guard = TempDirGuard::new("persistent-id");
    let mode = StorageMode::Persistent {
        dir: guard.path().to_path_buf(),
    };

    let created =
        load_or_create_identity(&mode, "Studio Workstation").expect("initial identity must create");
    assert!(created.persistent);
    assert_eq!(created.device_name, "Studio Workstation");

    let reloaded = load_or_create_identity(&mode, "Different Name Ignored On Load")
        .expect("existing identity must reload");
    assert!(reloaded.persistent);
    assert_eq!(reloaded.device_id, created.device_id);
    assert_eq!(reloaded.fingerprint, created.fingerprint);
    assert_eq!(reloaded.cert_der, created.cert_der);
    assert_eq!(reloaded.key_der, created.key_der);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir_mode = fs::metadata(guard.path())
            .expect("identity dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "identity dir must be 0700");

        for file in ["identity.json", "identity.cert.der", "identity.key.der"] {
            let file_mode = fs::metadata(guard.path().join(file))
                .expect("identity file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600, "{file} must be 0600");
        }
    }
}

#[test]
fn portable_remember_persists_and_detects_tampered_certificate() {
    let guard = TempDirGuard::new("portable-remember");
    let mode = StorageMode::PortableRemember {
        dir: guard.path().to_path_buf(),
    };

    let created = load_or_create_identity(&mode, "Travel Book").expect("portable remember create");
    assert!(created.persistent);

    let reloaded = load_or_create_identity(&mode, "Travel Book").expect("portable remember reload");
    assert_eq!(reloaded.fingerprint, created.fingerprint);

    fs::write(guard.path().join("identity.cert.der"), b"corrupted-der")
        .expect("corrupt cert on disk");
    let err = load_or_create_identity(&mode, "Travel Book")
        .expect_err("tampered certificate must fail verification");
    assert!(matches!(err, MvpError::Identity(_)));
}

#[test]
fn identity_rejects_blank_device_name_and_resolves_config_dirs() {
    let err = load_or_create_identity(&StorageMode::PortableEphemeral, "   ")
        .expect_err("blank device name must be rejected");
    assert!(matches!(err, MvpError::InvalidInput(_)));

    let explicit = resolve_config_dir(
        Some("custom-qm-dir"),
        Some("xdg-dir"),
        Some("home-dir"),
        true,
    )
    .expect("QUICKMOTE_CONFIG_DIR must take precedence");
    assert_eq!(explicit, PathBuf::from("custom-qm-dir"));

    let xdg = resolve_config_dir(None, Some("xdg-dir"), Some("home-dir"), true)
        .expect("XDG_CONFIG_HOME must be respected");
    assert_eq!(xdg, PathBuf::from("xdg-dir").join("quickmote"));

    let mac = resolve_config_dir(None, None, Some("home-dir"), true)
        .expect("macOS Application Support fallback");
    assert_eq!(
        mac,
        PathBuf::from("home-dir")
            .join("Library")
            .join("Application Support")
            .join("Quickmote")
    );

    let linux =
        resolve_config_dir(None, None, Some("home-dir"), false).expect("Linux .config fallback");
    assert_eq!(
        linux,
        PathBuf::from("home-dir").join(".config").join("quickmote")
    );

    let missing = resolve_config_dir(None, None, None, false)
        .expect_err("missing env dirs should fail cleanly");
    assert!(matches!(missing, MvpError::Storage(_)));

    // Live default_config_dir should resolve on a normal workstation environment.
    let _ = default_config_dir().expect("default_config_dir should succeed on host");
}

#[test]
fn pairing_code_normalizes_case_and_dashes_and_rejects_ambiguous_chars() {
    let eight = PairingCode::parse(" abcd-2345 ").expect("valid 8-char code");
    assert_eq!(eight.as_str(), "ABCD-2345");
    assert_eq!(eight.to_string(), "ABCD-2345");

    let eight_nodash = PairingCode::parse("abcd2345").expect("dashless 8-char code");
    assert_eq!(eight_nodash, eight);

    let six = PairingCode::parse("kmp789").expect("valid 6-char code");
    assert_eq!(six.as_str(), "KMP-789");

    for invalid in [
        "",
        "ABC",
        "ABCD-23456",
        "0BCD-2345",
        "1BCD-2345",
        "IBCD-2345",
        "LBCD-2345",
        "OBCD-2345",
        "ABCD-234!",
    ] {
        assert!(
            matches!(PairingCode::parse(invalid), Err(MvpError::Pairing(_))),
            "expected `{invalid}` to be rejected"
        );
    }
}

#[test]
fn pairing_manager_enforces_single_use_and_five_minute_expiry() {
    assert_eq!(DEFAULT_PAIRING_TTL_SECS, 300);

    let host_fp = DeviceFingerprint::from_der(b"host-cert-m6");
    let host_addr = format!("{}:4433", Ipv4Addr::new(100, 64, 10, 20));
    let mut manager = PairingManager::new();

    let challenge = manager
        .issue_code(
            "qm-host-1",
            "Ubuntu Desktop",
            host_fp,
            &host_addr,
            1_000,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .expect("issue first pairing code");
    assert_eq!(challenge.created_at_secs, 1_000);
    assert_eq!(challenge.expires_at_secs, 1_300);
    assert!(!challenge.consumed);

    let second = manager
        .issue_code(
            "qm-host-1",
            "Ubuntu Desktop",
            host_fp,
            &host_addr,
            1_000,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .expect("issue second pairing code");
    assert_ne!(challenge.code, second.code);

    // Unknown code is rejected.
    let unknown_err = manager
        .redeem_code("ZZZZ-9999", 1_050)
        .expect_err("unknown code must fail");
    assert!(matches!(unknown_err, MvpError::Pairing(_)));

    // Redeem first code using lowercase, dashless input before expiry.
    let raw_input = challenge
        .code
        .as_str()
        .replace('-', "")
        .to_ascii_lowercase();
    let redeemed = manager
        .redeem_code(&raw_input, 1_299)
        .expect("valid code before expiry must redeem");
    assert!(redeemed.consumed);
    assert_eq!(redeemed.host_device_id, "qm-host-1");
    assert_eq!(redeemed.host_fingerprint, host_fp);

    // Second redemption of the same code must fail (single-use).
    let replay_err = manager
        .redeem_code(challenge.code.as_str(), 1_299)
        .expect_err("replayed code must be rejected");
    assert!(matches!(replay_err, MvpError::Pairing(_)));

    // Second code expires at exact boundary now_secs == expires_at_secs.
    let expired_err = manager
        .redeem_code(second.code.as_str(), 1_300)
        .expect_err("expired code must be rejected at exact expiry timestamp");
    assert!(matches!(expired_err, MvpError::Pairing(_)));

    let fresh = manager
        .issue_code(
            "qm-host-1",
            "Ubuntu Desktop",
            host_fp,
            &host_addr,
            1_250,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .expect("issue fresh pairing code");
    let pruned = manager.prune_expired(1_300);
    assert_eq!(pruned, 2);
    assert!(manager.redeem_code(fresh.code.as_str(), 1_301).is_ok());
}

#[test]
fn qr_payload_round_trips_and_rejects_malformed_uris() {
    let host_fp = DeviceFingerprint::from_der(b"host-qr-cert");
    let host_addr = format!("{}:4433", Ipv4Addr::new(100, 64, 55, 7));
    let mut manager = PairingManager::new();
    let challenge = manager
        .issue_code(
            "qm-host-qr",
            "Mac Studio (Office)",
            host_fp,
            &host_addr,
            2_000,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .expect("issue QR pairing challenge");

    let uri = format_qr_payload(&challenge);
    assert!(uri.starts_with("quickmote://pair?"));

    let parsed = parse_qr_payload(&uri).expect("QR URI must parse cleanly");
    assert_eq!(parsed.host_device_id, "qm-host-qr");
    assert_eq!(parsed.host_name.as_deref(), Some("Mac Studio (Office)"));
    assert_eq!(parsed.host_fingerprint, host_fp);
    assert_eq!(parsed.code, challenge.code);
    assert_eq!(parsed.host_addr, host_addr);

    for bad_uri in [
        "https://example.com/pair?host=a&fp=b&code=ABCD-2345&addr=127.0.0.1:4433",
        "quickmote://pair?host=a&code=ABCD-2345&addr=127.0.0.1:4433",
        "quickmote://pair?host=a&fp=nothex&code=ABCD-2345&addr=127.0.0.1:4433",
        "quickmote://pair?host=a&fp=0000000000000000000000000000000000000000000000000000000000000000&code=BAD&addr=127.0.0.1:4433",
        "quickmote://pair?host=%ZZ&fp=0000000000000000000000000000000000000000000000000000000000000000&code=ABCD-2345&addr=127.0.0.1:4433",
    ] {
        assert!(
            matches!(parse_qr_payload(bad_uri), Err(MvpError::Pairing(_))),
            "expected malformed QR URI `{bad_uri}` to fail"
        );
    }
}

#[test]
fn confirmation_code_is_six_digits_and_symmetric_across_peers() {
    let client_fp = DeviceFingerprint::from_der(b"client-leaf-cert");
    let host_fp = DeviceFingerprint::from_der(b"host-leaf-cert");
    let other_fp = DeviceFingerprint::from_der(b"other-leaf-cert");

    let c_to_h = derive_confirmation_code(&client_fp, &host_fp);
    let h_to_c = derive_confirmation_code(&host_fp, &client_fp);
    let other = derive_confirmation_code(&client_fp, &other_fp);

    assert_eq!(c_to_h.len(), 6);
    assert!(c_to_h.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(c_to_h, h_to_c);
    assert_ne!(c_to_h, other);
}

fn sample_paired_device(id: &str, name: &str, cert_seed: &[u8]) -> PairedDevice {
    PairedDevice {
        device_id: id.to_string(),
        name: name.to_string(),
        fingerprint: DeviceFingerprint::from_der(cert_seed),
        address: Some(format!("{}:4433", Ipv4Addr::new(100, 64, 2, 10))),
        favorite: false,
        permissions: DevicePermissions::mvp_default(),
        paired_at_secs: 1_700_000_000,
        last_seen_secs: Some(1_700_000_123),
        revoked: false,
    }
}

#[test]
fn device_permissions_parse_format_and_mask_protocol_features() {
    let mvp = DevicePermissions::mvp_default();
    assert!(mvp.contains(DevicePermissions::VIEW));
    assert!(mvp.contains(DevicePermissions::CONTROL));
    assert!(mvp.contains(DevicePermissions::CLIPBOARD));
    assert!(!mvp.contains(DevicePermissions::FILE_TRANSFER));
    assert!(!mvp.contains(DevicePermissions::AUDIO));
    assert!(!mvp.contains(DevicePermissions::RESTART));
    assert!(!mvp.contains(DevicePermissions::WAKE));
    assert_eq!(mvp.names(), vec!["view", "control", "clipboard"]);

    let parsed =
        DevicePermissions::parse_list("view, control, clipboard").expect("valid permission list");
    assert_eq!(parsed, mvp);

    let extended = DevicePermissions::parse_list("VIEW,file-transfer,audio,restart,wake")
        .expect("case-insensitive and hyphenated aliases must parse");
    assert_eq!(
        extended.names(),
        vec!["view", "file_transfer", "audio", "restart", "wake"]
    );
    assert_eq!(
        DevicePermissions::parse_list("none").expect("none parses to empty"),
        DevicePermissions::empty()
    );
    assert!(matches!(
        DevicePermissions::parse_list(""),
        Err(MvpError::InvalidInput(_))
    ));
    assert!(matches!(
        DevicePermissions::parse_list("view,sudo"),
        Err(MvpError::InvalidInput(_))
    ));

    let requested = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::VIDEO_HEVC)
        .union(FeatureFlags::INPUT_CONTROL)
        .union(FeatureFlags::TOUCHPAD_MULTITOUCH)
        .union(FeatureFlags::CLIPBOARD_TEXT)
        .union(FeatureFlags::FILE_TRANSFER);

    let masked_mvp = mvp.mask_protocol_features(requested);
    assert!(masked_mvp.contains(FeatureFlags::VIDEO_H264));
    assert!(masked_mvp.contains(FeatureFlags::INPUT_CONTROL));
    assert!(masked_mvp.contains(FeatureFlags::TOUCHPAD_MULTITOUCH));
    assert!(masked_mvp.contains(FeatureFlags::CLIPBOARD_TEXT));
    assert!(!masked_mvp.contains(FeatureFlags::FILE_TRANSFER));

    let masked_view_only = DevicePermissions::view_only().mask_protocol_features(requested);
    assert!(masked_view_only.contains(FeatureFlags::VIDEO_H264));
    assert!(masked_view_only.contains(FeatureFlags::VIDEO_HEVC));
    assert!(!masked_view_only.contains(FeatureFlags::INPUT_CONTROL));
    assert!(!masked_view_only.contains(FeatureFlags::TOUCHPAD_MULTITOUCH));
    assert!(!masked_view_only.contains(FeatureFlags::CLIPBOARD_TEXT));
    assert!(!masked_view_only.contains(FeatureFlags::FILE_TRANSFER));

    let no_view = DevicePermissions::CONTROL.union(DevicePermissions::CLIPBOARD);
    assert_eq!(
        no_view.mask_protocol_features(requested),
        FeatureFlags::empty()
    );
}

#[test]
fn trust_store_rejects_unpaired_and_enforces_permissions_and_instant_revocation() {
    let mut store = InMemoryTrustStore::new();
    let unpaired_fp = DeviceFingerprint::from_der(b"random-tailscale-peer-not-paired");
    let requested = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::INPUT_CONTROL)
        .union(FeatureFlags::TOUCHPAD_MULTITOUCH)
        .union(FeatureFlags::CLIPBOARD_TEXT)
        .union(FeatureFlags::FILE_TRANSFER);

    // Tailscale membership alone grants zero access.
    let err = store
        .authorize_connection(&unpaired_fp, requested)
        .expect_err("unpaired peer must be unauthorized");
    assert!(matches!(err, MvpError::Unauthorized(_)));

    let mac = sample_paired_device("qm-mac-1", "MacBook Pro", b"mac-cert-1");
    let mac_fp = mac.fingerprint;
    store.upsert_device(mac).expect("upsert mac");

    assert_eq!(
        store.get_by_id("qm-mac-1").map(|d| d.name.as_str()),
        Some("MacBook Pro")
    );
    assert_eq!(
        store
            .get_by_fingerprint(&mac_fp)
            .map(|d| d.device_id.as_str()),
        Some("qm-mac-1")
    );
    assert_eq!(
        store
            .get_by_name("macbook pro")
            .map(|d| d.device_id.as_str()),
        Some("qm-mac-1")
    );

    let authorized = store
        .authorize_connection(&mac_fp, requested)
        .expect("paired device with MVP defaults must be authorized");
    assert_eq!(authorized.device.device_id, "qm-mac-1");
    assert!(authorized
        .effective_features
        .contains(FeatureFlags::INPUT_CONTROL));
    assert!(authorized
        .effective_features
        .contains(FeatureFlags::CLIPBOARD_TEXT));
    assert!(!authorized
        .effective_features
        .contains(FeatureFlags::FILE_TRANSFER));

    // Downgrade to view-only immediately strips input and clipboard.
    store
        .set_permissions("qm-mac-1", DevicePermissions::view_only())
        .expect("set view-only permissions");
    let view_auth = store
        .authorize_connection(&mac_fp, requested)
        .expect("view-only peer should still connect for viewing");
    assert!(view_auth
        .effective_features
        .contains(FeatureFlags::VIDEO_H264));
    assert!(!view_auth
        .effective_features
        .contains(FeatureFlags::INPUT_CONTROL));
    assert!(!view_auth
        .effective_features
        .contains(FeatureFlags::CLIPBOARD_TEXT));

    // Removing VIEW blocks connection completely.
    store
        .set_permissions("qm-mac-1", DevicePermissions::CLIPBOARD)
        .expect("strip view permission");
    assert!(matches!(
        store.authorize_connection(&mac_fp, requested),
        Err(MvpError::Unauthorized(_))
    ));

    // Restore MVP defaults, mark favorite, then revoke and verify immediate denial.
    store
        .set_permissions("qm-mac-1", DevicePermissions::mvp_default())
        .expect("restore mvp defaults");
    store.set_favorite("qm-mac-1", true).expect("mark favorite");
    assert!(store.get_by_id("qm-mac-1").expect("exists").favorite);
    assert_eq!(store.list_active().len(), 1);

    let revoked = store.revoke("qm-mac-1").expect("revoke must succeed");
    assert!(revoked.revoked);
    assert!(store.list_active().is_empty());
    assert_eq!(store.list_all().len(), 1);
    assert!(matches!(
        store.authorize_connection(&mac_fp, requested),
        Err(MvpError::Unauthorized(_))
    ));
}

#[test]
fn file_trust_store_persists_across_restarts_with_0600_mode() {
    let guard = TempDirGuard::new("trust-store");
    let store_path = guard.path().join("trust_store.json");

    let mut mac = sample_paired_device("qm-mac-persist", "Mac Studio", b"mac-persist-cert");
    mac.favorite = true;
    let ubuntu = sample_paired_device("qm-ubuntu-persist", "Ubuntu Box", b"ubuntu-persist-cert");
    let mac_fp = mac.fingerprint;
    let ubuntu_fp = ubuntu.fingerprint;
    let expected_addr = mac.address.clone();

    {
        let mut store = FileTrustStore::open(&store_path).expect("open fresh file trust store");
        store.upsert_device(mac).expect("save mac");
        store.upsert_device(ubuntu).expect("save ubuntu");
        store
            .set_permissions("qm-mac-persist", DevicePermissions::view_only())
            .expect("update mac perms");
        store.revoke("qm-ubuntu-persist").expect("revoke ubuntu");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&store_path)
            .expect("trust store metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "trust store file must be 0600");
    }

    let reopened = FileTrustStore::open(&store_path).expect("reopen persisted trust store");
    assert_eq!(reopened.list_active().len(), 1);
    assert_eq!(reopened.list_all().len(), 2);

    let loaded_mac = reopened
        .get_by_fingerprint(&mac_fp)
        .expect("mac must survive restart");
    assert!(loaded_mac.favorite);
    assert_eq!(loaded_mac.permissions, DevicePermissions::view_only());
    assert_eq!(loaded_mac.address, expected_addr);

    assert!(matches!(
        reopened.authorize_connection(&ubuntu_fp, FeatureFlags::VIDEO_H264),
        Err(MvpError::Unauthorized(_))
    ));

    let auth = reopened
        .authorize_connection(
            &mac_fp,
            FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL),
        )
        .expect("mac view-only connection must survive restart");
    assert!(auth.effective_features.contains(FeatureFlags::VIDEO_H264));
    assert!(!auth
        .effective_features
        .contains(FeatureFlags::INPUT_CONTROL));

    // Corrupted JSON fails cleanly with Storage error.
    fs::write(&store_path, "{broken json").expect("corrupt trust store");
    assert!(matches!(
        FileTrustStore::open(&store_path),
        Err(MvpError::Storage(_))
    ));
}

#[test]
fn end_to_end_pairing_to_trust_store_and_revocation_flow() {
    let guard = TempDirGuard::new("e2e-pair-trust");
    let host_id = load_or_create_identity(
        &StorageMode::Persistent {
            dir: guard.path().join("host-id"),
        },
        "Ubuntu Host",
    )
    .expect("host identity");
    let client_id = load_or_create_identity(&StorageMode::PortableEphemeral, "Portable Mac")
        .expect("portable client identity");

    let host_addr = format!("{}:4433", Ipv4Addr::new(100, 64, 77, 1));
    let mut pairing = PairingManager::new();
    let challenge = pairing
        .issue_code(
            &host_id.device_id,
            &host_id.device_name,
            host_id.fingerprint,
            &host_addr,
            5_000,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .expect("issue host pairing challenge");

    // Client scans QR, both sides confirm matching 6-digit code, host redeems single-use challenge.
    let qr = parse_qr_payload(&format_qr_payload(&challenge)).expect("client decodes QR");
    assert_eq!(qr.host_fingerprint, host_id.fingerprint);
    assert_eq!(
        derive_confirmation_code(&client_id.fingerprint, &qr.host_fingerprint),
        derive_confirmation_code(&host_id.fingerprint, &client_id.fingerprint)
    );
    let redeemed = pairing
        .redeem_code(qr.code.as_str(), 5_120)
        .expect("redeem pairing code");
    assert!(redeemed.consumed);

    // Persist client in host trust store.
    let trust_path = guard.path().join("host-trust.json");
    let mut store = FileTrustStore::open(&trust_path).expect("open host trust store");
    store
        .upsert_device(PairedDevice {
            device_id: client_id.device_id.clone(),
            name: client_id.device_name.clone(),
            fingerprint: client_id.fingerprint,
            address: None,
            favorite: false,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: 5_120,
            last_seen_secs: Some(5_120),
            revoked: false,
        })
        .expect("store paired client");

    let requested = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::INPUT_CONTROL)
        .union(FeatureFlags::CLIPBOARD_TEXT);
    let auth = store
        .authorize_connection(&client_id.fingerprint, requested)
        .expect("newly paired client must be authorized");
    assert_eq!(auth.effective_features, requested);

    // Host revokes portable client; access terminates immediately.
    store
        .revoke(&client_id.device_id)
        .expect("revoke portable client");
    assert!(matches!(
        store.authorize_connection(&client_id.fingerprint, requested),
        Err(MvpError::Unauthorized(_))
    ));
}
