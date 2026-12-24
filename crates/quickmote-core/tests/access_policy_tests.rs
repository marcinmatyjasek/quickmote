use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_core::access_policy::{
    AccessCapabilities, AccessCapability, DeviceCollectionKind, DeviceGroup, FileAccessPolicyStore,
    GrantDuration, PeerAccessPolicy, PermissionPreset, PersonRecord, RequestedSessionKind, Role,
    SharedFolderGrant,
};
use quickmote_core::error::MvpError;
use quickmote_core::host_state::{
    DisplayLayoutSnapshot, FakeHostLockMonitor, FakeHostStateBackend, HostLockMonitor,
    HostSessionLockState, PreSessionState, SafeRelockGuard,
};
use quickmote_core::identity::DeviceFingerprint;
use quickmote_core::pairing::{PairingManager, DEFAULT_PAIRING_TTL_SECS};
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
        "quickmote-v2-test-{label}-{}-{nanos}-{seq}",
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

fn paired_device(id: &str, name: &str, seed: &[u8], perms: DevicePermissions) -> PairedDevice {
    PairedDevice {
        device_id: id.to_string(),
        name: name.to_string(),
        fingerprint: DeviceFingerprint::from_der(seed),
        address: None,
        favorite: false,
        permissions: perms,
        paired_at_secs: 1_700_000_000,
        last_seen_secs: Some(1_700_000_100),
        revoked: false,
    }
}

#[test]
fn trust_store_rejects_invalid_and_future_schema_versions() {
    let guard = TempDirGuard::new("trust-schema");
    let path = guard.path().join("trust-store.json");
    fs::create_dir_all(guard.path()).expect("create temp dir");

    // Version 0 must be rejected.
    fs::write(&path, r#"{"schema_version": 0, "devices": []}"#).expect("write v0");
    assert!(matches!(
        FileTrustStore::open(&path),
        Err(MvpError::Storage(_))
    ));

    // Future version > 1 must be rejected.
    fs::write(&path, r#"{"schema_version": 2, "devices": []}"#).expect("write v2");
    assert!(matches!(
        FileTrustStore::open(&path),
        Err(MvpError::Storage(_))
    ));

    // Non-numeric version must be rejected.
    fs::write(&path, r#"{"schema_version": "1", "devices": []}"#).expect("write string version");
    assert!(matches!(
        FileTrustStore::open(&path),
        Err(MvpError::Storage(_))
    ));

    // Version 1 must be accepted.
    fs::write(&path, r#"{"schema_version": 1, "devices": []}"#).expect("write v1");
    let store = FileTrustStore::open(&path).expect("schema_version 1 must open cleanly");
    assert!(store.list_all().is_empty());
}

#[test]
fn access_policy_store_rejects_invalid_and_future_schema_versions() {
    let guard = TempDirGuard::new("policy-schema");
    let path = guard.path().join("access-policy.json");
    fs::create_dir_all(guard.path()).expect("create temp dir");

    for payload in [
        r#"{"policies": [], "people": [], "groups": []}"#,
        r#"{"schema_version": 0, "policies": [], "people": [], "groups": []}"#,
        r#"{"schema_version": 2, "policies": [], "people": [], "groups": []}"#,
        r#"{"schema_version": "1", "policies": [], "people": [], "groups": []}"#,
    ] {
        fs::write(&path, payload).expect("write bad policy json");
        assert!(
            matches!(
                FileAccessPolicyStore::open(&path),
                Err(MvpError::Storage(_))
            ),
            "expected `{payload}` to be rejected"
        );
    }

    fs::write(
        &path,
        r#"{"schema_version": 1, "policies": [], "people": [], "groups": []}"#,
    )
    .expect("write v1 policy");
    let store = FileAccessPolicyStore::open(&path).expect("v1 access-policy.json must open");
    assert!(store.list_policies().is_empty());
}

#[test]
fn concurrent_file_trust_store_writes_never_lose_revocations_or_updates() {
    let guard = TempDirGuard::new("trust-concurrency");
    let path = guard.path().join("trust-store.json");

    {
        let mut initial = FileTrustStore::open(&path).expect("init store");
        for idx in 0..8 {
            let dev = paired_device(
                &format!("dev-{idx}"),
                &format!("Device {idx}"),
                format!("seed-{idx}").as_bytes(),
                DevicePermissions::mvp_default(),
            );
            initial.upsert_device(dev).expect("seed device");
        }
    }

    // Open multiple independent handles simultaneously (simulating daemon + CLI writers)
    // and perform interleaved revocations, favorites, permission changes, and new device upserts.
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();

    // Thread 0: revokes even devices (0, 2, 4, 6)
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = FileTrustStore::open(&p).expect("open t0");
            b.wait();
            for idx in [0, 2, 4, 6] {
                store.revoke(&format!("dev-{idx}")).expect("revoke even");
            }
        }));
    }

    // Thread 1: marks odd devices (1, 3, 5, 7) as favorites
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = FileTrustStore::open(&p).expect("open t1");
            b.wait();
            for idx in [1, 3, 5, 7] {
                store
                    .set_favorite(&format!("dev-{idx}"), true)
                    .expect("favorite odd");
            }
        }));
    }

    // Thread 2: sets odd devices to view-only
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = FileTrustStore::open(&p).expect("open t2");
            b.wait();
            for idx in [1, 3, 5, 7] {
                store
                    .set_permissions(&format!("dev-{idx}"), DevicePermissions::view_only())
                    .expect("set view only");
            }
        }));
    }

    // Thread 3: adds 4 brand new devices
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = FileTrustStore::open(&p).expect("open t3");
            b.wait();
            for idx in 8..12 {
                let dev = paired_device(
                    &format!("dev-{idx}"),
                    &format!("Device {idx}"),
                    format!("seed-{idx}").as_bytes(),
                    DevicePermissions::mvp_default(),
                );
                store.upsert_device(dev).expect("upsert new device");
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread must not panic");
    }

    let final_store = FileTrustStore::open(&path).expect("reopen final store");
    assert_eq!(final_store.list_all().len(), 12);

    for idx in [0, 2, 4, 6] {
        let dev = final_store
            .get_by_id(&format!("dev-{idx}"))
            .expect("even device exists");
        assert!(dev.revoked, "revocation of dev-{idx} must NEVER be lost");
    }
    for idx in [1, 3, 5, 7] {
        let dev = final_store
            .get_by_id(&format!("dev-{idx}"))
            .expect("odd device exists");
        assert!(!dev.revoked);
        assert!(dev.favorite, "favorite update on dev-{idx} must be kept");
        assert_eq!(
            dev.permissions,
            DevicePermissions::view_only(),
            "permission update on dev-{idx} must be kept"
        );
    }
    for idx in 8..12 {
        assert!(
            final_store.get_by_id(&format!("dev-{idx}")).is_some(),
            "new device dev-{idx} must be kept"
        );
    }
}

