//! Integration tests for multi-window scheduler, hardware encoder pool, single-authority resize,
//! window input/clipboard/Game Mode isolation, monitor layouts, OS integration, and file transfers.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_apps::contracts::{
    CapabilitySupport, GeometryEpoch, HostCapabilityMatrix, SurfaceId, WindowBounds,
};
use quickmote_apps::input_clipboard::{
    ClipboardError, ClipboardFormat, ClipboardIsolationEngine, ClipboardMode, ClipboardRights,
    GameModeController, InputDropReason, InputEventKind, Modifiers, ReleaseTrigger,
    RoutedInputEvent, ShortcutAction, ShortcutChord, ShortcutContext, ShortcutTranslator,
    StreamProfileSnapshot, WindowInputRouter, RELATIVE_MOUSE_CHANNEL,
};
use quickmote_apps::layout_os::{
    IncomingNotification, LauncherIndexingMode, LauncherPublishError, LauncherPublisher,
    LauncherShortcutSpec, LauncherTargetKind, MonitorLayoutStore, MonitorRect, MonitorTopology,
    NotificationDecision, SavedWindowLayout, ScopedNotificationRouter, SessionUrlRouter,
    TileFractions, UrlRouteError, UrlRoutingTarget, WindowPresentationState,
};
use quickmote_apps::scheduler::{
    AggregateDiagnosticsSnapshot, EncoderAllocationMode, GlobalWindowAbr, HardwareEncoderPool,
    PowerPolicy, PriorityDatagramScheduler, ResizeConstraints, ScheduledDatagram,
    SingleAuthorityResizer, StaggeredIdrScheduler, TrafficClass, WindowDiagnosticsSnapshot,
    WindowStreamMetrics, WindowStreamState,
};
use quickmote_apps::transfers::{
    ConflictResolutionPolicy, OpenWithCommitOutcome, OpenWithMode, PathSanitizeError,
    PathSanitizer, RemoteOpenWithSession, SharedFolderAccess, SharedFolderError,
    SharedFolderManager, SharedFolderShare, TransferDirection, TransferError, TransferGrant,
    TransferManager,
};
use quickmote_media::Codec;

