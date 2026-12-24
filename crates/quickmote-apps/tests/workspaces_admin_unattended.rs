//! Integration tests for workspaces, live handoff, instant revocation cutoff, guest boundaries,
//! trust cleanup ordering, P2P preference sync, lock/auth/wake coordination, audio, and peripherals.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_apps::admin_sync::{
    ActivityEventKind, CleanupStep, CleanupTargetState, CutoffSignalChannel, GuestBoundaryEnforcer,
    GuestSharingDecision, LiveRevocationCoordinator, LiveSessionBinding, PeerPreferenceSync,
    PreferenceCategory, PreferenceRecord, PreferenceSyncError, RevocationAction, RevocationScope,
    SessionAdminMetadata, SessionAdminRegistry, SessionAdminState, TrustCleanupCoordinator,
};
use quickmote_apps::contracts::{HostCapabilityMatrix, SurfaceId};
use quickmote_apps::unattended_peripherals::{
    AudioAndPeripheralManager, HostLockState, HostLockStateMonitor, HostPowerState,
    LanPeerCandidate, LocalMediaPeripheral, PendingOfflineLaunch, PipeWireAudioNode,
    RawTabletSample, RemoteAuthCoordinator, RemoteAuthError, VirtualPrintJob, WakeCoordinator,
    WakePolicy,
};
use quickmote_apps::workspaces::{
    HandoffStage, HandoffWindowGroup, HostPreflightSnapshot, IntentPreflightStatus,
    LiveHandoffCoordinator, PreflightAction, WorkspaceDefinition, WorkspaceLaunchIntent,
    WorkspacePreflight, WorkspaceStore,
};

