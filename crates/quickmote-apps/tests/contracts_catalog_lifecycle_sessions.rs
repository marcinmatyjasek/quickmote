//! Integration tests for platform contracts, application catalog, launch policies,
//! window lifecycle, reconnect brightness, and independent graphical session adapters.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_apps::catalog::{
    compute_icon_hash, is_quickmote_self_app, AppCatalog, AppEntry, CatalogError, CatalogQuery,
    LaunchCandidateWindow, LaunchDecision, LaunchDedupeKey, LaunchPolicy, LaunchPolicyResolver,
    LaunchResolver, LiveWindowPicker, MultiMatchPreference, PickerError, ProjectShortcut,
    RunningWindowSummary, ShortcutAllowlist, ShortcutValidationError,
};
use quickmote_apps::contracts::{
    AdapterError, AppDiscoveryAdapter, CapabilitySupport, DiscoveredAppRecord, FocusGeneration,
    GeometryEpoch, HostCapabilityMatrix, HostOsFamily, LiveWindowInfo, OsVersion,
    SessionDescriptor, SessionOwnershipMode, SessionProvider, SessionStartSpec, SurfaceId,
    WindowBounds, WindowControlAdapter, WindowGeneration,
};
use quickmote_apps::lifecycle::{
    BrightnessState, FrameIdentity, ReconnectBrightnessController, ReconnectStopReason,
    TargetedCloseOutcome, UnsavedChangesDecision, WindowAction, WindowLifecycleManager,
    WindowLifecyclePhase, WindowSurfaceState,
};
use quickmote_apps::sessions::{
    ExistingWindowAttachMode, MacOsSessionAdapter, MirrorControlArbiter, NestedWaylandCompositor,
    SessionError, SessionProviderCore, SingleInstanceAppKind, UbuntuNestedWaylandAdapter,
};

fn make_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("qm-apps-test-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn opaque_ids_advance_monotonically_and_format_cleanly() {
    assert_eq!(SurfaceId(42).to_string(), "surface:42");
    assert_eq!(WindowGeneration(1).next(), WindowGeneration(2));
    assert_eq!(GeometryEpoch(7).next(), GeometryEpoch(8));
    assert_eq!(FocusGeneration(99).next(), FocusGeneration(100));
}

#[test]
fn capability_matrix_gates_macos_apps_at_14_2_while_keeping_desktop_13_0_clean() {
    let mac13 = HostCapabilityMatrix::macos(13, 6);
    assert!(mac13.desktop_host_supported());
    assert!(!mac13.apps_host_supported());
    assert_eq!(
        mac13.default_session_ownership(),
        SessionOwnershipMode::Unsupported
    );
    assert!(mac13.window_capture.is_limited());
    assert!(mac13.app_audio_capture.is_limited());

    let mac14_1 = HostCapabilityMatrix::macos(14, 1);
    assert!(mac14_1.desktop_host_supported());
    assert!(!mac14_1.apps_host_supported());

    let mac14_2 = HostCapabilityMatrix::macos(14, 2);
    assert!(mac14_2.desktop_host_supported());
    assert!(mac14_2.apps_host_supported());
    assert_eq!(
        mac14_2.default_session_ownership(),
        SessionOwnershipMode::SharedMirror
    );
    assert!(mac14_2.window_capture.is_supported());
    assert!(mac14_2.app_audio_capture.is_supported());
    assert!(mac14_2.independent_sessions.is_limited());
    assert!(mac14_2.isolated_clipboard.is_limited());
    assert!(mac14_2.remote_notifications.is_limited());
    assert!(mac14_2.virtual_gamepad.is_limited());
    assert!(mac14_2.usb_forwarding.is_limited());
    assert!(mac14_2.remote_unlock.is_limited());

    let ubuntu = HostCapabilityMatrix::ubuntu_gnome_wayland();
    assert_eq!(ubuntu.os_family, HostOsFamily::LinuxWayland);
    assert!(ubuntu.apps_host_supported());
    assert!(ubuntu.desktop_host_supported());
    assert_eq!(
        ubuntu.default_session_ownership(),
        SessionOwnershipMode::Independent
    );
    assert!(ubuntu.independent_sessions.is_supported());
    assert!(ubuntu.isolated_clipboard.is_supported());
    assert!(ubuntu.isolated_seat_input.is_supported());
    assert!(matches!(
        ubuntu.virtual_gamepad,
        CapabilitySupport::OptionalHelper { .. }
    ));

    let win = HostCapabilityMatrix::windows_planned();
    assert_eq!(win.os_family, HostOsFamily::WindowsPlanned);
    assert!(!win.apps_host_supported());
}