fn make_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qm-apps-w2-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn priority_scheduler_hardware_pool_abr_staggered_idr_resizer_and_diagnostics() {
    // PriorityDatagramScheduler ordering & bulk loss isolation
    let mut sched = PriorityDatagramScheduler::new(20_000_000, 10_000_000);
    for (id, class) in [
        (1, TrafficClass::BulkTransfer),
        (2, TrafficClass::Passive),
        (3, TrafficClass::VisibleMotion),
        (4, TrafficClass::ActiveWindow),
        (5, TrafficClass::Audio),
        (6, TrafficClass::PointerRelative),
    ] {
        sched.enqueue(ScheduledDatagram {
            class,
            surface_id: Some(SurfaceId(1)),
            bytes: 1200,
            packet_id: id,
        });
    }
    sched.report_bulk_loss(80);
    assert_eq!(sched.video_pacing_bps(), 20_000_000);
    assert_eq!(sched.effective_bulk_pacing_bps(), 2_000_000);

    let dequeued: Vec<TrafficClass> = (0..6)
        .map(|_| sched.dequeue_next().unwrap().class)
        .collect();
    assert_eq!(
        dequeued,
        vec![
            TrafficClass::PointerRelative,
            TrafficClass::Audio,
            TrafficClass::ActiveWindow,
            TrafficClass::VisibleMotion,
            TrafficClass::Passive,
            TrafficClass::BulkTransfer,
        ]
    );

    // HardwareEncoderPool: 0 encoders for hidden/minimized/occluded, Top-K HW, rest StaticDirtyRect
    let pool = HardwareEncoderPool::new(2);
    let windows = vec![
        WindowStreamMetrics {
            surface_id: SurfaceId(1),
            visible: true,
            minimized: false,
            occluded: false,
            active: true,
            motion_score: 0.2,
            area_px: 1920 * 1080,
            target_fps: 60,
        },
        WindowStreamMetrics {
            surface_id: SurfaceId(2),
            visible: true,
            minimized: false,
            occluded: false,
            active: false,
            motion_score: 0.9,
            area_px: 1280 * 720,
            target_fps: 60,
        },
        WindowStreamMetrics {
            surface_id: SurfaceId(3),
            visible: true,
            minimized: false,
            occluded: false,
            active: false,
            motion_score: 0.05,
            area_px: 800 * 600,
            target_fps: 10,
        },
        WindowStreamMetrics {
            surface_id: SurfaceId(4),
            visible: true,
            minimized: true,
            occluded: false,
            active: false,
            motion_score: 0.9,
            area_px: 1920 * 1080,
            target_fps: 60,
        },
        WindowStreamMetrics {
            surface_id: SurfaceId(5),
            visible: true,
            minimized: false,
            occluded: true,
            active: false,
            motion_score: 0.5,
            area_px: 1920 * 1080,
            target_fps: 60,
        },
    ];
    let alloc = pool.allocate(&windows);
    assert_eq!(alloc[&SurfaceId(1)], EncoderAllocationMode::HardwareSlot(0));
    assert_eq!(alloc[&SurfaceId(2)], EncoderAllocationMode::HardwareSlot(1));
    assert_eq!(alloc[&SurfaceId(3)], EncoderAllocationMode::StaticDirtyRect);
    assert_eq!(
        alloc[&SurfaceId(4)],
        EncoderAllocationMode::SuspendedZeroEncoder
    );
    assert_eq!(
        alloc[&SurfaceId(5)],
        EncoderAllocationMode::SuspendedZeroEncoder
    );

    // GlobalWindowAbr floor (250 kbps) and power policy
    let abr = GlobalWindowAbr::new(PowerPolicy::Auto);
    let bitrates = abr.allocate_bitrates(10_000_000, &windows);
    assert_eq!(bitrates[&SurfaceId(4)], 0);
    assert_eq!(bitrates[&SurfaceId(5)], 0);
    assert!(bitrates[&SurfaceId(3)] >= GlobalWindowAbr::DEFAULT_FLOOR_BPS);
    assert!(bitrates[&SurfaceId(1)] > bitrates[&SurfaceId(3)]);

    // StaggeredIdrScheduler
    let idr = StaggeredIdrScheduler::new(40);
    let slots = idr.schedule_reconnect_idrs(
        1000,
        Some(SurfaceId(2)),
        &[SurfaceId(1), SurfaceId(2), SurfaceId(3)],
    );
    assert_eq!(slots[0].surface_id, SurfaceId(2));
    assert_eq!(slots[0].scheduled_at_ms, 1000);
    assert_eq!(slots[1].scheduled_at_ms, 1040);
    assert_eq!(slots[2].scheduled_at_ms, 1080);

    // SingleAuthorityResizer: even NV12 dims, exact crop rect, grid step, debounce, stale rejection
    let mut resizer = SingleAuthorityResizer::new(
        801,
        603,
        ResizeConstraints {
            min_width: 320,
            min_height: 240,
            max_width: 3840,
            max_height: 2160,
            grid_step: None,
            debounce_ms: 50,
        },
    );
    let init = resizer.current();
    assert_eq!(init.logical_width, 801);
    assert_eq!(init.logical_height, 603);
    assert_eq!(init.encoded_width, 802);
    assert_eq!(init.encoded_height, 604);
    assert_eq!(init.content_crop_rect.width, 801);
    assert_eq!(init.content_crop_rect.height, 603);

    let g2 = resizer
        .request_resize(1001, 701, init.geometry_epoch, 100)
        .unwrap();
    assert_eq!(g2.geometry_epoch, GeometryEpoch(2));
    assert_eq!(g2.encoded_width % 2, 0);
    assert_eq!(g2.encoded_height % 2, 0);
    // Debounce suppresses immediate next resize
    assert!(resizer
        .request_resize(1100, 800, g2.geometry_epoch, 120)
        .is_none());
    // Stale viewer epoch rejected (prevents viewer<->host oscillation!)
    assert!(resizer
        .request_resize(801, 603, GeometryEpoch(1), 500)
        .is_none());

    // Terminal grid step snapping
    let term_resizer = SingleAuthorityResizer::new(
        805,
        487,
        ResizeConstraints {
            min_width: 80,
            min_height: 40,
            max_width: 2400,
            max_height: 1600,
            grid_step: Some((10, 20)),
            debounce_ms: 30,
        },
    );
    assert_eq!(term_resizer.current().logical_width, 800);
    assert_eq!(term_resizer.current().logical_height, 480);

    // WindowDiagnosticsSnapshot sanitization & PausedIdle vs PacketLoss distinction
    let synthetic_home = concat!("/", "Users", "/alice");
    let raw_label = format!("Editor {synthetic_home}/secret.txt on host.ts.net");
    let snap_idle = WindowDiagnosticsSnapshot::new(
        SurfaceId(1),
        &raw_label,
        0.0,
        0,
        Codec::H264,
        true,
        WindowStreamState::PausedIdle,
        99,
    );
    assert!(!snap_idle.sanitized_label.contains(synthetic_home));
    assert!(!snap_idle.sanitized_label.contains(".ts.net"));
    assert_eq!(snap_idle.lost_packets, 0);

    let snap_loss = WindowDiagnosticsSnapshot::new(
        SurfaceId(2),
        "Browser",
        55.0,
        4_000_000,
        Codec::Hevc,
        true,
        WindowStreamState::PacketLoss,
        12,
    );
    let agg = AggregateDiagnosticsSnapshot::from_windows(vec![snap_idle, snap_loss]);
    assert_eq!(agg.paused_idle_windows, 1);
    assert_eq!(agg.packet_loss_windows, 1);
    assert_eq!(agg.hw_accelerated_windows, 2);
}