fn make_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qm-apps-w3-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn workspace_crud_preflight_deduped_resumption_and_4_stage_live_handoff() {
    let mut store = WorkspaceStore::new();
    store.upsert(WorkspaceDefinition {
        workspace_id: "ws-dev".to_string(),
        name: "Daily Dev".to_string(),
        intents: vec![
            WorkspaceLaunchIntent {
                intent_id: "i-code".to_string(),
                host_device_id: "ubuntu-1".to_string(),
                app_id: "code".to_string(),
                project_shortcut_id: Some("sc-qm".to_string()),
                profile_name: None,
                device_unavailable_placeholder: false,
            },
            WorkspaceLaunchIntent {
                intent_id: "i-xcode".to_string(),
                host_device_id: "mac-1".to_string(),
                app_id: "com.apple.dt.Xcode".to_string(),
                project_shortcut_id: None,
                profile_name: None,
                device_unavailable_placeholder: false,
            },
        ],
        suppress_preflight_warning: false,
    });

    // Duplicate does not touch original or live windows
    let dup = store.duplicate("ws-dev", "Daily Dev Copy").unwrap();
    assert_ne!(dup.workspace_id, "ws-dev");
    assert_eq!(dup.intents.len(), 2);

    // Preflight summary: 1 ready host, 1 offline wake-eligible host
    let mut hosts = BTreeMap::new();
    hosts.insert(
        "ubuntu-1".to_string(),
        HostPreflightSnapshot {
            host_device_id: "ubuntu-1".to_string(),
            reachable: true,
            wake_eligible: false,
            permitted: true,
            installed_apps: BTreeSet::from(["code".to_string()]),
        },
    );
    hosts.insert(
        "mac-1".to_string(),
        HostPreflightSnapshot {
            host_device_id: "mac-1".to_string(),
            reachable: false,
            wake_eligible: true,
            permitted: true,
            installed_apps: BTreeSet::from(["com.apple.dt.Xcode".to_string()]),
        },
    );

    let mut preflight = WorkspacePreflight::new();
    let summary = preflight.evaluate(store.get("ws-dev").unwrap(), &hosts);
    assert_eq!(summary.ready_intents, vec!["i-code"]);
    assert_eq!(summary.wake_eligible_hosts, vec!["mac-1"]);
    assert_eq!(summary.waiting_placeholders, vec!["i-xcode"]);
    assert!(summary.should_show_warning);
    assert_eq!(
        summary.available_actions,
        vec![
            PreflightAction::LaunchAvailable,
            PreflightAction::WakeEligible,
            PreflightAction::Cancel,
        ]
    );
    assert_eq!(
        summary.intent_statuses["i-xcode"],
        IntentPreflightStatus::HostOfflineWakeEligible
    );

    // Deduped resumption when mac-1 comes back online
    assert_eq!(preflight.on_host_returned("mac-1"), vec!["i-xcode"]);
    assert!(preflight.on_host_returned("mac-1").is_empty());

    // Device removal turns intents into unavailable placeholders
    assert_eq!(store.mark_device_removed("mac-1"), 2);
    assert!(store.get("ws-dev").unwrap().intents[1].device_unavailable_placeholder);

    // 4-stage LiveHandoffCoordinator carrying parent+dialog groups, failure retention & idempotency
    let mut handoff = LiveHandoffCoordinator::new();
    let groups = vec![
        HandoffWindowGroup {
            host_device_id: "ubuntu-1".to_string(),
            parent_surface: SurfaceId(10),
            dialog_surfaces: vec![SurfaceId(11)],
        },
        HandoffWindowGroup {
            host_device_id: "mac-1".to_string(),
            parent_surface: SurfaceId(20),
            dialog_surfaces: vec![],
        },
    ];
    let rec = handoff.begin_handoff("ho-1", "laptop-a", "desktop-b", groups.clone());
    assert_eq!(rec.stage, HandoffStage::PrepareDestination);
    assert!(rec.source_retained);

    // Failure during PrepareDestination retains source cleanly
    let aborted = handoff.fail_target("ho-1", "decoder init failed").unwrap();
    assert_eq!(aborted.stage, HandoffStage::AbortedRetainingSource);
    assert!(aborted.source_retained);
    assert!(!aborted.destination_has_control);

    // Idempotent retry resumes cleanly through all 4 stages
    let retried = handoff.retry_aborted("ho-1").unwrap();
    assert_eq!(retried.stage, HandoffStage::PrepareDestination);
    // Duplicate begin_handoff with same ID is idempotent
    let idem = handoff.begin_handoff("ho-1", "laptop-a", "desktop-b", groups);
    assert_eq!(idem.stage, HandoffStage::PrepareDestination);

    let s2 = handoff.advance("ho-1").unwrap();
    assert_eq!(s2.stage, HandoffStage::ConfirmFirstFrame);
    assert!(s2.source_retained);
    let s3 = handoff.advance("ho-1").unwrap();
    assert_eq!(s3.stage, HandoffStage::AtomicControlTransfer);
    assert!(s3.destination_has_control);
    let s4 = handoff.advance("ho-1").unwrap();
    assert_eq!(s4.stage, HandoffStage::ReleaseSource);
    assert!(!s4.source_retained);
    let done = handoff.advance("ho-1").unwrap();
    assert_eq!(done.stage, HandoffStage::Completed);
    assert_eq!(done.window_groups[0].dialog_surfaces, vec![SurfaceId(11)]);
}