struct MockPortableHost {
    sessions: Vec<SessionDescriptor>,
    windows: Vec<LiveWindowInfo>,
}

impl AppDiscoveryAdapter for MockPortableHost {
    fn discover_apps(
        &self,
        host_device_id: &str,
    ) -> Result<Vec<DiscoveredAppRecord>, AdapterError> {
        Ok(vec![DiscoveredAppRecord {
            app_id: "org.example.editor".to_string(),
            name: "Example Editor".to_string(),
            host_device_id: host_device_id.to_string(),
            launch_command: "/usr/bin/example-editor".to_string(),
            icon_hash: compute_icon_hash(b"editor"),
            os_kind: HostOsFamily::WindowsPlanned,
        }])
    }
}

impl SessionProvider for MockPortableHost {
    fn ownership_mode(&self) -> SessionOwnershipMode {
        SessionOwnershipMode::Independent
    }

    fn start_session(
        &mut self,
        spec: &SessionStartSpec,
    ) -> Result<SessionDescriptor, AdapterError> {
        let desc = SessionDescriptor {
            session_id: format!("mock-{}", self.sessions.len() + 1),
            owner_id: spec.owner_id.clone(),
            ownership_mode: spec.requested_mode,
        };
        self.sessions.push(desc.clone());
        Ok(desc)
    }

    fn stop_session(&mut self, session_id: &str) -> Result<(), AdapterError> {
        self.sessions.retain(|s| s.session_id != session_id);
        Ok(())
    }

    fn list_sessions(&self) -> Vec<SessionDescriptor> {
        self.sessions.clone()
    }
}

impl WindowControlAdapter for MockPortableHost {
    fn enumerate_windows(&self) -> Result<Vec<LiveWindowInfo>, AdapterError> {
        Ok(self.windows.clone())
    }

    fn move_window(&mut self, surface_id: SurfaceId, x: i32, y: i32) -> Result<(), AdapterError> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.surface_id == surface_id)
            .ok_or_else(|| AdapterError::NotFound(surface_id.to_string()))?;
        win.bounds.x = x;
        win.bounds.y = y;
        Ok(())
    }

    fn resize_window(
        &mut self,
        surface_id: SurfaceId,
        width: u32,
        height: u32,
    ) -> Result<(), AdapterError> {
        let win = self
            .windows
            .iter_mut()
            .find(|w| w.surface_id == surface_id)
            .ok_or_else(|| AdapterError::NotFound(surface_id.to_string()))?;
        win.bounds.width = width;
        win.bounds.height = height;
        Ok(())
    }

    fn focus_window(&mut self, surface_id: SurfaceId) -> Result<(), AdapterError> {
        self.windows
            .iter()
            .find(|w| w.surface_id == surface_id)
            .map(|_| ())
            .ok_or_else(|| AdapterError::NotFound(surface_id.to_string()))
    }

    fn close_window(&mut self, surface_id: SurfaceId) -> Result<(), AdapterError> {
        self.windows.retain(|w| w.surface_id != surface_id);
        Ok(())
    }
}

#[test]
fn portable_adapter_traits_support_windows_ready_contract() {
    let mut host = MockPortableHost {
        sessions: Vec::new(),
        windows: vec![LiveWindowInfo {
            surface_id: SurfaceId(10),
            generation: WindowGeneration(1),
            app_id: "org.example.editor".to_string(),
            title: "main.rs".to_string(),
            process_id: 1234,
            bounds: WindowBounds {
                x: 10,
                y: 20,
                width: 800,
                height: 600,
            },
        }],
    };
    assert_eq!(host.discover_apps("win-1").unwrap().len(), 1);
    let sess = host
        .start_session(&SessionStartSpec {
            owner_id: "alice".to_string(),
            device_id: "laptop-1".to_string(),
            requested_mode: SessionOwnershipMode::Independent,
            initial_app_id: None,
        })
        .unwrap();
    assert_eq!(host.list_sessions().len(), 1);
    host.move_window(SurfaceId(10), 100, 120).unwrap();
    host.resize_window(SurfaceId(10), 1024, 768).unwrap();
    host.focus_window(SurfaceId(10)).unwrap();
    assert_eq!(host.enumerate_windows().unwrap()[0].bounds.width, 1024);
    host.close_window(SurfaceId(10)).unwrap();
    assert!(host.enumerate_windows().unwrap().is_empty());
    host.stop_session(&sess.session_id).unwrap();
    assert!(host.list_sessions().is_empty());
}