#[test]
fn pairing_approval_required_blocks_redemption_until_host_approves() {
    let host_fp = DeviceFingerprint::from_der(b"approval-host-cert");
    let mut mgr = PairingManager::new();

    let challenge = mgr
        .issue_code_with_approval(
            "host-1",
            "Host Workstation",
            host_fp,
            "100.64.1.1:4433",
            1_000,
            DEFAULT_PAIRING_TTL_SECS,
            true,
        )
        .expect("issue approval-gated code");

    assert!(challenge.approval_required);
    assert!(
        !challenge.is_redeemable(1_050),
        "unapproved challenge must not report redeemable"
    );

    // Redemption before approval must fail with the exact approval error.
    let err = mgr
        .redeem_code(challenge.code.as_str(), 1_050)
        .expect_err("unapproved code must be rejected");
    assert_eq!(
        err,
        MvpError::Pairing("pairing code requires host approval before redemption".to_string())
    );

    // Approving an expired code fails.
    let expired_approve = mgr
        .approve_code(challenge.code.as_str(), 1_300)
        .expect_err("expired code cannot be approved");
    assert!(matches!(expired_approve, MvpError::Pairing(_)));

    // Approving before expiry succeeds and clears approval_required.
    let approved = mgr
        .approve_code(challenge.code.as_str(), 1_100)
        .expect("host approval must succeed");
    assert!(!approved.approval_required);
    assert!(approved.is_redeemable(1_100));

    // Approving a second time fails (already approved).
    let double_approve = mgr
        .approve_code(challenge.code.as_str(), 1_101)
        .expect_err("already-approved code must fail second approval");
    assert!(matches!(double_approve, MvpError::Pairing(_)));

    // Redemption now succeeds once.
    let redeemed = mgr
        .redeem_code(challenge.code.as_str(), 1_110)
        .expect("approved code must redeem");
    assert!(redeemed.consumed);

    // Approving a consumed code fails.
    let consumed_approve = mgr
        .approve_code(challenge.code.as_str(), 1_111)
        .expect_err("consumed code must fail approval");
    assert!(matches!(consumed_approve, MvpError::Pairing(_)));
}

