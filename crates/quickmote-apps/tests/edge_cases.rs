//! Additional edge-case integration tests across all Seamless Apps modules.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use quickmote_apps::admin_sync::{
    LiveRevocationCoordinator, LiveSessionBinding, RevocationAction, RevocationScope,
};
use quickmote_apps::contracts::{GeometryEpoch, HostCapabilityMatrix, SurfaceId};
use quickmote_apps::input_clipboard::{
    ClipboardError, ClipboardFormat, ClipboardIsolationEngine, InputDropReason, InputEventKind,
    Modifiers, ReleaseTrigger, RoutedInputEvent, ShortcutAction, ShortcutChord, ShortcutContext,
    ShortcutTranslator, WindowInputRouter,
};
use quickmote_apps::layout_os::{
    IncomingNotification, LauncherIndexingMode, LauncherPublisher, LauncherShortcutSpec,
    LauncherTargetKind, NotificationDecision, ScopedNotificationRouter, SessionUrlRouter,
    UrlRoutingTarget,
};
use quickmote_apps::scheduler::{GlobalWindowAbr, PowerPolicy, WindowStreamMetrics};
use quickmote_apps::sessions::{
    NestedWaylandCompositor, SingleInstanceAppKind, UbuntuNestedWaylandAdapter,
};
use quickmote_apps::transfers::{
    OpenWithCommitOutcome, OpenWithMode, RemoteOpenWithSession, TransferDirection, TransferError,
    TransferGrant, TransferManager,
};
use quickmote_apps::unattended_peripherals::{
    HostLockState, HostLockStateMonitor, PendingOfflineLaunch, WakeCoordinator,
};
use quickmote_apps::workspaces::{
    HostPreflightSnapshot, IntentPreflightStatus, WorkspaceDefinition, WorkspaceLaunchIntent,
    WorkspacePreflight,
};

#[test]
fn cage_compositor_and_chromium_single_instance_flags() {
    let adapter = UbuntuNestedWaylandAdapter::new(
        NestedWaylandCompositor::Cage,
        "/run/user/1000",
        "/tmp/qm-prof",
    );
    assert_eq!(
        UbuntuNestedWaylandAdapter::classify_app("chromium", "/usr/bin/chromium-browser"),
        SingleInstanceAppKind::Chromium
    );
    let plan = adapter.build_launch_plan(
        "s-42",
        "chromium",
        "/usr/bin/chromium-browser",
        &["--incognito".to_string()],
    );
    assert_eq!(plan.compositor_cmd, "cage");
    assert!(plan.dbus_run_session);
    assert!(plan
        .launch_args
        .iter()
        .any(|a| a.starts_with("--user-data-dir=")));
    assert!(plan.launch_args.contains(&"--incognito".to_string()));
}

#[test]
fn abr_power_policy_scales_battery_below_auto_and_performance_above_auto() {
    let windows = vec![WindowStreamMetrics {
        surface_id: SurfaceId(1),
        visible: true,
        minimized: false,
        occluded: false,
        active: true,
        motion_score: 0.6,
        area_px: 1920 * 1080,
        target_fps: 60,
    }];
    let bat = GlobalWindowAbr::new(PowerPolicy::Battery).allocate_bitrates(8_000_000, &windows);
    let auto = GlobalWindowAbr::new(PowerPolicy::Auto).allocate_bitrates(8_000_000, &windows);
    let perf =
        GlobalWindowAbr::new(PowerPolicy::Performance).allocate_bitrates(8_000_000, &windows);
    assert!(bat[&SurfaceId(1)] < auto[&SurfaceId(1)]);
    assert!(perf[&SurfaceId(1)] > auto[&SurfaceId(1)]);
}

#[test]
fn input_router_rejects_geometry_mismatch_view_only_and_releases_on_revocation() {
    let mut router = WindowInputRouter::new(false);
    router.register_surface(SurfaceId(1), GeometryEpoch(4), false);
    router.register_surface(SurfaceId(2), GeometryEpoch(1), true);
    let _ = router.set_focus(Some(SurfaceId(1)));
    let fgen = router.focus_generation();

    // Geometry epoch mismatch rejected
    assert_eq!(
        router.route(&RoutedInputEvent {
            surface_id: SurfaceId(1),
            geometry_epoch: GeometryEpoch(3),
            focus_generation: fgen,
            kind: InputEventKind::KeyDown { keycode: 10 },
        }),
        Err(InputDropReason::GeometryEpochMismatch)
    );

    router
        .route(&RoutedInputEvent {
            surface_id: SurfaceId(1),
            geometry_epoch: GeometryEpoch(4),
            focus_generation: fgen,
            kind: InputEventKind::KeyDown { keycode: 10 },
        })
        .unwrap();
    let released = router.release_all_held(ReleaseTrigger::Revocation);
    assert_eq!(released, vec![InputEventKind::KeyUp { keycode: 10 }]);
    // Surface detached after revocation
    assert_eq!(
        router.route(&RoutedInputEvent {
            surface_id: SurfaceId(1),
            geometry_epoch: GeometryEpoch(4),
            focus_generation: fgen,
            kind: InputEventKind::KeyDown { keycode: 11 },
        }),
        Err(InputDropReason::SurfaceNotActive)
    );

    // View-only surface rejects input
    let _ = router.set_focus(Some(SurfaceId(2)));
    assert_eq!(
        router.route(&RoutedInputEvent {
            surface_id: SurfaceId(2),
            geometry_epoch: GeometryEpoch(1),
            focus_generation: router.focus_generation(),
            kind: InputEventKind::PointerMove { x: 1.0, y: 2.0 },
        }),
        Err(InputDropReason::ViewOnly)
    );
}