#[test]
fn catalog_scans_macos_and_linux_excluding_quickmote_and_handles_500_plus_entries() {
    // Verify self-exclusion across all required Quickmote identifiers.
    assert!(is_quickmote_self_app("io.quickmote.app", "Any", "/bin/any"));
    assert!(is_quickmote_self_app(
        "dev.quickmote.DesktopApp",
        "Any",
        "/bin/any"
    ));
    assert!(is_quickmote_self_app("com.other", "Quickmote", "/bin/any"));
    assert!(is_quickmote_self_app(
        "com.other",
        "Tool",
        "/usr/bin/quickmote"
    ));
    assert!(!is_quickmote_self_app(
        "com.microsoft.VSCode",
        "VS Code",
        "/usr/bin/code"
    ));

    // Lazy macOS .app bundle scan
    let mac_dir = make_temp_dir("mac-apps");
    let qm_bundle = mac_dir.join("Quickmote.app").join("Contents");
    fs::create_dir_all(&qm_bundle).unwrap();
    fs::write(
        qm_bundle.join("Info.plist"),
        "<plist><dict><key>CFBundleIdentifier</key><string>io.quickmote.app</string><key>CFBundleName</key><string>Quickmote</string></dict></plist>",
    )
    .unwrap();
    let safari_bundle = mac_dir.join("Safari.app").join("Contents");
    fs::create_dir_all(&safari_bundle).unwrap();
    fs::write(
        safari_bundle.join("Info.plist"),
        "<plist><dict><key>CFBundleIdentifier</key><string>com.apple.Safari</string><key>CFBundleDisplayName</key><string>Safari</string></dict></plist>",
    )
    .unwrap();

    let mac_scanned = AppCatalog::scan_macos_app_bundles("mac-host", &[mac_dir.as_path()]);
    assert_eq!(mac_scanned.len(), 1);
    assert_eq!(mac_scanned[0].app_id, "com.apple.Safari");

    // Lazy Linux .desktop scan
    let linux_dir = make_temp_dir("linux-apps");
    fs::write(
        linux_dir.join("quickmote.desktop"),
        "[Desktop Entry]\nName=Quickmote\nExec=/usr/bin/quickmote\n",
    )
    .unwrap();
    fs::write(
        linux_dir.join("code.desktop"),
        "[Desktop Entry]\nName=Visual Studio Code\nExec=/usr/bin/code %F\nIcon=vscode\n",
    )
    .unwrap();
    fs::write(
        linux_dir.join("hidden.desktop"),
        "[Desktop Entry]\nName=Hidden Tool\nExec=/usr/bin/hidden\nNoDisplay=true\n",
    )
    .unwrap();

    let linux_scanned =
        AppCatalog::scan_linux_desktop_entries("ubuntu-host", &[linux_dir.as_path()]);
    assert_eq!(linux_scanned.len(), 1);
    assert_eq!(linux_scanned[0].app_id, "code");

    // Strict Freedesktop filtering: Terminal=true (Vim, TeXInfo), non-Application, ConsoleOnly,
    // Settings-Panel, privileged launchers, OnlyShowIn/NotShowIn, TryExec/Exec existence, and
    // user-dir shadowing over system-dir entries.
    let user_dir = make_temp_dir("linux-user-apps");
    let sys_dir = make_temp_dir("linux-sys-apps");
    fs::write(
        sys_dir.join("vim.desktop"),
        "[Desktop Entry]\nType=Application\nName=Vim\nExec=vim %F\nTerminal=true\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("info.desktop"),
        "[Desktop Entry]\nType=Application\nName=TeXInfo\nExec=info %f\nTerminal=true\nCategories=ConsoleOnly;Utility;\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("link.desktop"),
        "[Desktop Entry]\nType=Link\nName=Docs\nExec=firefox\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("panel.desktop"),
        "[Desktop Entry]\nType=Application\nName=Display Panel\nExec=gnome-control-center display\nCategories=Settings;X-GNOME-Settings-Panel;\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("gparted.desktop"),
        "[Desktop Entry]\nType=Application\nName=GParted\nExec=pkexec /usr/sbin/gparted\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("kde-only.desktop"),
        "[Desktop Entry]\nType=Application\nName=KDE Tool\nExec=/bin/sh\nOnlyShowIn=KDE;\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("not-gnome.desktop"),
        "[Desktop Entry]\nType=Application\nName=XFCE Tool\nExec=/bin/sh\nNotShowIn=GNOME;\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("missing-bin.desktop"),
        "[Desktop Entry]\nType=Application\nName=Missing\nTryExec=/no/such/binary\nExec=/bin/sh\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("shadowed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Shadowed\nExec=/bin/sh\n",
    )
    .unwrap();
    fs::write(
        user_dir.join("shadowed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Shadowed\nNoDisplay=true\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("good-gui.desktop"),
        "[Desktop Entry]\nType=Application\nName=Good GUI\nExec=env FOO=1 /bin/sh -c true\nTerminal=false\nCategories=Utility;\nOnlyShowIn=GNOME;ubuntu;\n",
    )
    .unwrap();

    let strict_opts = quickmote_apps::catalog::LinuxDesktopScanOptions {
        current_desktops: Some(vec!["ubuntu".into(), "GNOME".into()]),
        verify_executables: true,
    };
    let strict_scanned = AppCatalog::scan_linux_desktop_entries_with_options(
        "ubuntu-host",
        &[user_dir.as_path(), sys_dir.as_path()],
        &strict_opts,
    );
    assert_eq!(strict_scanned.len(), 1, "{strict_scanned:?}");
    assert_eq!(strict_scanned[0].app_id, "good-gui");

    // Scale test: 520 entries, search, filtering, pinning, hiding, reordering, exclusions, offline cache.
    let mut catalog = AppCatalog::new();
    let mut bulk = Vec::new();
    for i in 0..520 {
        bulk.push(AppEntry {
            app_id: format!("org.app.tool{i:03}"),
            name: format!("Tool {i:03}"),
            host_device_id: "ubuntu-host".to_string(),
            launch_command: format!("/usr/bin/tool{i:03}"),
            icon_hash: compute_icon_hash(format!("tool{i}").as_bytes()),
            hidden: false,
            manual: false,
            pinned: false,
            allowed_profiles: vec!["default".to_string()],
            os_kind: HostOsFamily::LinuxWayland,
            group: Some(if i % 2 == 0 { "dev" } else { "ops" }.to_string()),
            sort_order: i,
        });
    }
    catalog.ingest_discovered("ubuntu-host", bulk);
    catalog.ingest_discovered("mac-host", mac_scanned);
    assert_eq!(catalog.len(), 521);
    assert_eq!(catalog.offline_cache_for_device("ubuntu-host").len(), 520);

    // Reject manual Quickmote entry
    let self_err = catalog.add_manual_entry(AppEntry {
        app_id: "dev.quickmote.DesktopApp".to_string(),
        name: "Quickmote".to_string(),
        host_device_id: "mac-host".to_string(),
        launch_command: "/Applications/Quickmote.app".to_string(),
        icon_hash: String::new(),
        hidden: false,
        manual: true,
        pinned: false,
        allowed_profiles: vec![],
        os_kind: HostOsFamily::MacOs,
        group: None,
        sort_order: 0,
    });
    assert_eq!(self_err, Err(CatalogError::SelfCaptureExcluded));

    catalog
        .set_pinned("ubuntu-host", "org.app.tool510", true)
        .unwrap();
    catalog
        .set_hidden("ubuntu-host", "org.app.tool000", true)
        .unwrap();
    catalog.reorder("ubuntu-host", &["org.app.tool005", "org.app.tool001"]);
    catalog.exclude_app("ubuntu-host", "org.app.tool002");

    let dev_results = catalog.query(&CatalogQuery {
        host_device_id: Some("ubuntu-host".to_string()),
        group: Some("dev".to_string()),
        os_kind: Some(HostOsFamily::LinuxWayland),
        ..CatalogQuery::default()
    });
    assert_eq!(dev_results[0].app_id, "org.app.tool510"); // pinned first
    assert!(!dev_results.iter().any(|e| e.app_id == "org.app.tool000")); // hidden excluded
    assert!(!dev_results.iter().any(|e| e.app_id == "org.app.tool002")); // excluded app gone

    let _ = fs::remove_dir_all(&mac_dir);
    let _ = fs::remove_dir_all(&linux_dir);
}

#[test]
fn launch_policy_inheritance_shortcut_allowlist_and_deduplicated_launch_resolution() {
    let mut policy_resolver = LaunchPolicyResolver::new(LaunchPolicy::ReuseOrLaunch);
    policy_resolver.set_host_policy("host-a", LaunchPolicy::AttachOnly);
    policy_resolver.set_app_policy("host-a", "code", LaunchPolicy::AlwaysNew);

    assert_eq!(
        policy_resolver.resolve("host-b", "firefox"),
        LaunchPolicy::ReuseOrLaunch
    );
    assert_eq!(
        policy_resolver.resolve("host-a", "firefox"),
        LaunchPolicy::AttachOnly
    );
    assert_eq!(
        policy_resolver.resolve("host-a", "code"),
        LaunchPolicy::AlwaysNew
    );

    // ProjectShortcut allowlist validation
    let mut allowlist = ShortcutAllowlist::default();
    allowlist.allowed_app_ids.insert("code".to_string());
    allowlist
        .allowed_project_roots
        .push("/workspace/repos".to_string());
    allowlist
        .allowed_profiles_by_app
        .insert("code".to_string(), BTreeSet::from(["rust".to_string()]));
    allowlist.allowed_arg_flags_by_app.insert(
        "code".to_string(),
        BTreeSet::from(["--new-window".to_string(), "--profile".to_string()]),
    );

    let good = ProjectShortcut {
        shortcut_id: "sc-1".to_string(),
        app_id: "code".to_string(),
        project_path: "/workspace/repos/quickmote".to_string(),
        profile_name: Some("rust".to_string()),
        structured_args: vec!["--new-window".to_string()],
    };
    assert!(good.validate(&allowlist).is_ok());

    let shell_inject = ProjectShortcut {
        structured_args: vec!["--new-window; rm -rf /".to_string()],
        ..good.clone()
    };
    assert!(matches!(
        shell_inject.validate(&allowlist),
        Err(ShortcutValidationError::ShellMetacharacterRejected(_))
    ));

    let arbitrary_cmd = ProjectShortcut {
        app_id: "/bin/sh".to_string(),
        ..good.clone()
    };
    assert!(matches!(
        arbitrary_cmd.validate(&allowlist),
        Err(ShortcutValidationError::DisallowedApp(_))
    ));

    let traversal = ProjectShortcut {
        project_path: "/workspace/repos/../../etc/passwd".to_string(),
        ..good
    };
    assert!(matches!(
        traversal.validate(&allowlist),
        Err(ShortcutValidationError::DisallowedProjectPath(_))
    ));

    // LaunchResolver deterministic selection + concurrent in-flight deduplication
    let mut resolver = LaunchResolver::new();
    let key = LaunchDedupeKey {
        host_device_id: "host-1".to_string(),
        app_id: "code".to_string(),
        shortcut_id: None,
    };

    assert_eq!(
        resolver.resolve(
            key.clone(),
            LaunchPolicy::AttachOnly,
            MultiMatchPreference::Picker,
            &[]
        ),
        LaunchDecision::CannotLaunchAttachOnly
    );

    let first = resolver.resolve(
        key.clone(),
        LaunchPolicy::ReuseOrLaunch,
        MultiMatchPreference::Picker,
        &[],
    );
    let LaunchDecision::LaunchNew { launch_token } = first else {
        panic!("expected LaunchNew");
    };
    let dup = resolver.resolve(
        key.clone(),
        LaunchPolicy::ReuseOrLaunch,
        MultiMatchPreference::Picker,
        &[],
    );
    assert_eq!(dup, LaunchDecision::InFlightDeduplicated { launch_token });
    assert!(resolver.complete_launch(&key));

    let single = [LaunchCandidateWindow {
        surface_id: SurfaceId(5),
        last_active_ms: 100,
    }];
    assert_eq!(
        resolver.resolve(
            key.clone(),
            LaunchPolicy::ReuseOrLaunch,
            MultiMatchPreference::Picker,
            &single
        ),
        LaunchDecision::AttachExisting(SurfaceId(5))
    );

    let multi = [
        LaunchCandidateWindow {
            surface_id: SurfaceId(5),
            last_active_ms: 100,
        },
        LaunchCandidateWindow {
            surface_id: SurfaceId(8),
            last_active_ms: 250,
        },
    ];
    assert_eq!(
        resolver.resolve(
            key.clone(),
            LaunchPolicy::ReuseOrLaunch,
            MultiMatchPreference::LastActive,
            &multi
        ),
        LaunchDecision::AttachExisting(SurfaceId(8))
    );
    assert_eq!(
        resolver.resolve(
            key.clone(),
            LaunchPolicy::ReuseOrLaunch,
            MultiMatchPreference::All,
            &multi
        ),
        LaunchDecision::AttachAll(vec![SurfaceId(5), SurfaceId(8)])
    );
    assert_eq!(
        resolver.resolve(
            key,
            LaunchPolicy::Ask,
            MultiMatchPreference::LastActive,
            &multi
        ),
        LaunchDecision::PromptPicker(vec![SurfaceId(5), SurfaceId(8)])
    );
}

#[test]
fn live_window_picker_excludes_quickmote_preserves_modals_and_rejects_stale_refs() {
    let mut picker = LiveWindowPicker::new();
    picker.update_snapshot(vec![
        RunningWindowSummary {
            surface_id: SurfaceId(1),
            window_generation: WindowGeneration(2),
            app_id: "io.quickmote.app".to_string(),
            title: "Quickmote".to_string(),
            process_id: 99,
            parent_surface_id: None,
            is_modal: false,
            last_active_ms: 900,
            host_device_id: "host-1".to_string(),
        },
        RunningWindowSummary {
            surface_id: SurfaceId(10),
            window_generation: WindowGeneration(3),
            app_id: "code".to_string(),
            title: "quickmote - VS Code".to_string(),
            process_id: 500,
            parent_surface_id: None,
            is_modal: false,
            last_active_ms: 800,
            host_device_id: "host-1".to_string(),
        },
        RunningWindowSummary {
            surface_id: SurfaceId(11),
            window_generation: WindowGeneration(1),
            app_id: "code".to_string(),
            title: "Save File".to_string(),
            process_id: 500,
            parent_surface_id: Some(SurfaceId(10)),
            is_modal: true,
            last_active_ms: 850,
            host_device_id: "host-1".to_string(),
        },
    ]);

    assert_eq!(picker.list_scoped(Some("host-1"), None).len(), 2);
    let tree = picker.hierarchy();
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].window.surface_id, SurfaceId(10));
    assert_eq!(tree[0].children.len(), 1);
    assert_eq!(tree[0].children[0].window.surface_id, SurfaceId(11));

    // Stale generation rejected
    assert!(matches!(
        picker.select_window(SurfaceId(10), WindowGeneration(2), None),
        Err(PickerError::StaleGeneration { .. })
    ));
    // Rename race rejected
    assert!(matches!(
        picker.select_window(SurfaceId(10), WindowGeneration(3), Some("Old Title")),
        Err(PickerError::TitleChanged { .. })
    ));
    // Closed window rejected
    assert_eq!(
        picker.select_window(SurfaceId(999), WindowGeneration(1), None),
        Err(PickerError::WindowClosed(SurfaceId(999)))
    );
}