#[test]
fn legacy_migration_preserves_desktop_rights_with_zero_silent_apps_grant() {
    let guard = TempDirGuard::new("legacy-migration");
    let mut trust = InMemoryTrustStore::new();
    let legacy_dev = paired_device(
        "legacy-mac",
        "Legacy Mac",
        b"legacy-mac-cert",
        DevicePermissions::mvp_default(),
    );
    let legacy_fp = legacy_dev.fingerprint;
    trust.upsert_device(legacy_dev).expect("upsert legacy peer");

    // Empty v2 policy store (no sidecar policy for legacy-mac).
    let policy_store =
        FileAccessPolicyStore::open(guard.path().join("access-policy.json")).expect("open store");

    // Desktop access is preserved cleanly.
    let desktop_auth = policy_store
        .authorize_session_v2(
            &trust,
            &legacy_fp,
            RequestedSessionKind::Desktop,
            None,
            1_700_000_500,
        )
        .expect("legacy peer must retain desktop access");
    assert!(desktop_auth.legacy_fallback);
    assert!(desktop_auth
        .effective_capabilities
        .contains(AccessCapability::DesktopView));
    assert!(desktop_auth
        .effective_capabilities
        .contains(AccessCapability::DesktopControl));
    assert!(desktop_auth
        .effective_capabilities
        .contains(AccessCapability::ClipboardText));
    assert!(!desktop_auth
        .effective_capabilities
        .contains(AccessCapability::AppsCatalog));
    assert!(!desktop_auth
        .effective_capabilities
        .contains(AccessCapability::AppsLaunch));

    // Apps access MUST be denied — zero silent Apps grant!
    for kind in [
        RequestedSessionKind::AppsCatalog,
        RequestedSessionKind::AppWindow,
        RequestedSessionKind::SelectedApp,
    ] {
        let err = policy_store
            .authorize_session_v2(
                &trust,
                &legacy_fp,
                kind,
                Some("org.mozilla.firefox"),
                1_700_000_500,
            )
            .expect_err("legacy peer must not silently gain apps access");
        assert!(matches!(err, MvpError::Unauthorized(_)));
    }
}