#[test]
fn shortcut_translator_local_launcher_switcher_and_clipboard_payload_limit() {
    let translator = ShortcutTranslator::new();
    let ctx = ShortcutContext {
        viewer_is_macos: false,
        target_is_terminal: false,
        input_capture_active: true,
        view_only: false,
        game_mode_active: false,
    };
    assert_eq!(
        translator.translate(
            &ShortcutChord {
                key: "space".to_string(),
                modifiers: Modifiers {
                    ctrl: true,
                    left_alt: true,
                    ..Modifiers::default()
                },
            },
            ctx
        ),
        ShortcutAction::LocalAppLauncher
    );
    assert_eq!(
        translator.translate(
            &ShortcutChord {
                key: "tab".to_string(),
                modifiers: Modifiers {
                    ctrl: true,
                    left_alt: true,
                    ..Modifiers::default()
                },
            },
            ctx
        ),
        ShortcutAction::LocalQuickmoteSwitcher
    );

    let mut clip =
        ClipboardIsolationEngine::for_capability(&HostCapabilityMatrix::ubuntu_gnome_wayland());
    clip.set_max_payload_bytes(128);
    assert_eq!(
        clip.accept_remote_update(1, ClipboardFormat::PlainUtf8, 256, false, false),
        Err(ClipboardError::PayloadTooLarge)
    );
}

#[test]
fn launcher_all_target_kinds_url_overrides_and_dnd_notifications() {
    let mut pubr = LauncherPublisher::new();
    pubr.set_indexing_mode(LauncherIndexingMode::All);

    let targets = [
        (
            "t1",
            LauncherTargetKind::TerminalDir {
                app_id: "kitty".to_string(),
                dir_label: "backend".to_string(),
            },
        ),
        (
            "t2",
            LauncherTargetKind::Profile {
                app_id: "firefox".to_string(),
                profile_name: "work".to_string(),
            },
        ),
        (
            "t3",
            LauncherTargetKind::ExactLiveTarget {
                surface_id: SurfaceId(77),
            },
        ),
    ];
    for (id, target) in targets {
        pubr.publish(LauncherShortcutSpec {
            shortcut_id: id.to_string(),
            host_device_id: "ubuntu-1".to_string(),
            display_name: format!("Item {id}"),
            target,
            is_favorite: false,
            opted_in: true,
        })
        .unwrap();
        assert!(pubr.render_linux_desktop_entry(id).is_some());
        assert!(pubr.render_macos_manifest(id).is_some());
    }

    let mut urls = SessionUrlRouter::new();
    urls.set_app_override("slack", UrlRoutingTarget::SpecificHost("mac-1".to_string()));
    assert_eq!(
        urls.route("https://example.org/doc", "ubuntu-1", "slack")
            .unwrap(),
        UrlRoutingTarget::SpecificHost("mac-1".to_string())
    );
    urls.clear_hops();
    assert_eq!(
        urls.route("https://example.org/doc", "ubuntu-1", "slack")
            .unwrap(),
        UrlRoutingTarget::SpecificHost("mac-1".to_string())
    );

    let mut notif =
        ScopedNotificationRouter::new(&HostCapabilityMatrix::ubuntu_gnome_wayland(), 1000);
    notif.set_dnd(true);
    assert_eq!(
        notif.route(&IncomingNotification {
            host_device_id: "ubuntu-1".to_string(),
            app_id: "mail".to_string(),
            target_surface_id: SurfaceId(1),
            dedup_key: "k1".to_string(),
            title: "Hi".to_string(),
            body: "Body".to_string(),
            timestamp_ms: 100,
        }),
        NotificationDecision::SuppressedDnd
    );
}