#[test]
fn targeted_close_preserves_siblings_honors_unsaved_and_falls_back_to_detach() {
    let mut mgr = WindowLifecycleManager::new();
    mgr.register(WindowSurfaceState {
        surface_id: SurfaceId(1),
        generation: WindowGeneration(1),
        process_id: 4242,
        phase: WindowLifecyclePhase::Visible,
        has_unsaved_changes: true,
        targeted_close_supported: true,
        parent_surface_id: None,
        modal_children: vec![],
    });
    mgr.register(WindowSurfaceState {
        surface_id: SurfaceId(2),
        generation: WindowGeneration(1),
        process_id: 4242, // same process sibling!
        phase: WindowLifecyclePhase::Visible,
        has_unsaved_changes: false,
        targeted_close_supported: true,
        parent_surface_id: None,
        modal_children: vec![],
    });
    mgr.register(WindowSurfaceState {
        surface_id: SurfaceId(3),
        generation: WindowGeneration(1),
        process_id: 7777,
        phase: WindowLifecyclePhase::Visible,
        has_unsaved_changes: false,
        targeted_close_supported: false,
        parent_surface_id: None,
        modal_children: vec![],
    });

    assert_eq!(
        mgr.close_targeted(SurfaceId(1), UnsavedChangesDecision::Prompt)
            .unwrap(),
        TargetedCloseOutcome::NeedsUnsavedPrompt {
            surface_id: SurfaceId(1)
        }
    );
    assert_eq!(
        mgr.close_targeted(SurfaceId(1), UnsavedChangesDecision::Cancel)
            .unwrap(),
        TargetedCloseOutcome::CancelledByUser {
            surface_id: SurfaceId(1)
        }
    );
    assert_eq!(
        mgr.close_targeted(SurfaceId(1), UnsavedChangesDecision::ConfirmProceed)
            .unwrap(),
        TargetedCloseOutcome::ClosedOnlyTarget {
            surface_id: SurfaceId(1),
            preserved_siblings: 1
        }
    );
    assert_eq!(
        mgr.get(SurfaceId(2)).unwrap().phase,
        WindowLifecyclePhase::Visible
    );

    // Unsupported targeted close safely falls back to Detach
    assert_eq!(
        mgr.close_targeted(SurfaceId(3), UnsavedChangesDecision::ConfirmProceed)
            .unwrap(),
        TargetedCloseOutcome::FallbackDetached {
            surface_id: SurfaceId(3)
        }
    );
    assert_eq!(
        mgr.get(SurfaceId(3)).unwrap().phase,
        WindowLifecyclePhase::Detached
    );

    // Modal attachment & focus redirection
    mgr.register(WindowSurfaceState {
        surface_id: SurfaceId(20),
        generation: WindowGeneration(1),
        process_id: 4242,
        phase: WindowLifecyclePhase::Visible,
        has_unsaved_changes: false,
        targeted_close_supported: true,
        parent_surface_id: Some(SurfaceId(2)),
        modal_children: vec![],
    });
    mgr.apply_action(SurfaceId(2), WindowAction::Focus).unwrap();
    assert_eq!(
        mgr.get(SurfaceId(20)).unwrap().phase,
        WindowLifecyclePhase::Focused
    );
}