#[test]
fn apps_only_and_selected_apps_work_without_legacy_view_and_are_rollback_safe() {
    let guard = TempDirGuard::new("apps-rollback");
    let mut trust = InMemoryTrustStore::new();
    let mut policy_store =
        FileAccessPolicyStore::open(guard.path().join("access-policy.json")).expect("open policy");

    // 1. Apps-only peer.
    let apps_policy = PeerAccessPolicy {
        device_id: "peer-apps".to_string(),
        person_id: None,
        role: Role::User,
        preset: PermissionPreset::AppsOnly,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: PermissionPreset::AppsOnly.default_capabilities(),
        allowed_app_ids: Vec::new(),
        shared_folders: vec![SharedFolderGrant {
            id: "docs".to_string(),
            host_path: "/srv/shared/docs".to_string(),
            read_write: false,
            expires_at_secs: Some(2_000),
        }],
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };

    // Rollback safety invariant: legacy_trust_permissions() MUST be empty for AppsOnly!
    assert_eq!(
        apps_policy.legacy_trust_permissions(),
        DevicePermissions::empty()
    );

    let apps_dev = paired_device(
        "peer-apps",
        "Apps Tablet",
        b"apps-tablet-cert",
        apps_policy.legacy_trust_permissions(),
    );
    let apps_fp = apps_dev.fingerprint;
    trust.upsert_device(apps_dev).expect("upsert apps peer");
    policy_store
        .upsert_policy(apps_policy)
        .expect("save apps policy");

    // v0.1.5 rollback proof: legacy TrustStore::authorize_connection MUST deny Desktop!
    let rollback_err = trust
        .authorize_connection(&apps_fp, FeatureFlags::VIDEO_H264)
        .expect_err("v0.1.5 host after rollback must deny Desktop to AppsOnly peer");
    assert!(matches!(rollback_err, MvpError::Unauthorized(_)));

    // v2 authorization: AppsCatalog and AppWindow succeed WITHOUT legacy VIEW bit.
    let cat_auth = policy_store
        .authorize_session_v2(
            &trust,
            &apps_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            1_500,
        )
        .expect("AppsOnly peer must access AppsCatalog");
    assert!(!cat_auth.legacy_fallback);
    assert!(cat_auth
        .effective_capabilities
        .contains(AccessCapability::AppsCatalog));

    policy_store
        .authorize_session_v2(
            &trust,
            &apps_fp,
            RequestedSessionKind::AppWindow,
            Some("code"),
            1_500,
        )
        .expect("AppsOnly peer must access AppWindow");

    // Desktop is strictly denied with scoped denial.
    let desktop_err = policy_store
        .authorize_session_v2(&trust, &apps_fp, RequestedSessionKind::Desktop, None, 1_500)
        .expect_err("AppsOnly peer must be denied Desktop");
    assert!(matches!(desktop_err, MvpError::Unauthorized(_)));

    // 2. SelectedApps peer.
    let selected_policy = PeerAccessPolicy {
        device_id: "peer-selected".to_string(),
        person_id: None,
        role: Role::User,
        preset: PermissionPreset::SelectedApps,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: PermissionPreset::SelectedApps.default_capabilities(),
        allowed_app_ids: vec![
            "org.kde.krita".to_string(),
            "com.obsproject.studio".to_string(),
        ],
        shared_folders: Vec::new(),
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };
    assert_eq!(
        selected_policy.legacy_trust_permissions(),
        DevicePermissions::empty()
    );

    let selected_dev = paired_device(
        "peer-selected",
        "Krita iPad",
        b"selected-ipad-cert",
        selected_policy.legacy_trust_permissions(),
    );
    let selected_fp = selected_dev.fingerprint;
    trust
        .upsert_device(selected_dev)
        .expect("upsert selected peer");
    policy_store
        .upsert_policy(selected_policy)
        .expect("save selected policy");

    // Rollback proof for SelectedApps too.
    assert!(matches!(
        trust.authorize_connection(&selected_fp, FeatureFlags::VIDEO_H264),
        Err(MvpError::Unauthorized(_))
    ));

    // Allowed app succeeds.
    let ok_app = policy_store
        .authorize_session_v2(
            &trust,
            &selected_fp,
            RequestedSessionKind::SelectedApp,
            Some("org.kde.krita"),
            1_500,
        )
        .expect("allowlisted app must succeed");
    assert_eq!(ok_app.authorized_app_id.as_deref(), Some("org.kde.krita"));

    // Non-allowlisted app is denied (both via SelectedApp and AppWindow).
    assert!(matches!(
        policy_store.authorize_session_v2(
            &trust,
            &selected_fp,
            RequestedSessionKind::SelectedApp,
            Some("org.mozilla.firefox"),
            1_500,
        ),
        Err(MvpError::Unauthorized(_))
    ));
    assert!(matches!(
        policy_store.authorize_session_v2(
            &trust,
            &selected_fp,
            RequestedSessionKind::AppWindow,
            Some("org.mozilla.firefox"),
            1_500,
        ),
        Err(MvpError::Unauthorized(_))
    ));
    assert!(matches!(
        policy_store.authorize_session_v2(
            &trust,
            &selected_fp,
            RequestedSessionKind::Desktop,
            None,
            1_500,
        ),
        Err(MvpError::Unauthorized(_))
    ));

    // 3. Guest role with DesktopView artificially set STILL returns empty legacy permissions!
    let mut guest_caps = PermissionPreset::AppsOnly.default_capabilities();
    guest_caps.insert(AccessCapability::DesktopView);
    let guest_policy = PeerAccessPolicy {
        device_id: "peer-guest".to_string(),
        person_id: None,
        role: Role::Guest,
        preset: PermissionPreset::Custom,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: guest_caps,
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };
    assert_eq!(
        guest_policy.legacy_trust_permissions(),
        DevicePermissions::empty()
    );

    // 4. Desktop-enabled non-guest peer preserves legacy VIEW | CONTROL | CLIPBOARD.
    let owner_policy = PeerAccessPolicy {
        device_id: "peer-owner".to_string(),
        person_id: None,
        role: Role::Owner,
        preset: PermissionPreset::MyDevices,
        collection: DeviceCollectionKind::MyDevices,
        capabilities: PermissionPreset::MyDevices.default_capabilities(),
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };
    let legacy = owner_policy.legacy_trust_permissions();
    assert!(legacy.contains(DevicePermissions::VIEW));
    assert!(legacy.contains(DevicePermissions::CONTROL));
    assert!(legacy.contains(DevicePermissions::CLIPBOARD));
}