#[test]
fn input_router_shortcuts_clipboard_isolation_and_game_mode() {
    // WindowInputRouter TOCTOU protection on single-seat shared host
    let mut router = WindowInputRouter::new(true);
    router.register_surface(SurfaceId(1), GeometryEpoch(2), false);
    router.register_surface(SurfaceId(2), GeometryEpoch(1), false);
    let _ = router.set_focus(Some(SurfaceId(1)));
    let fgen1 = router.focus_generation();

    router
        .route(&RoutedInputEvent {
            surface_id: SurfaceId(1),
            geometry_epoch: GeometryEpoch(2),
            focus_generation: fgen1,
            kind: InputEventKind::KeyDown { keycode: 30 },
        })
        .unwrap();
    assert_eq!(router.held_count(), 1);

    // Focus shifts -> held key released cleanly, stale keystroke pauses single seat immediately
    let released = router.set_focus(Some(SurfaceId(2)));
    assert_eq!(released, vec![InputEventKind::KeyUp { keycode: 30 }]);

    let stale_err = router.route(&RoutedInputEvent {
        surface_id: SurfaceId(1),
        geometry_epoch: GeometryEpoch(2),
        focus_generation: fgen1,
        kind: InputEventKind::KeyDown { keycode: 31 },
    });
    assert_eq!(
        stale_err,
        Err(InputDropReason::SingleSeatPausedOnFocusMismatch)
    );
    assert!(router.is_single_seat_paused());

    // Acknowledge new generation resumes routing
    let fgen2 = router.focus_generation();
    assert!(router.acknowledge_focus_generation(fgen2));
    assert!(!router.is_single_seat_paused());

    // Release all held on modal/revocation/loss
    router
        .route(&RoutedInputEvent {
            surface_id: SurfaceId(2),
            geometry_epoch: GeometryEpoch(1),
            focus_generation: fgen2,
            kind: InputEventKind::MouseButtonDown { button: 1 },
        })
        .unwrap();
    let rel_modal = router.release_all_held(ReleaseTrigger::ModalAppeared);
    assert_eq!(rel_modal, vec![InputEventKind::MouseButtonUp { button: 1 }]);

    // ShortcutTranslator: macOS Command+Q safety override even when view_only & not capturing!
    let translator = ShortcutTranslator::new();
    let cmd_q = ShortcutChord {
        key: "q".to_string(),
        modifiers: Modifiers {
            meta: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(
        translator.translate(
            &cmd_q,
            ShortcutContext {
                viewer_is_macos: true,
                target_is_terminal: false,
                input_capture_active: false,
                view_only: true,
                game_mode_active: false,
            }
        ),
        ShortcutAction::RemoteTargetedCloseOrDetach
    );

    // Polish AltGr preserved as remote input
    let polish_a = ShortcutChord {
        key: "a".to_string(),
        modifiers: Modifiers {
            right_alt_gr: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(
        translator.translate(
            &polish_a,
            ShortcutContext {
                viewer_is_macos: false,
                target_is_terminal: false,
                input_capture_active: true,
                view_only: false,
                game_mode_active: false,
            }
        ),
        ShortcutAction::ForwardToRemote
    );

    // Terminal Ctrl+C preserved
    let ctrl_c = ShortcutChord {
        key: "c".to_string(),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(
        translator.translate(
            &ctrl_c,
            ShortcutContext {
                viewer_is_macos: true,
                target_is_terminal: true,
                input_capture_active: true,
                view_only: false,
                game_mode_active: false,
            }
        ),
        ShortcutAction::ForwardToRemote
    );

    // Emergency Game Mode release chord
    let release_chord = ShortcutChord {
        key: "g".to_string(),
        modifiers: Modifiers {
            ctrl: true,
            left_alt: true,
            shift: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(
        translator.translate(
            &release_chord,
            ShortcutContext {
                viewer_is_macos: true,
                target_is_terminal: false,
                input_capture_active: true,
                view_only: false,
                game_mode_active: true,
            }
        ),
        ShortcutAction::EmergencyGameModeRelease
    );

    // ClipboardIsolationEngine defaults
    let mut mac_clip =
        ClipboardIsolationEngine::for_capability(&HostCapabilityMatrix::macos(14, 5));
    assert_eq!(mac_clip.mode(), ClipboardMode::Off);
    assert_eq!(
        mac_clip.accept_remote_update(1, ClipboardFormat::PlainUtf8, 12, false, false),
        Err(ClipboardError::ClipboardDisabled)
    );
    // Explicit paste-on-demand works on macOS
    assert!(mac_clip
        .accept_remote_update(1, ClipboardFormat::PlainUtf8, 12, false, true)
        .is_ok());
    // Stale/replayed sequence rejected
    assert_eq!(
        mac_clip.accept_remote_update(1, ClipboardFormat::PlainUtf8, 12, false, true),
        Err(ClipboardError::StaleSequence)
    );

    let mut ubuntu_clip =
        ClipboardIsolationEngine::for_capability(&HostCapabilityMatrix::ubuntu_gnome_wayland());
    assert_eq!(ubuntu_clip.mode(), ClipboardMode::Isolated);
    ubuntu_clip.set_rights(ClipboardRights {
        text: true,
        image: false,
        file: false,
    });
    assert_eq!(
        ubuntu_clip.accept_remote_update(1, ClipboardFormat::Png, 1024, false, false),
        Err(ClipboardError::RightDenied)
    );
    assert_eq!(
        ubuntu_clip
            .negotiate_format(&[ClipboardFormat::Png, ClipboardFormat::Html], 512)
            .unwrap(),
        ClipboardFormat::Html
    );

    // GameModeController
    let initial = StreamProfileSnapshot {
        power_policy: PowerPolicy::Battery,
        target_fps: 30,
        high_motion_low_latency: false,
    };
    let mut gm_linux =
        GameModeController::new(&HostCapabilityMatrix::ubuntu_gnome_wayland(), initial);
    assert_eq!(gm_linux.relative_mouse_channel(), RELATIVE_MOUSE_CHANNEL);
    assert!(matches!(
        gm_linux.gamepad_capability(),
        CapabilitySupport::OptionalHelper { name } if name == "uinput"
    ));
    gm_linux.set_app_preference("steam.game", true);
    assert!(gm_linux.app_preference("steam.game"));
    gm_linux.enter_game_mode(SurfaceId(9));
    assert!(gm_linux.is_active());
    assert!(!gm_linux.hover_panels_enabled());
    assert!(gm_linux.current_profile().high_motion_low_latency);
    gm_linux.exit_game_mode();
    assert!(gm_linux.hover_panels_enabled());
    assert_eq!(gm_linux.current_profile(), initial);

    let gm_mac = GameModeController::new(&HostCapabilityMatrix::macos(14, 5), initial);
    assert!(gm_mac.gamepad_capability().is_limited());
}

#[test]
fn monitor_layouts_launcher_publisher_url_router_and_notifications() {
    // Ultrawide -> Laptop -> Ultrawide restoration without drift
    let ultrawide = MonitorTopology {
        monitors: vec![MonitorRect {
            id: "uw-1".to_string(),
            x: 0,
            y: 0,
            width: 3440,
            height: 1440,
            work_x: 0,
            work_y: 25,
            work_width: 3440,
            work_height: 1415,
            scale_factor_pct: 100,
        }],
    };
    let laptop = MonitorTopology {
        monitors: vec![MonitorRect {
            id: "laptop-1".to_string(),
            x: 0,
            y: 0,
            width: 1440,
            height: 900,
            work_x: 0,
            work_y: 30,
            work_width: 1440,
            work_height: 820,
            scale_factor_pct: 200,
        }],
    };
    let mut store = MonitorLayoutStore::new();
    let original_layout = SavedWindowLayout {
        normal_bounds: WindowBounds {
            x: 2000,
            y: 100,
            width: 1400,
            height: 1200,
        },
        monitor_id: "uw-1".to_string(),
        tile_fractions: Some(TileFractions {
            x_permille: 500,
            y_permille: 0,
            w_permille: 500,
            h_permille: 1000,
        }),
        presentation: WindowPresentationState::Maximized,
    };
    store.save(&ultrawide, "host-1:code", original_layout.clone());

    let remapped = store.restore_for_topology(&laptop, "host-1:code").unwrap();
    assert_eq!(remapped.monitor_id, "laptop-1");
    assert!(remapped.normal_bounds.width <= 1440);
    assert!(remapped.normal_bounds.height <= 820);
    assert!(remapped.normal_bounds.x >= 0);
    assert!(remapped.normal_bounds.y >= 30);

    // Return to ultrawide restores exact original layout without drift
    let restored = store
        .restore_for_topology(&ultrawide, "host-1:code")
        .unwrap();
    assert_eq!(restored, original_layout);

    // LauncherPublisher defaults to Favorites, rejects secrets, generates .desktop & macOS manifest
    let mut pubr = LauncherPublisher::new();
    assert_eq!(pubr.indexing_mode(), LauncherIndexingMode::Favorites);
    assert_eq!(
        pubr.publish(LauncherShortcutSpec {
            shortcut_id: "sc-nonfav".to_string(),
            host_device_id: "ubuntu-1".to_string(),
            display_name: "Editor".to_string(),
            target: LauncherTargetKind::App {
                app_id: "code".to_string()
            },
            is_favorite: false,
            opted_in: true,
        }),
        Err(LauncherPublishError::NotEligible)
    );
    assert_eq!(
        pubr.publish(LauncherShortcutSpec {
            shortcut_id: "sc-secret".to_string(),
            host_device_id: "ubuntu-1".to_string(),
            display_name: "App token=supersecret".to_string(),
            target: LauncherTargetKind::App {
                app_id: "code".to_string()
            },
            is_favorite: true,
            opted_in: true,
        }),
        Err(LauncherPublishError::SecretRejected)
    );
    pubr.publish(LauncherShortcutSpec {
        shortcut_id: "sc-code".to_string(),
        host_device_id: "ubuntu-1".to_string(),
        display_name: "VS Code (Ubuntu)".to_string(),
        target: LauncherTargetKind::Project {
            app_id: "code".to_string(),
            shortcut_id: "proj-qm".to_string(),
        },
        is_favorite: true,
        opted_in: true,
    })
    .unwrap();
    let desktop = pubr.render_linux_desktop_entry("sc-code").unwrap();
    assert!(desktop.contains("[Desktop Entry]"));
    assert!(desktop.contains("X-Quickmote-Managed=true"));
    let manifest = pubr.render_macos_manifest("sc-code").unwrap();
    assert!(manifest.contains("\"managed_by\":\"quickmote\""));
    assert_eq!(pubr.cleanup_host("ubuntu-1"), 1);
    assert!(pubr.list_published().is_empty());

    // SessionUrlRouter
    let mut url_router = SessionUrlRouter::new();
    assert!(!url_router.alters_global_default_browser());
    url_router.set_domain_override("docs.example.com", UrlRoutingTarget::LocalViewerBrowser);
    assert_eq!(
        url_router
            .route("http://localhost:3000/app", "ubuntu-1", "code")
            .unwrap(),
        UrlRoutingTarget::OriginatingHostBrowser
    );
    assert_eq!(
        url_router
            .route("https://docs.example.com/guide", "ubuntu-1", "code")
            .unwrap(),
        UrlRoutingTarget::LocalViewerBrowser
    );
    // Loop detection
    assert_eq!(
        url_router.route("https://docs.example.com/guide", "ubuntu-1", "code"),
        Err(UrlRouteError::RoutingLoopDetected)
    );
    // Unauthorized scheme blocked
    assert_eq!(
        url_router.route("file:///etc/passwd", "ubuntu-1", "code"),
        Err(UrlRouteError::UnauthorizedScheme("file".to_string()))
    );

    // ScopedNotificationRouter
    let mac_notif = ScopedNotificationRouter::new(&HostCapabilityMatrix::macos(14, 5), 5000);
    assert!(mac_notif.capability().is_limited());

    let mut linux_notif =
        ScopedNotificationRouter::new(&HostCapabilityMatrix::ubuntu_gnome_wayland(), 5000);
    let sample = IncomingNotification {
        host_device_id: "ubuntu-1".to_string(),
        app_id: "slack".to_string(),
        target_surface_id: SurfaceId(33),
        dedup_key: "msg-1".to_string(),
        title: "Secret DM".to_string(),
        body: "Sensitive message body".to_string(),
        timestamp_ms: 1000,
    };
    linux_notif.set_screen_locked(true);
    let delivered = linux_notif.route(&sample);
    assert!(matches!(
        delivered,
        NotificationDecision::Delivered(ref d)
        if d.redacted && d.display_body.is_none() && d.target_surface_id == SurfaceId(33)
    ));
    // Duplicate suppressed within window
    assert_eq!(
        linux_notif.route(&sample),
        NotificationDecision::SuppressedDuplicate
    );
    // History stores metadata only (no body field exists)
    assert_eq!(linux_notif.history().len(), 1);
    assert_eq!(linux_notif.activation_target(0), Some(SurfaceId(33)));
}

#[test]
fn path_sanitizer_transfers_open_with_conflicts_and_shared_folders() {
    // PathSanitizer checks
    assert!(PathSanitizer::sanitize_relative_path("docs/report.pdf").is_ok());
    assert_eq!(
        PathSanitizer::sanitize_relative_path("../escape.txt"),
        Err(PathSanitizeError::TraversalRejected)
    );
    assert_eq!(
        PathSanitizer::sanitize_relative_path("/etc/passwd"),
        Err(PathSanitizeError::AbsolutePathRejected)
    );
    assert_eq!(
        PathSanitizer::sanitize_relative_path("bad\0name.txt"),
        Err(PathSanitizeError::NullByte)
    );
    for reserved in [
        "CON", "PRN.txt", "AUX", "NUL", "COM1", "LPT9", "a:b", "end.", "end ",
    ] {
        assert!(matches!(
            PathSanitizer::sanitize_relative_path(reserved),
            Err(PathSanitizeError::ReservedOrInvalidComponent(_))
        ));
    }

    // TransferManager: grant check pre-transfer + pre-commit, cancel cleanup, adaptive bulk throttle
    let stage_dir = make_temp_dir("staging");
    let mut xfer = TransferManager::new(stage_dir.clone(), 1024);
    xfer.upsert_grant(TransferGrant {
        owner_id: "alice".to_string(),
        host_device_id: "ubuntu-1".to_string(),
        allow_upload: true,
        allow_download: true,
        max_bytes: 1024,
        revoked: false,
    });
    let rec = xfer
        .start_transfer(
            "alice",
            "ubuntu-1",
            TransferDirection::Upload,
            "folder/file.txt",
            100,
        )
        .unwrap();
    xfer.write_chunk(&rec.transfer_id, b"hello").unwrap();
    assert!(xfer.has_staged_data(&rec.transfer_id));

    // Revoke grant mid-transfer -> pre-commit check fails & cleans partial staged data
    xfer.revoke_grant("alice", "ubuntu-1");
    assert_eq!(
        xfer.commit_transfer(&rec.transfer_id),
        Err(TransferError::GrantDenied)
    );
    assert!(!xfer.has_staged_data(&rec.transfer_id));

    // Adaptive bulk throttling yields aggressively on interactive input burst
    let normal_bps = TransferManager::compute_adaptive_bulk_bps(100_000_000, false, 80);
    let burst_bps = TransferManager::compute_adaptive_bulk_bps(100_000_000, true, 80);
    let low_buf_bps = TransferManager::compute_adaptive_bulk_bps(100_000_000, false, 10);
    assert!(burst_bps < normal_bps / 4);
    assert!(low_buf_bps < burst_bps);

    // RemoteOpenWithSession: single-file scope, atomic rename-replace, lost-ACK recovery, KeepBothRevisions
    let staged_file = stage_dir.join("notes.md");
    let sibling_file = stage_dir.join("other.md");
    let mut open_with = RemoteOpenWithSession::new(
        staged_file.clone(),
        "notes.md",
        OpenWithMode::EditOriginal,
        1,
        b"v1".to_vec(),
        1001,
    );
    assert_eq!(
        open_with.conflict_policy(),
        ConflictResolutionPolicy::KeepBothRevisions
    );
    assert!(open_with.is_path_allowed(&staged_file));
    assert!(!open_with.is_path_allowed(&sibling_file));

    // Atomic rename-replace changes inode
    let replaced = open_with.observe_local_save(b"local-v2".to_vec(), 2002);
    assert!(replaced);
    assert!(!open_with.is_marked_saved());

    // Conflict when remote moved to rev 2 -> KeepBothRevisions preserves both byte-for-byte & stays unsaved
    let conflict = open_with.commit_to_remote(2, b"remote-v2", None);
    assert_eq!(
        conflict,
        OpenWithCommitOutcome::ConflictKeptBoth {
            remote_bytes: b"remote-v2".to_vec(),
            conflict_copy_bytes: b"local-v2".to_vec(),
            conflict_copy_name: "notes.md.conflict-rev2".to_string(),
        }
    );
    assert!(!open_with.is_marked_saved());

    // Lost-ACK idempotent recovery without replaying writes
    let mut open_ack = RemoteOpenWithSession::new(
        staged_file.clone(),
        "notes.md",
        OpenWithMode::EditOriginal,
        5,
        b"v5".to_vec(),
        10,
    );
    open_ack.observe_local_save(b"v6-bytes".to_vec(), 11);
    let expected_hash = {
        use sha2::{Digest, Sha256};
        let d = Sha256::digest(b"v6-bytes");
        d.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let recovered = open_ack.commit_to_remote(6, b"v6-bytes", Some(&expected_hash));
    assert_eq!(
        recovered,
        OpenWithCommitOutcome::RecoveredLostAck {
            confirmed_revision: 6
        }
    );
    assert!(open_ack.is_marked_saved());

    // SharedFolderManager: zero default shares, RO/RW, symlink escape rejection, live revocation
    let mut shares = SharedFolderManager::new();
    assert!(shares.list_active_shares().is_empty());

    let shared_root = make_temp_dir("share-root");
    let outside_dir = make_temp_dir("outside-dir");
    fs::write(shared_root.join("ok.txt"), b"ok").unwrap();
    fs::write(outside_dir.join("secret.txt"), b"secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside_dir.join("secret.txt"), shared_root.join("link.txt"))
        .unwrap();

    shares.add_share(SharedFolderShare {
        share_id: "sh-1".to_string(),
        owner_id: "alice".to_string(),
        root_path: shared_root.clone(),
        access: SharedFolderAccess::ReadOnly,
        revoked: false,
    });
    assert!(shares
        .resolve_access("sh-1", "alice", "ok.txt", false)
        .is_ok());
    assert_eq!(
        shares.resolve_access("sh-1", "alice", "ok.txt", true),
        Err(SharedFolderError::ReadOnlyDenied)
    );
    #[cfg(unix)]
    assert_eq!(
        shares.resolve_access("sh-1", "alice", "link.txt", false),
        Err(SharedFolderError::InvalidOrEscapedPath(
            PathSanitizeError::SymlinkEscape
        ))
    );
    assert!(shares.revoke_share("sh-1"));
    assert_eq!(
        shares.resolve_access("sh-1", "alice", "ok.txt", false),
        Err(SharedFolderError::ShareUnavailable)
    );

    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::remove_dir_all(&shared_root);
    let _ = fs::remove_dir_all(&outside_dir);
}