#[test]
fn transfer_limits_cancel_cleanup_and_open_with_edit_copy() {
    let mut xfer = TransferManager::new(PathBuf::from("/tmp/qm-test-stage"), 500);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let root =
            std::env::temp_dir().join(format!("qm-dangling-symlink-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dangling_file = root.join("escape-file");
        symlink("/nonexistent-outside-root/secret.txt", &dangling_file).unwrap();
        let err =
            quickmote_apps::transfers::PathSanitizer::verify_confined_within(&root, &dangling_file);
        assert!(err.is_err(), "dangling symlink must be rejected");
        let nested_via_dangling = root.join("escape-dir/sub/file.txt");
        symlink("/nonexistent-outside-root", root.join("escape-dir")).unwrap();
        let err2 = quickmote_apps::transfers::PathSanitizer::verify_confined_within(
            &root,
            &nested_via_dangling,
        );
        assert!(
            err2.is_err(),
            "nested path through dangling symlink must be rejected"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
    xfer.upsert_grant(TransferGrant {
        owner_id: "alice".to_string(),
        host_device_id: "ubuntu-1".to_string(),
        allow_upload: true,
        allow_download: false,
        max_bytes: 500,
        revoked: false,
    });
    assert_eq!(
        xfer.start_transfer(
            "alice",
            "ubuntu-1",
            TransferDirection::Download,
            "file.bin",
            100
        ),
        Err(TransferError::GrantDenied)
    );
    assert!(matches!(
        xfer.start_transfer(
            "alice",
            "ubuntu-1",
            TransferDirection::Upload,
            "big.bin",
            900
        ),
        Err(TransferError::LimitExceeded { .. })
    ));

    let rec = xfer
        .start_transfer("alice", "ubuntu-1", TransferDirection::Upload, "ok.bin", 10)
        .unwrap();
    xfer.write_chunk(&rec.transfer_id, b"12345").unwrap();
    assert!(matches!(
        xfer.write_chunk(&rec.transfer_id, b"678901"),
        Err(TransferError::LimitExceeded { .. })
    ));
    xfer.cancel_transfer(&rec.transfer_id).unwrap();
    assert!(!xfer.has_staged_data(&rec.transfer_id));

    let mut copy_sess = RemoteOpenWithSession::new(
        PathBuf::from("/tmp/staged/spec.txt"),
        "spec.txt",
        OpenWithMode::EditCopy,
        1,
        b"orig".to_vec(),
        1,
    );
    copy_sess.observe_local_save(b"edited-copy".to_vec(), 2);
    assert_eq!(
        copy_sess.commit_to_remote(9, b"remote-changed", None),
        OpenWithCommitOutcome::SavedAsCopy {
            copy_bytes: b"edited-copy".to_vec()
        }
    );
    assert!(copy_sess.is_marked_saved());
}

#[test]
fn preflight_warning_suppression_single_device_disconnect_and_expired_offline_launch() {
    let ws = WorkspaceDefinition {
        workspace_id: "ws-1".to_string(),
        name: "Silent".to_string(),
        intents: vec![WorkspaceLaunchIntent {
            intent_id: "i1".to_string(),
            host_device_id: "ubuntu-1".to_string(),
            app_id: "missing-app".to_string(),
            project_shortcut_id: None,
            profile_name: None,
            device_unavailable_placeholder: false,
        }],
        suppress_preflight_warning: true,
    };
    let mut hosts = BTreeMap::new();
    hosts.insert(
        "ubuntu-1".to_string(),
        HostPreflightSnapshot {
            host_device_id: "ubuntu-1".to_string(),
            reachable: true,
            wake_eligible: false,
            permitted: true,
            installed_apps: BTreeSet::new(),
        },
    );
    let mut preflight = WorkspacePreflight::new();
    let summary = preflight.evaluate(&ws, &hosts);
    assert_eq!(
        summary.intent_statuses["i1"],
        IntentPreflightStatus::MissingApp
    );
    assert!(!summary.should_show_warning);

    // Single-device Disconnect terminates session without blocking future connections
    let mut rev = LiveRevocationCoordinator::new();
    rev.register_session(LiveSessionBinding {
        session_id: "s-dev1".to_string(),
        owner_id: "alice".to_string(),
        device_id: "dev-1".to_string(),
        active: true,
    });
    rev.register_session(LiveSessionBinding {
        session_id: "s-dev2".to_string(),
        owner_id: "alice".to_string(),
        device_id: "dev-2".to_string(),
        active: true,
    });
    let receipt = rev.revoke(
        RevocationAction::Disconnect,
        &RevocationScope::SingleDevice {
            device_id: "dev-1".to_string(),
        },
    );
    assert_eq!(receipt.terminated_sessions, vec!["s-dev1"]);
    assert!(rev.is_session_active("s-dev2"));
    assert!(!rev.is_revoked("alice", "dev-1"));

    // Expired offline launch does not execute on late recovery
    let mut wake = WakeCoordinator::new(4);
    assert!(wake.queue_offline_launch(PendingOfflineLaunch {
        queue_id: "expired-1".to_string(),
        host_device_id: "mac-1".to_string(),
        app_id: "code".to_string(),
        expires_at_ms: 1000,
        consumed: false,
    }));
    assert!(wake.on_host_recovered("mac-1", 2000).is_empty());

    // Linux loginctl closing & unknown states
    assert_eq!(
        HostLockStateMonitor::parse_linux_session_state("Active=no\nState=closing\n", None),
        HostLockState::NoSession
    );
    assert_eq!(
        HostLockStateMonitor::parse_linux_session_state("Unrecognized=foo\n", None),
        HostLockState::Unknown
    );
}