#[test]
fn reconnect_brightness_clears_only_on_fresh_matching_frame_and_stops_on_terminal_events() {
    let mut ctrl = ReconnectBrightnessController::new();
    ctrl.record_normal_frame(10);
    ctrl.begin_reconnect(SurfaceId(7), WindowGeneration(3));
    assert!(ctrl.is_dimmed());
    assert!(ctrl.should_retry());

    // Reject stale cached frame, mismatched surface, mismatched generation, and old sequence
    assert!(!ctrl.on_frame(FrameIdentity {
        surface_id: SurfaceId(7),
        generation: WindowGeneration(3),
        frame_seq: 11,
        is_fresh: false,
    }));
    assert!(!ctrl.on_frame(FrameIdentity {
        surface_id: SurfaceId(8),
        generation: WindowGeneration(3),
        frame_seq: 11,
        is_fresh: true,
    }));
    assert!(!ctrl.on_frame(FrameIdentity {
        surface_id: SurfaceId(7),
        generation: WindowGeneration(2),
        frame_seq: 11,
        is_fresh: true,
    }));
    assert!(!ctrl.on_frame(FrameIdentity {
        surface_id: SurfaceId(7),
        generation: WindowGeneration(3),
        frame_seq: 10,
        is_fresh: true,
    }));
    assert!(ctrl.is_dimmed());

    // Fresh matching frame clears dim strictly
    assert!(ctrl.on_frame(FrameIdentity {
        surface_id: SurfaceId(7),
        generation: WindowGeneration(3),
        frame_seq: 11,
        is_fresh: true,
    }));
    assert!(!ctrl.is_dimmed());
    assert_eq!(
        ctrl.state(),
        BrightnessState::RestoredOnFreshFrame {
            surface_id: SurfaceId(7),
            generation: WindowGeneration(3),
            frame_seq: 11
        }
    );

    // Every stop reason halts retries immediately
    for reason in [
        ReconnectStopReason::Cancel,
        ReconnectStopReason::HostLocked,
        ReconnectStopReason::Revoked,
        ReconnectStopReason::ProcessExited,
    ] {
        ctrl.begin_reconnect(SurfaceId(7), WindowGeneration(3));
        ctrl.stop(reason);
        assert!(!ctrl.should_retry());
        assert_eq!(ctrl.state(), BrightnessState::Stopped { reason });
    }
}