#[test]
fn people_roles_non_impersonation_person_revocation_expiry_and_group_zero_inheritance() {
    let guard = TempDirGuard::new("people-groups");
    let policy_path = guard.path().join("access-policy.json");
    let mut trust = InMemoryTrustStore::new();
    let mut store = FileAccessPolicyStore::open(&policy_path).expect("open policy store");

    // Two distinct people with the EXACT SAME display_name must NEVER merge or impersonate!
    store
        .upsert_person(PersonRecord {
            person_id: "person-alex-owner".to_string(),
            display_name: "Alex".to_string(),
            role: Role::Owner,
            approved_device_ids: Vec::new(),
        })
        .expect("add owner Alex");
    store
        .upsert_person(PersonRecord {
            person_id: "person-alex-guest".to_string(),
            display_name: "Alex".to_string(),
            role: Role::Guest,
            approved_device_ids: Vec::new(),
        })
        .expect("add guest Alex");
    assert_eq!(store.list_people().len(), 2);

    // Enrollment above person's role ceiling must be rejected!
    let escalated_policy = PeerAccessPolicy {
        device_id: "guest-laptop".to_string(),
        person_id: Some("person-alex-guest".to_string()),
        role: Role::Guest,
        preset: PermissionPreset::DesktopOnly,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: PermissionPreset::DesktopOnly.default_capabilities(),
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Timed {
            expires_at_secs: 5_000,
        },
        blocked: false,
        revoked: false,
    };
    let esc_err = store
        .enroll_person_device("person-alex-guest", escalated_policy)
        .expect_err("Guest enrollment requesting DesktopControl must fail role ceiling check");
    assert!(matches!(esc_err, MvpError::Unauthorized(_)));

    // Valid enrollment within Guest ceiling succeeds (with Timed expiration).
    let guest_policy = PeerAccessPolicy {
        device_id: "guest-laptop".to_string(),
        person_id: Some("person-alex-guest".to_string()),
        role: Role::Guest,
        preset: PermissionPreset::AppsOnly,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: PermissionPreset::AppsOnly.default_capabilities(),
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Timed {
            expires_at_secs: 5_000,
        },
        blocked: false,
        revoked: false,
    };
    store
        .enroll_person_device("person-alex-guest", guest_policy)
        .expect("valid Guest enrollment succeeds");

    // Enroll Owner Alex's device too.
    let owner_policy = PeerAccessPolicy {
        device_id: "owner-desktop".to_string(),
        person_id: Some("person-alex-owner".to_string()),
        role: Role::Owner,
        preset: PermissionPreset::MyDevices,
        collection: DeviceCollectionKind::MyDevices,
        capabilities: PermissionPreset::MyDevices.default_capabilities(),
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };
    store
        .enroll_person_device("person-alex-owner", owner_policy)
        .expect("valid Owner enrollment succeeds");

    // Register paired devices in trust store.
    let guest_dev = paired_device(
        "guest-laptop",
        "Alex",
        b"guest-alex-cert",
        DevicePermissions::empty(),
    );
    let guest_fp = guest_dev.fingerprint;
    let owner_dev = paired_device(
        "owner-desktop",
        "Alex",
        b"owner-alex-cert",
        DevicePermissions::mvp_default(),
    );
    let owner_fp = owner_dev.fingerprint;
    let imposter_dev = paired_device(
        "imposter-device",
        "Alex",
        b"imposter-alex-cert",
        DevicePermissions::mvp_default(),
    );
    let imposter_fp = imposter_dev.fingerprint;
    trust.upsert_device(guest_dev).expect("trust guest");
    trust.upsert_device(owner_dev).expect("trust owner");
    trust.upsert_device(imposter_dev).expect("trust imposter");

    // Unapproved device claiming person-alex-owner must be denied!
    store
        .upsert_policy(PeerAccessPolicy {
            device_id: "imposter-device".to_string(),
            person_id: Some("person-alex-owner".to_string()),
            role: Role::Owner,
            preset: PermissionPreset::MyDevices,
            collection: DeviceCollectionKind::MyDevices,
            capabilities: PermissionPreset::MyDevices.default_capabilities(),
            allowed_app_ids: Vec::new(),
            shared_folders: Vec::new(),
            duration: GrantDuration::Permanent,
            blocked: false,
            revoked: false,
        })
        .expect("save unapproved policy");
    assert!(
        matches!(
            store.authorize_session_v2(
                &trust,
                &imposter_fp,
                RequestedSessionKind::Desktop,
                None,
                4_000,
            ),
            Err(MvpError::Unauthorized(_))
        ),
        "unapproved device referencing owner person_id must be rejected"
    );

    // Group zero-inheritance invariant: putting guest-laptop into a group with owner-desktop
    // NEVER confers Desktop or Owner capabilities!
    store
        .upsert_group(DeviceGroup {
            group_id: "grp-work".to_string(),
            name: "Work Devices".to_string(),
            icon: Some("laptop".to_string()),
            member_device_ids: vec!["owner-desktop".to_string(), "guest-laptop".to_string()],
        })
        .expect("create group");
    assert!(
        matches!(
            store.authorize_session_v2(
                &trust,
                &guest_fp,
                RequestedSessionKind::Desktop,
                None,
                4_000,
            ),
            Err(MvpError::Unauthorized(_))
        ),
        "group membership must never confer or inherit grants"
    );

    // Guest works before expiry (4_999), denied at exact expiry (5_000).
    store
        .authorize_session_v2(
            &trust,
            &guest_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            4_999,
        )
        .expect("guest authorized before expiry");
    assert!(matches!(
        store.authorize_session_v2(
            &trust,
            &guest_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            5_000,
        ),
        Err(MvpError::Unauthorized(_))
    ));

    // Persistence round-trip with 0600 mode check.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&policy_path)
            .expect("policy file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "access-policy.json must be 0600");
    }

    let mut reopened = FileAccessPolicyStore::open(&policy_path).expect("reopen policy store");
    assert_eq!(reopened.list_people().len(), 2);
    assert_eq!(reopened.list_groups().len(), 1);
    assert!(reopened
        .authorize_session_v2(
            &trust,
            &owner_fp,
            RequestedSessionKind::Desktop,
            None,
            4_000,
        )
        .is_ok());

    // Block / unblock single device.
    reopened
        .block_device("owner-desktop", true)
        .expect("block owner-desktop");
    assert!(matches!(
        reopened.authorize_session_v2(
            &trust,
            &owner_fp,
            RequestedSessionKind::Desktop,
            None,
            4_000,
        ),
        Err(MvpError::Unauthorized(_))
    ));
    reopened
        .block_device("owner-desktop", false)
        .expect("unblock owner-desktop");
    assert!(reopened
        .authorize_session_v2(
            &trust,
            &owner_fp,
            RequestedSessionKind::Desktop,
            None,
            4_000,
        )
        .is_ok());

    // Person-wide revocation revokes all devices for person-alex-owner without touching person-alex-guest.
    let revoked_ids = reopened
        .revoke_person("person-alex-owner")
        .expect("revoke owner person");
    assert!(revoked_ids.contains(&"owner-desktop".to_string()));
    assert!(matches!(
        reopened.authorize_session_v2(
            &trust,
            &owner_fp,
            RequestedSessionKind::Desktop,
            None,
            4_000,
        ),
        Err(MvpError::Unauthorized(_))
    ));
    // Guest Alex (same display_name!) was NOT touched by revoking Owner Alex!
    assert!(reopened
        .authorize_session_v2(
            &trust,
            &guest_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            4_000,
        )
        .is_ok());

    // Single-device disconnect on SingleConnection revokes it; unpair removes policy and revokes trust.
    let mut single_caps = AccessCapabilities::empty();
    single_caps.insert(AccessCapability::AppsCatalog);
    reopened
        .upsert_policy(PeerAccessPolicy {
            device_id: "single-use-peer".to_string(),
            person_id: None,
            role: Role::Guest,
            preset: PermissionPreset::AppsOnly,
            collection: DeviceCollectionKind::SharedWithMe,
            capabilities: single_caps,
            allowed_app_ids: Vec::new(),
            shared_folders: Vec::new(),
            duration: GrantDuration::SingleConnection,
            blocked: false,
            revoked: false,
        })
        .expect("insert single connection policy");
    let single_dev = paired_device(
        "single-use-peer",
        "Temp Peer",
        b"single-use-cert",
        DevicePermissions::empty(),
    );
    let single_fp = single_dev.fingerprint;
    trust.upsert_device(single_dev).expect("trust single peer");
    reopened
        .authorize_session_v2(
            &trust,
            &single_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            4_000,
        )
        .expect("single-connection peer authorized before disconnect");
    reopened
        .disconnect_device("single-use-peer")
        .expect("disconnect single-use peer");
    assert!(matches!(
        reopened.authorize_session_v2(
            &trust,
            &single_fp,
            RequestedSessionKind::AppsCatalog,
            None,
            4_001,
        ),
        Err(MvpError::Unauthorized(_))
    ));

    reopened
        .unpair_device("guest-laptop", &mut trust)
        .expect("unpair guest-laptop");
    assert!(reopened.get_policy("guest-laptop").is_none());
    assert!(
        trust
            .get_by_id("guest-laptop")
            .expect("trust record stays as revoked")
            .revoked
    );
}

