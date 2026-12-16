use quickmote_capture::{
    build_pipewire_gstreamer_plan, build_x11grab_ffmpeg_plan, select_linux_capture_strategy,
    CaptureCommandPlan, CaptureError, CapturePixelFormat, CaptureSourceKind, ExperimentStatus,
    LinuxSessionContext, M1ExperimentMatrix, M1ScenarioId, M1ScenarioResult,
};

#[test]
fn pipewire_gstreamer_plan_builds_valid_pipeline_and_validates_inputs() {
    let plan: CaptureCommandPlan =
        build_pipewire_gstreamer_plan(42, 1920, 1080, 60, CapturePixelFormat::Nv12)
            .expect("valid pipewire plan");

    assert_eq!(plan.program, "gst-launch-1.0");
    assert_eq!(plan.kind, CaptureSourceKind::WaylandPortalPipeWire);
    assert!(!plan.description.is_empty());
    assert_eq!(
        plan.args,
        vec![
            "-q",
            "pipewiresrc",
            "path=42",
            "!",
            "videoconvert",
            "!",
            "video/x-raw,format=NV12,width=1920,height=1080,framerate=60/1",
            "!",
            "fdsink",
            "fd=1",
        ]
    );

    let bgra = build_pipewire_gstreamer_plan(7, 1280, 720, 30, CapturePixelFormat::Bgra8)
        .expect("bgra plan");
    assert!(bgra
        .args
        .contains(&"video/x-raw,format=BGRA,width=1280,height=720,framerate=30/1".into()));

    assert!(matches!(
        build_pipewire_gstreamer_plan(0, 1920, 1080, 60, CapturePixelFormat::Bgra8),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_pipewire_gstreamer_plan(42, 1919, 1080, 60, CapturePixelFormat::Nv12),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_pipewire_gstreamer_plan(42, 1920, 1080, 0, CapturePixelFormat::Rgb24),
        Err(CaptureError::InvalidConfig(_))
    ));
}

#[test]
fn x11grab_ffmpeg_plan_builds_valid_command_and_validates_inputs() {
    let plan = build_x11grab_ffmpeg_plan(":0.0", 1920, 1080, 60, CapturePixelFormat::Bgra8)
        .expect("valid x11grab plan");

    assert_eq!(plan.program, "ffmpeg");
    assert_eq!(plan.kind, CaptureSourceKind::X11Grab);
    assert!(!plan.description.is_empty());
    assert_eq!(
        plan.args,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "x11grab",
            "-framerate",
            "60",
            "-video_size",
            "1920x1080",
            "-i",
            ":0.0",
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "pipe:1",
        ]
    );

    assert!(matches!(
        build_x11grab_ffmpeg_plan("", 1920, 1080, 60, CapturePixelFormat::Bgra8),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_x11grab_ffmpeg_plan(":0", 1920, 1081, 60, CapturePixelFormat::Nv12),
        Err(CaptureError::InvalidConfig(_))
    ));
}

#[test]
fn linux_capture_strategy_models_all_session_states_explicitly() {
    let wayland_active = LinuxSessionContext {
        session_type: "wayland".into(),
        is_locked: false,
        has_active_user_session: true,
        connected_displays: 1,
        portal_available: true,
        pipewire_available: true,
        virtual_monitor_supported: false,
        x11_display: None,
    };
    assert_eq!(
        select_linux_capture_strategy(&wayland_active),
        Ok(CaptureSourceKind::WaylandPortalPipeWire)
    );

    let wayland_headless_virtual = LinuxSessionContext {
        connected_displays: 0,
        virtual_monitor_supported: true,
        ..wayland_active.clone()
    };
    assert_eq!(
        select_linux_capture_strategy(&wayland_headless_virtual),
        Ok(CaptureSourceKind::HeadlessVirtual)
    );

    let wayland_headless_no_virtual = LinuxSessionContext {
        connected_displays: 0,
        virtual_monitor_supported: false,
        ..wayland_active.clone()
    };
    assert!(matches!(
        select_linux_capture_strategy(&wayland_headless_no_virtual),
        Err(CaptureError::HeadlessNoVirtualOutput(_))
    ));

    let locked = LinuxSessionContext {
        is_locked: true,
        ..wayland_active.clone()
    };
    assert!(matches!(
        select_linux_capture_strategy(&locked),
        Err(CaptureError::SessionLocked(_))
    ));

    let no_session = LinuxSessionContext {
        has_active_user_session: false,
        ..wayland_active.clone()
    };
    assert!(matches!(
        select_linux_capture_strategy(&no_session),
        Err(CaptureError::NoActiveSession(_))
    ));

    let missing_portal = LinuxSessionContext {
        portal_available: false,
        ..wayland_active
    };
    assert!(matches!(
        select_linux_capture_strategy(&missing_portal),
        Err(CaptureError::BackendUnavailable(_))
    ));

    let x11_active = LinuxSessionContext {
        session_type: "x11".into(),
        is_locked: false,
        has_active_user_session: true,
        connected_displays: 1,
        portal_available: false,
        pipewire_available: false,
        virtual_monitor_supported: false,
        x11_display: Some(":0".into()),
    };
    assert_eq!(
        select_linux_capture_strategy(&x11_active),
        Ok(CaptureSourceKind::X11Grab)
    );

    let x11_no_display = LinuxSessionContext {
        x11_display: None,
        ..x11_active
    };
    assert!(matches!(
        select_linux_capture_strategy(&x11_no_display),
        Err(CaptureError::BackendUnavailable(_))
    ));
}

#[test]
fn m1_experiment_matrix_tracks_all_five_scenarios_honestly() {
    let all = M1ScenarioId::all();
    assert_eq!(all.len(), 5);
    assert_eq!(
        all.map(|s| s.as_str()),
        [
            "active-desktop-with-monitor",
            "reconnect-without-display-picker",
            "headless-no-monitor",
            "locked-screen",
            "no-active-session-and-post-reboot",
        ]
    );

    assert_eq!(ExperimentStatus::Passed.as_str(), "PASSED");
    assert_eq!(ExperimentStatus::Failed.as_str(), "FAILED");
    assert_eq!(ExperimentStatus::Unverified.as_str(), "UNVERIFIED");

    let matrix = M1ExperimentMatrix::unverified_for_non_linux(
        "macos-aarch64",
        "requires real Ubuntu Wayland/X11 host",
    );
    assert_eq!(matrix.host_platform, "macos-aarch64");
    assert!(matrix.all_scenarios_present());
    assert_eq!(matrix.scenarios.len(), 5);
    for entry in &matrix.scenarios {
        assert_eq!(entry.status, ExperimentStatus::Unverified);
        assert_eq!(entry.reason, "requires real Ubuntu Wayland/X11 host");
    }

    // Missing scenario must report all_scenarios_present() == false.
    let incomplete = M1ExperimentMatrix {
        host_platform: "linux-x86_64".into(),
        scenarios: vec![M1ScenarioResult {
            scenario: M1ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Passed,
            evidence: "pipewire node 42 captured 120 frames".into(),
            reason: String::new(),
        }],
    };
    assert!(!incomplete.all_scenarios_present());
}