#[test]
fn sessions_enforce_ownership_ubuntu_nested_isolation_macos_boundaries_and_mirror_handoff() {
    // Ubuntu nested Wayland launch plans
    let ubuntu_adapter = UbuntuNestedWaylandAdapter::new(
        NestedWaylandCompositor::WestonHeadless,
        "/run/user/1000",
        "/var/tmp/qm-profiles",
    );
    let vscode_plan = ubuntu_adapter.build_launch_plan("sess-1", "vscode", "/usr/bin/code", &[]);
    assert_eq!(vscode_plan.compositor_cmd, "weston");
    assert!(vscode_plan
        .compositor_args
        .contains(&"--backend=headless".to_string()));
    assert!(vscode_plan.xwayland_enabled);
    assert!(vscode_plan.dbus_run_session);
    assert_eq!(vscode_plan.launch_cmd, "dbus-run-session");
    assert!(vscode_plan
        .launch_args
        .iter()
        .any(|a| a.starts_with("--user-data-dir=")));
    assert_ne!(vscode_plan.wayland_display, "wayland-0");
    assert!(vscode_plan.env_vars.contains_key("XDG_RUNTIME_DIR"));
    assert!(vscode_plan
        .env_vars
        .contains_key("DBUS_SESSION_BUS_ADDRESS"));

    let ff_plan = ubuntu_adapter.build_launch_plan("sess-2", "firefox", "/usr/bin/firefox", &[]);
    assert!(ff_plan.launch_args.contains(&"--profile".to_string()));
    assert!(ff_plan.launch_args.contains(&"--no-remote".to_string()));

    let gtk_plan = ubuntu_adapter.build_launch_plan(
        "sess-3",
        "org.gnome.TextEditor",
        "gnome-text-editor",
        &[],
    );
    assert_eq!(
        UbuntuNestedWaylandAdapter::classify_app("org.gnome.TextEditor", "gnome-text-editor"),
        SingleInstanceAppKind::GtkApplication
    );
    assert_eq!(
        gtk_plan
            .env_vars
            .get("GAPPLICATION_ISOLATED")
            .map(String::as_str),
        Some("1")
    );

    // macOS 14.2+ boundary & no fake CGVirtualDisplay isolation
    let mac_old = MacOsSessionAdapter::new(13, 6);
    assert!(mac_old.desktop_supported());
    assert!(!mac_old.apps_supported());
    assert!(!mac_old.uses_cg_virtual_display_as_isolation());
    assert!(matches!(
        mac_old.route_session(false),
        Err(SessionError::UnsupportedOsVersion {
            required: OsVersion {
                major: 14,
                minor: 2,
                patch: 0
            },
            ..
        })
    ));

    let mac_new = MacOsSessionAdapter::new(14, 2);
    assert!(mac_new.apps_supported());
    assert!(matches!(
        mac_new.route_session(true),
        Err(SessionError::IndependentSessionUnavailable(_))
    ));
    let routing = mac_new.route_session(false).unwrap();
    assert_eq!(routing.ownership_mode, SessionOwnershipMode::SharedMirror);
    assert!(routing.requires_focus_arbitration);
    assert!(routing.independent_support.is_limited());

    // SessionProviderCore ownership binding, no silent fallback, and MirrorControlArbiter
    let mut mac_provider = SessionProviderCore::new(HostCapabilityMatrix::macos(14, 5));
    let ind_err =
        mac_provider.start_session("alice", "dev-1", SessionOwnershipMode::Independent, 100);
    assert!(matches!(
        ind_err,
        Err(SessionError::IndependentSessionUnavailable(ref msg))
        if !msg.en.is_empty() && !msg.pl.is_empty()
    ));

    let sess = mac_provider
        .start_session("alice", "dev-1", SessionOwnershipMode::SharedMirror, 100)
        .unwrap();
    // Unrelated owner denied
    assert!(matches!(
        mac_provider.attach_existing(&sess.session_id, "bob"),
        Err(SessionError::UnauthorizedOwner { .. })
    ));

    let arbiter = MirrorControlArbiter::new(5);
    assert_eq!(
        arbiter.evaluate_existing_window_attach(mac_provider.capabilities()),
        ExistingWindowAttachMode::Mirror
    );

    // Deliberate controller handoff: denied preserves original controller
    arbiter
        .request_handoff(&mut mac_provider, &sess.session_id, "dev-2")
        .unwrap();
    let denied = arbiter.resolve_handoff(&mut mac_provider, &sess.session_id, false);
    assert!(matches!(
        denied,
        Err(SessionError::HandoffDenied {
            ref preserved_controller,
            ..
        }) if preserved_controller == "dev-1"
    ));
    assert_eq!(
        mac_provider
            .get(&sess.session_id)
            .unwrap()
            .active_controller_id,
        "dev-1"
    );

    // Detached session retention caps background FPS
    let bg_fps = arbiter
        .detach_with_retention(&mut mac_provider, &sess.session_id, 500, 60_000, 60)
        .unwrap();
    assert_eq!(bg_fps, 5);
    assert_eq!(
        mac_provider.get(&sess.session_id).unwrap().render_fps_cap,
        5
    );
    mac_provider
        .attach_existing(&sess.session_id, "alice")
        .unwrap();
    assert_eq!(
        mac_provider.get(&sess.session_id).unwrap().render_fps_cap,
        60
    );
}