#[test]
fn live_revocation_cutoff_under_100ms_guest_boundaries_cleanup_ordering_and_p2p_sync() {
    // Sub-100ms live revocation with real generation file + Unix domain socket signal
    let tmp = make_temp_dir("revocation");
    let gen_file = tmp.join("cutoff.gen");
    let mut rev = LiveRevocationCoordinator::new();
    rev.add_signal_channel(CutoffSignalChannel::GenerationFile(gen_file.clone()));

    #[cfg(unix)]
    let sock_path = tmp.join("cutoff.sock");
    #[cfg(unix)]
    let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
    #[cfg(unix)]
    rev.add_signal_channel(CutoffSignalChannel::UnixSocket(sock_path.clone()));

    rev.register_session(LiveSessionBinding {
        session_id: "s-1".to_string(),
        owner_id: "bob".to_string(),
        device_id: "bob-laptop".to_string(),
        active: true,
    });
    rev.register_session(LiveSessionBinding {
        session_id: "s-2".to_string(),
        owner_id: "bob".to_string(),
        device_id: "bob-tablet".to_string(),
        active: true,
    });
    rev.register_session(LiveSessionBinding {
        session_id: "s-3".to_string(),
        owner_id: "alice".to_string(),
        device_id: "alice-mac".to_string(),
        active: true,
    });

    let receipt = rev.revoke(
        RevocationAction::Unpair,
        &RevocationScope::PersonWide {
            owner_id: "bob".to_string(),
        },
    );
    assert!(receipt.elapsed_us < 100_000, "cutoff exceeded 100ms");
    assert_eq!(receipt.terminated_sessions, vec!["s-1", "s-2"]);
    assert!(!rev.is_session_active("s-1"));
    assert!(!rev.is_session_active("s-2"));
    assert!(rev.is_session_active("s-3"));
    assert!(rev.is_revoked("bob", "bob-laptop"));
    assert_eq!(
        fs::read_to_string(&gen_file).unwrap(),
        format!("cutoff-gen:{}\n", receipt.generation)
    );

    #[cfg(unix)]
    {
        let (mut stream, _) = listener.accept().expect("accept cutoff signal");
        let mut msg = String::new();
        stream.read_to_string(&mut msg).unwrap();
        assert_eq!(msg, format!("cutoff-gen:{}\n", receipt.generation));
    }

    // GuestBoundaryEnforcer: allowed on Ubuntu nested Wayland, refused cleanly on macOS Aqua
    let allowed = BTreeSet::from(["code".to_string()]);
    let linux_guest = GuestBoundaryEnforcer::new(
        HostCapabilityMatrix::ubuntu_gnome_wayland(),
        allowed.clone(),
    );
    assert!(matches!(
        linux_guest.evaluate_guest_access("code"),
        GuestSharingDecision::AllowedIsolated { .. }
    ));
    assert_eq!(
        linux_guest.evaluate_guest_access("terminal"),
        GuestSharingDecision::RefusedAppOutsideBoundary("terminal".to_string())
    );

    let mac_guest = GuestBoundaryEnforcer::new(HostCapabilityMatrix::macos(14, 5), allowed);
    assert!(matches!(
        mac_guest.evaluate_guest_access("code"),
        GuestSharingDecision::RefusedLimitedHost(ref msg)
        if !msg.en.is_empty() && !msg.pl.is_empty()
    ));

    // TrustCleanupCoordinator: grants revoked FIRST, managed items purged, recovery & placeholders preserved
    let mut target_state = CleanupTargetState {
        active_grants: BTreeSet::from(["grant-1".to_string()]),
        catalog_and_thumbnails: vec!["code".to_string(), "thumb-1".to_string()],
        published_shortcuts: vec!["sc-1".to_string()],
        shared_folder_mappings: vec!["sh-1".to_string()],
        temp_transfers: vec!["part-1".to_string()],
        owner_pending_recovery_copies: vec!["notes.md.conflict-rev2".to_string()],
        workspace_placeholders: vec!["ws-dev:mac-1".to_string()],
    };
    let steps = TrustCleanupCoordinator::new().execute_cleanup("bob-laptop", &mut target_state);
    assert!(matches!(steps[0], CleanupStep::GrantsRevoked { .. }));
    assert!(target_state.active_grants.is_empty());
    assert!(target_state.catalog_and_thumbnails.is_empty());
    assert!(target_state.published_shortcuts.is_empty());
    assert!(target_state.shared_folder_mappings.is_empty());
    assert!(target_state.temp_transfers.is_empty());
    assert_eq!(
        target_state.owner_pending_recovery_copies,
        vec!["notes.md.conflict-rev2"]
    );
    assert_eq!(target_state.workspace_placeholders, vec!["ws-dev:mac-1"]);

    // SessionAdminRegistry: metadata-only & separate retain/suspend/terminate
    let mut admin = SessionAdminRegistry::new();
    admin.register(SessionAdminMetadata {
        session_id: "s-10".to_string(),
        owner_id: "alice".to_string(),
        device_id: "dev-1".to_string(),
        started_at_ms: 100,
        expires_at_ms: None,
        state: SessionAdminState::Active,
    });
    assert!(admin.retain("s-10", 5000, 200));
    assert_eq!(
        admin.get("s-10").unwrap().state,
        SessionAdminState::Retained
    );
    assert!(admin.suspend("s-10", 300));
    assert_eq!(
        admin.get("s-10").unwrap().state,
        SessionAdminState::Suspended
    );
    assert!(admin.terminate("s-10", 400));
    assert_eq!(
        admin.get("s-10").unwrap().state,
        SessionAdminState::Terminated
    );
    assert_eq!(admin.history().len(), 4);
    assert_eq!(
        admin.history()[3].1.kind,
        ActivityEventKind::SessionTerminated
    );

    // PeerPreferenceSync: gated off in Desktop-only mode, allowlist enforced, deterministic LWW
    let mut desktop_sync = PeerPreferenceSync::new(false);
    assert_eq!(
        desktop_sync.apply_remote_record(PreferenceRecord {
            category: PreferenceCategory::PinnedApp,
            key: "code".to_string(),
            value: "true".to_string(),
            updated_at_ms: 10,
            origin_peer_id: "peer-a".to_string(),
        }),
        Err(PreferenceSyncError::DisabledInDesktopOnlyMode)
    );
    assert!(desktop_sync.export_syncable().is_empty());

    let mut apps_sync = PeerPreferenceSync::new(true);
    for forbidden in [
        PreferenceCategory::LocalLayout,
        PreferenceCategory::KeyboardProfile,
        PreferenceCategory::QualitySetting,
        PreferenceCategory::TrustDecision,
        PreferenceCategory::History,
    ] {
        assert_eq!(
            apps_sync.apply_remote_record(PreferenceRecord {
                category: forbidden,
                key: "k".to_string(),
                value: "v".to_string(),
                updated_at_ms: 10,
                origin_peer_id: "peer-a".to_string(),
            }),
            Err(PreferenceSyncError::CategoryNotSyncable)
        );
    }

    // LWW deterministic tie-break on identical timestamp (`peer-b` > `peer-a`)
    assert!(apps_sync
        .apply_remote_record(PreferenceRecord {
            category: PreferenceCategory::WorkspaceIntent,
            key: "ws-1".to_string(),
            value: "from-a".to_string(),
            updated_at_ms: 500,
            origin_peer_id: "peer-a".to_string(),
        })
        .unwrap());
    assert!(apps_sync
        .apply_remote_record(PreferenceRecord {
            category: PreferenceCategory::WorkspaceIntent,
            key: "ws-1".to_string(),
            value: "from-b".to_string(),
            updated_at_ms: 500,
            origin_peer_id: "peer-b".to_string(),
        })
        .unwrap());
    assert_eq!(
        apps_sync
            .get(PreferenceCategory::WorkspaceIntent, "ws-1")
            .unwrap()
            .value,
        "from-b"
    );

    apps_sync.revoke_peer("peer-bad");
    assert_eq!(
        apps_sync.apply_remote_record(PreferenceRecord {
            category: PreferenceCategory::Favorite,
            key: "code".to_string(),
            value: "true".to_string(),
            updated_at_ms: 999,
            origin_peer_id: "peer-bad".to_string(),
        }),
        Err(PreferenceSyncError::RevokedPeerRejected)
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn unattended_lock_auth_wake_per_app_audio_and_peripherals() {
    // macOS CGSessionCopyCurrentDictionary & Linux loginctl/ScreenSaver parsing
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session(
            "{\n  CGSSessionScreenIsLocked = 1;\n  kCGSessionOnConsoleKey = 1;\n}"
        ),
        HostLockState::LockedDesktop
    );
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session(
            "{\n  CGSSessionScreenIsLocked = 0;\n  kCGSessionOnConsoleKey = 1;\n}"
        ),
        HostLockState::ActiveUnlocked
    );
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session(""),
        HostLockState::NoSession
    );
    assert_eq!(
        HostLockStateMonitor::parse_macos_cg_session("FileVault preboot prompt"),
        HostLockState::PrebootUnavailable
    );

    assert_eq!(
        HostLockStateMonitor::parse_linux_session_state(
            "Active=yes\nLockedHint=no\nState=active\n",
            Some("boolean false")
        ),
        HostLockState::ActiveUnlocked
    );
    assert_eq!(
        HostLockStateMonitor::parse_linux_session_state(
            "Active=yes\nLockedHint=no\nState=active\n",
            Some("boolean true")
        ),
        HostLockState::LockedDesktop
    );
    assert!(HostLockStateMonitor::should_redact_frames(
        HostLockState::LockedDesktop
    ));
    assert!(!HostLockStateMonitor::should_redact_frames(
        HostLockState::ActiveUnlocked
    ));
    assert_eq!(
        HostLockStateMonitor::classify_power_state(false, false),
        HostPowerState::OfflineUnreachable
    );
    assert_eq!(
        HostLockStateMonitor::classify_power_state(false, true),
        HostPowerState::PoweredOff
    );

    // RemoteAuthCoordinator: redacted auth disables logging, global switch & Limited lock unlock
    let mut auth = RemoteAuthCoordinator::new(&HostCapabilityMatrix::macos(14, 5));
    assert!(auth.unlock_capability().is_limited());
    assert!(matches!(
        auth.request_lock_screen_unlock(),
        Err(RemoteAuthError::UnlockLimited(_))
    ));
    let redacted = auth.begin_redacted_auth().unwrap();
    assert!(redacted.active);
    assert!(!redacted.keystroke_logging_enabled);
    assert!(!redacted.pipe_logging_enabled);
    assert!(!redacted.telemetry_logging_enabled);

    auth.set_globally_enabled(false);
    assert_eq!(
        auth.begin_redacted_auth(),
        Err(RemoteAuthError::GloballyDisabled)
    );

    // WakeCoordinator: default Ask, LAN WoL relay, at-most-once recovery, zero idle probes in Desktop-only
    let mut wake = WakeCoordinator::new(2);
    assert_eq!(wake.device_policy("mac-1"), WakePolicy::Ask);
    wake.set_device_policy("mac-1", WakePolicy::Automatic);
    assert_eq!(wake.device_policy("mac-1"), WakePolicy::Automatic);

    let peers = vec![
        LanPeerCandidate {
            device_id: "mac-1".to_string(),
            paired: true,
            online: false,
            subnet_id: "192.168.1.0/24".to_string(),
        },
        LanPeerCandidate {
            device_id: "unpaired-box".to_string(),
            paired: false,
            online: true,
            subnet_id: "192.168.1.0/24".to_string(),
        },
        LanPeerCandidate {
            device_id: "ubuntu-relay".to_string(),
            paired: true,
            online: true,
            subnet_id: "192.168.1.0/24".to_string(),
        },
    ];
    assert_eq!(
        WakeCoordinator::select_wol_relay("mac-1", "192.168.1.0/24", &peers)
            .unwrap()
            .device_id,
        "ubuntu-relay"
    );

    assert!(wake.queue_offline_launch(PendingOfflineLaunch {
        queue_id: "q-1".to_string(),
        host_device_id: "mac-1".to_string(),
        app_id: "code".to_string(),
        expires_at_ms: 5000,
        consumed: false,
    }));
    assert!(wake.queue_offline_launch(PendingOfflineLaunch {
        queue_id: "q-2".to_string(),
        host_device_id: "mac-1".to_string(),
        app_id: "firefox".to_string(),
        expires_at_ms: 5000,
        consumed: false,
    }));
    // Bounded queue rejects 3rd active item
    assert!(!wake.queue_offline_launch(PendingOfflineLaunch {
        queue_id: "q-3".to_string(),
        host_device_id: "mac-1".to_string(),
        app_id: "gimp".to_string(),
        expires_at_ms: 5000,
        consumed: false,
    }));
    // Zero idle probes in Desktop-only mode
    assert!(wake.idle_probe_targets(false, 1000).is_empty());
    assert_eq!(wake.idle_probe_targets(true, 1000), vec!["mac-1"]);

    assert!(wake.cancel_offline_launch("q-2"));
    let fired = wake.on_host_recovered("mac-1", 2000);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].queue_id, "q-1");
    // At-most-once guarantee on subsequent recovery notifications
    assert!(wake.on_host_recovered("mac-1", 2100).is_empty());

    // AudioAndPeripheralManager
    let mac13_audio = AudioAndPeripheralManager::new(HostCapabilityMatrix::macos(13, 6), 10_000);
    assert!(!mac13_audio.can_select_per_app_audio());
    assert!(mac13_audio.usb_forwarding_capability().is_limited());

    let mut linux_periph =
        AudioAndPeripheralManager::new(HostCapabilityMatrix::ubuntu_gnome_wayland(), 10_000);
    assert!(linux_periph.can_select_per_app_audio());
    assert!(linux_periph.usb_forwarding_capability().is_limited());

    let nodes = vec![
        PipeWireAudioNode {
            node_id: 101,
            process_id: 500,
            cgroup_path: Some("/user.slice/app-code.scope".to_string()),
        },
        PipeWireAudioNode {
            node_id: 102,
            process_id: 501, // helper renderer PID matched via cgroup!
            cgroup_path: Some("/user.slice/app-code.scope/helper".to_string()),
        },
        PipeWireAudioNode {
            node_id: 200,
            process_id: 999,
            cgroup_path: Some("/user.slice/app-other.scope".to_string()),
        },
    ];
    let matched = AudioAndPeripheralManager::match_linux_pipewire_nodes(
        &nodes,
        &BTreeSet::from([500]),
        Some("/user.slice/app-code.scope"),
    );
    assert_eq!(matched, vec![101, 102]);

    // Explicit consent required for mic/camera + live activity indicator
    assert!(!linux_periph.start_media_forwarding(LocalMediaPeripheral::Microphone));
    linux_periph.grant_media_consent(LocalMediaPeripheral::Microphone);
    assert!(linux_periph.start_media_forwarding(LocalMediaPeripheral::Microphone));
    assert!(linux_periph
        .active_media_indicators()
        .contains(&LocalMediaPeripheral::Microphone));
    linux_periph.revoke_media_consent(LocalMediaPeripheral::Microphone);
    assert!(linux_periph.active_media_indicators().is_empty());

    // Virtual printer sink & drawing tablet transform
    assert!(linux_periph.submit_print_job(VirtualPrintJob {
        job_id: "pj-1".to_string(),
        pdf_bytes: 4096,
        pages: 2,
    }));
    assert!(!linux_periph.submit_print_job(VirtualPrintJob {
        job_id: "pj-too-big".to_string(),
        pdf_bytes: 50_000,
        pages: 10,
    }));
    let sample = AudioAndPeripheralManager::transform_tablet_sample(
        RawTabletSample {
            x: 100.0,
            y: 50.0,
            pressure: 1.5,
            tilt_x: 120.0,
            tilt_y: -15.0,
        },
        2.0,
        2.0,
    );
    assert_eq!(sample.host_x, 200.0);
    assert_eq!(sample.host_y, 100.0);
    assert_eq!(sample.pressure, 1.0);
    assert_eq!(sample.tilt_x, 90.0);
    assert_eq!(sample.tilt_y, -15.0);
}