#[test]
fn safe_relock_guard_enforces_all_relock_invariants() {
    let pre = PreSessionState {
        was_locked: true,
        display_layout: DisplayLayoutSnapshot::default(),
        preserve_open_apps: true,
        keep_user_signed_in: true,
    };
    let mut backend = FakeHostStateBackend::new(pre);
    let mut guard = SafeRelockGuard::new();

    // 1. Not unlocked by Quickmote -> never relock.
    assert!(!guard.should_relock());
    assert!(!guard.try_relock(&mut backend).expect("try_relock"));
    assert_eq!(backend.lock_calls, 0);

    // 2. Quickmote unlocked it, 2 remote sessions active -> do NOT relock while any session active.
    guard.record_quickmote_unlock();
    guard.on_remote_session_started();
    guard.on_remote_session_started();
    assert!(!guard.should_relock());

    guard.on_remote_session_ended();
    assert_eq!(guard.active_remote_sessions, 1);
    assert!(!guard.should_relock());

    // 3. Last remote session ends, no local console activity -> relock allowed!
    guard.on_remote_session_ended();
    assert_eq!(guard.active_remote_sessions, 0);
    assert!(guard.should_relock());
    assert!(guard.should_relock_with_state(HostSessionLockState::ActiveUnlocked));
    assert!(!guard.should_relock_with_state(HostSessionLockState::LockedDesktop));
    assert!(!guard.should_relock_with_state(HostSessionLockState::NoSession));
    assert!(!guard.should_relock_with_state(HostSessionLockState::Unknown));
    assert!(!guard.should_relock_with_state(HostSessionLockState::PrebootUnavailable));

    assert!(guard.try_relock(&mut backend).expect("relock succeeds"));
    assert_eq!(backend.lock_calls, 1);
    // Second relock is a no-op once unlocked_by_quickmote was cleared.
    assert!(!guard.try_relock(&mut backend).expect("no double relock"));
    assert_eq!(backend.lock_calls, 1);

    // 4. Local console activity detected via monitor -> NEVER relock!
    guard.record_quickmote_unlock();
    guard.on_remote_session_started();
    let monitor = FakeHostLockMonitor::new(HostSessionLockState::ActiveUnlocked, true);
    let observed = guard
        .observe_lock_monitor(&monitor)
        .expect("observe monitor");
    assert_eq!(observed, HostSessionLockState::ActiveUnlocked);
    assert!(monitor.local_console_activity_detected().expect("activity"));
    guard.on_remote_session_ended();
    assert!(guard.local_console_activity_detected);
    assert!(
        !guard.should_relock(),
        "local console activity must permanently suppress relock for this cycle"
    );
    assert!(!guard.try_relock(&mut backend).expect("relock suppressed"));
    assert_eq!(backend.lock_calls, 1);

    // 5. Direct local console activity call also suppresses relock; reset clears state.
    guard.reset();
    assert!(!guard.unlocked_by_quickmote);
    assert_eq!(guard.active_remote_sessions, 0);
    assert!(!guard.local_console_activity_detected);
    guard.record_quickmote_unlock();
    guard.record_local_console_activity();
    assert!(!guard.should_relock());
}

#[test]
fn all_capabilities_presets_roles_shared_folders_and_durations_round_trip() {
    assert_eq!(AccessCapability::ALL.len(), 25);
    for &cap in AccessCapability::ALL {
        let parsed = AccessCapability::parse(cap.as_str()).expect("capability parses");
        assert_eq!(parsed, cap);
    }

    // Strict role hierarchy: Guest ⊂ User ⊂ Administrator ⊂ Owner.
    let guest = Role::Guest.capability_ceiling();
    let user = Role::User.capability_ceiling();
    let admin = Role::Administrator.capability_ceiling();
    let owner = Role::Owner.capability_ceiling();
    assert!(guest.is_subset_of(&user) && guest != user);
    assert!(user.is_subset_of(&admin) && user != admin);
    assert!(admin.is_subset_of(&owner) && admin != owner);
    assert_eq!(owner.len(), 25);
    assert!(!guest.contains(AccessCapability::DesktopView));
    assert!(!user.contains(AccessCapability::AdminSessions));
    assert!(admin.contains(AccessCapability::AdminSessions));
    assert!(!admin.contains(AccessCapability::RemoteAuth));
    assert!(owner.contains(AccessCapability::RemoteAuth));

    let guard = TempDirGuard::new("full-round-trip");
    let path = guard.path().join("access-policy.json");
    let mut trust = InMemoryTrustStore::new();
    let mut store = FileAccessPolicyStore::open(&path).expect("open store");

    let dev = paired_device(
        "dev-dated",
        "Dated Peer",
        b"dated-peer-cert",
        DevicePermissions::empty(),
    );
    let fp = dev.fingerprint;
    trust.upsert_device(dev).expect("trust dated peer");

    let caps = PermissionPreset::AppsOnly
        .default_capabilities()
        .with(AccessCapability::SharedFoldersRo);
    let policy = PeerAccessPolicy {
        device_id: "dev-dated".to_string(),
        person_id: None,
        role: Role::Guest,
        preset: PermissionPreset::AppsOnly,
        collection: DeviceCollectionKind::SharedWithMe,
        capabilities: caps,
        allowed_app_ids: Vec::new(),
        shared_folders: vec![
            SharedFolderGrant {
                id: "ro-active".to_string(),
                host_path: "/srv/ro-active".to_string(),
                read_write: false,
                expires_at_secs: Some(2_000),
            },
            SharedFolderGrant {
                id: "ro-expired".to_string(),
                host_path: "/srv/ro-expired".to_string(),
                read_write: false,
                expires_at_secs: Some(1_000),
            },
            SharedFolderGrant {
                id: "rw-ungranted".to_string(),
                host_path: "/srv/rw".to_string(),
                read_write: true,
                expires_at_secs: None,
            },
        ],
        duration: GrantDuration::Dated {
            expires_at_secs: 3_000,
        },
        blocked: false,
        revoked: false,
    };
    store.upsert_policy(policy).expect("persist policy");

    let reopened = FileAccessPolicyStore::open(&path).expect("reopen policy store");
    let auth = reopened
        .authorize_session_v2(&trust, &fp, RequestedSessionKind::AppsCatalog, None, 1_500)
        .expect("dated policy authorized before expiry");
    // Only the active RO folder is exposed (expired RO and ungranted RW are filtered out).
    assert_eq!(auth.active_shared_folders.len(), 1);
    assert_eq!(auth.active_shared_folders[0].id, "ro-active");

    // Denied at exact Dated expiration timestamp.
    assert!(matches!(
        reopened.authorize_session_v2(&trust, &fp, RequestedSessionKind::AppsCatalog, None, 3_000),
        Err(MvpError::Unauthorized(_))
    ));
}

#[test]
fn concurrent_file_access_policy_store_writes_never_lose_revocations() {
    let guard = TempDirGuard::new("policy-concurrency");
    let path = guard.path().join("access-policy.json");

    {
        let mut init = FileAccessPolicyStore::open(&path).expect("init policy store");
        for idx in 0..6 {
            init.upsert_policy(PeerAccessPolicy {
                device_id: format!("p-{idx}"),
                person_id: None,
                role: Role::User,
                preset: PermissionPreset::AppsOnly,
                collection: DeviceCollectionKind::SharedWithMe,
                capabilities: PermissionPreset::AppsOnly.default_capabilities(),
                allowed_app_ids: Vec::new(),
                shared_folders: Vec::new(),
                duration: GrantDuration::Permanent,
                blocked: false,
                revoked: false,
            })
            .expect("seed policy");
        }
    }

    let barrier = Arc::new(Barrier::new(3));
    let mut threads = Vec::new();

    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        threads.push(thread::spawn(move || {
            let mut store = FileAccessPolicyStore::open(&p).expect("open t0");
            b.wait();
            for idx in [0, 2, 4] {
                store.revoke_device(&format!("p-{idx}")).expect("revoke");
            }
        }));
    }
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        threads.push(thread::spawn(move || {
            let mut store = FileAccessPolicyStore::open(&p).expect("open t1");
            b.wait();
            for idx in [1, 3, 5] {
                store
                    .block_device(&format!("p-{idx}"), true)
                    .expect("block");
            }
        }));
    }
    {
        let p = path.clone();
        let b = Arc::clone(&barrier);
        threads.push(thread::spawn(move || {
            let mut store = FileAccessPolicyStore::open(&p).expect("open t2");
            b.wait();
            store
                .upsert_group(DeviceGroup {
                    group_id: "g-concurrent".to_string(),
                    name: "Concurrent Group".to_string(),
                    icon: None,
                    member_device_ids: vec!["p-0".to_string()],
                })
                .expect("upsert group");
        }));
    }

    for t in threads {
        t.join().expect("thread finished");
    }

    let final_store = FileAccessPolicyStore::open(&path).expect("reopen final");
    for idx in [0, 2, 4] {
        assert!(
            final_store
                .get_policy(&format!("p-{idx}"))
                .expect("exists")
                .revoked,
            "revocation for p-{idx} must never be lost"
        );
    }
    for idx in [1, 3, 5] {
        assert!(
            final_store
                .get_policy(&format!("p-{idx}"))
                .expect("exists")
                .blocked,
            "block flag for p-{idx} must never be lost"
        );
    }
    assert!(final_store.get_group("g-concurrent").is_some());
}
