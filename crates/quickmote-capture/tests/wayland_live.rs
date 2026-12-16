use std::fs;
use std::path::PathBuf;

use quickmote_capture::{
    build_wayland_gstreamer_caps, has_persisted_restore_token, mutter_cursor_mode,
    parse_wayland_bridge_control_line, wayland_live::wayland_gstreamer_pipeline_args, CaptureError,
    CapturePixelFormat, FileTokenStore, PortalCursorMode, PortalSourceType, RestoreTokenStore,
    WaylandBackendPreference, WaylandBridgeReady, WaylandPortalCaptureConfig,
    WaylandPortalFrameSource,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "quickmote-wayland-live-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn parse_wayland_bridge_control_line_parses_ready_and_error_variants() {
    let ready = parse_wayland_bridge_control_line(
        "READY node_id=74 stream_width=2560 stream_height=1600 used_restore_token=true display_picker_shown=false start_elapsed_ms=85 restore_token=tok_rotated_123\n",
    )
    .expect("valid READY line should parse");

    assert_eq!(
        ready,
        WaylandBridgeReady {
            backend: "xdg-desktop-portal".to_string(),
            pipewire_node_id: 74,
            stream_width: 2560,
            stream_height: 1600,
            used_restore_token: true,
            display_picker_shown: false,
            start_elapsed_ms: 85,
            restore_token: Some("tok_rotated_123".to_string()),
        }
    );

    let mutter_ready = parse_wayland_bridge_control_line(
        "READY backend=mutter-screencast node_id=81 stream_width=2560 stream_height=1600 used_restore_token=false display_picker_shown=false start_elapsed_ms=22 restore_token=",
    )
    .expect("Mutter READY line should parse");
    assert_eq!(mutter_ready.backend, "mutter-screencast");
    assert_eq!(mutter_ready.pipewire_node_id, 81);
    assert!(!mutter_ready.display_picker_shown);
    assert!(!mutter_ready.used_restore_token);
    assert_eq!(mutter_ready.restore_token, None);

    assert_eq!(mutter_cursor_mode(PortalCursorMode::Hidden), 0);
    assert_eq!(mutter_cursor_mode(PortalCursorMode::Embedded), 1);
    assert_eq!(mutter_cursor_mode(PortalCursorMode::Metadata), 2);
    assert_eq!(WaylandBackendPreference::Auto.as_str(), "auto");
    assert_eq!(WaylandBackendPreference::MutterDirect.as_str(), "mutter");
    assert_eq!(WaylandBackendPreference::XdgPortal.as_str(), "portal");

    let ready_no_token = parse_wayland_bridge_control_line(
        "READY node_id=91 stream_width=1920 stream_height=1080 used_restore_token=false display_picker_shown=true start_elapsed_ms=2300 restore_token=",
    )
    .expect("READY line with empty token should parse");
    assert_eq!(ready_no_token.restore_token, None);
    assert!(ready_no_token.display_picker_shown);

    assert!(matches!(
        parse_wayland_bridge_control_line("ERROR code=permission_denied msg=cancelled by user"),
        Err(CaptureError::PermissionDenied(msg)) if msg.contains("cancelled")
    ));
    assert!(matches!(
        parse_wayland_bridge_control_line("ERROR code=restore_token_rejected msg=stale token"),
        Err(CaptureError::RestoreTokenRejected(msg)) if msg.contains("stale token")
    ));
    assert!(matches!(
        parse_wayland_bridge_control_line("ERROR code=backend_unavailable msg=no portal"),
        Err(CaptureError::BackendUnavailable(msg)) if msg.contains("no portal")
    ));
    assert!(matches!(
        parse_wayland_bridge_control_line("GARBAGE line"),
        Err(CaptureError::Io(_))
    ));
}

#[test]
fn build_wayland_gstreamer_caps_and_unattended_connect_validate_inputs() {
    let (caps, fmt) =
        build_wayland_gstreamer_caps(1280, 720, 60, CapturePixelFormat::Bgra8).expect("valid caps");
    assert_eq!(fmt, "BGRA");
    assert_eq!(
        caps,
        "video/x-raw,format=BGRA,width=1280,height=720,framerate=60/1"
    );

    let (nv12_caps, nv12_fmt) =
        build_wayland_gstreamer_caps(1920, 1200, 60, CapturePixelFormat::Nv12)
            .expect("valid NV12 caps");
    assert_eq!(nv12_fmt, "NV12");
    assert_eq!(
        nv12_caps,
        "video/x-raw,format=NV12,width=1920,height=1200,framerate=60/1"
    );

    assert!(matches!(
        build_wayland_gstreamer_caps(1280, 720, 0, CapturePixelFormat::Bgra8),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_wayland_gstreamer_caps(1281, 720, 60, CapturePixelFormat::Nv12),
        Err(CaptureError::InvalidConfig(_))
    ));

    let temp_dir = unique_temp_dir("unattended-no-token");
    assert!(!has_persisted_restore_token(&temp_dir, "default").expect("check empty dir"));

    let err = WaylandPortalFrameSource::connect(WaylandPortalCaptureConfig {
        width: 1280,
        height: 720,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(5),
        profile: "default".to_string(),
        token_store_dir: temp_dir.clone(),
        source_types: vec![PortalSourceType::Monitor],
        cursor_mode: PortalCursorMode::Embedded,
        allow_interactive: false,
        start_timeout_secs: 3,
        backend_preference: WaylandBackendPreference::XdgPortal,
        connector: None,
    })
    .expect_err("unattended connect without restore_token must fail immediately without prompting");
    assert!(matches!(err, CaptureError::PermissionDenied(_)));

    let mut store = FileTokenStore::new(&temp_dir);
    store
        .save("default", "sample_token_value")
        .expect("save sample token");
    assert!(has_persisted_restore_token(&temp_dir, "default").expect("token should exist"));
    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn wayland_gstreamer_pipeline_args_includes_leaky_queue_and_unsynced_fdsink() {
    let mutter_args =
        wayland_gstreamer_pipeline_args(81, None, 1920, 1080, 60, CapturePixelFormat::Bgra8)
            .expect("valid mutter pipeline args");
    assert_eq!(
        mutter_args,
        vec![
            "-q",
            "pipewiresrc",
            "path=81",
            "do-timestamp=true",
            "!",
            "videoconvert",
            "n-threads=4",
            "!",
            "videoscale",
            "n-threads=4",
            "method=bilinear",
            "!",
            "video/x-raw,format=BGRA,width=1920,height=1080",
            "!",
            "queue",
            "leaky=downstream",
            "max-size-buffers=1",
            "max-size-bytes=0",
            "max-size-time=0",
            "!",
            "fdsink",
            "fd=1",
            "sync=false",
        ]
    );

    let portal_args =
        wayland_gstreamer_pipeline_args(74, Some(17), 1280, 720, 60, CapturePixelFormat::Nv12)
            .expect("valid portal pipeline args");
    assert_eq!(
        portal_args,
        vec![
            "-q",
            "pipewiresrc",
            "fd=17",
            "path=74",
            "do-timestamp=true",
            "!",
            "videoconvert",
            "n-threads=4",
            "!",
            "videoscale",
            "n-threads=4",
            "method=bilinear",
            "!",
            "video/x-raw,format=NV12,width=1280,height=720",
            "!",
            "queue",
            "leaky=downstream",
            "max-size-buffers=1",
            "max-size-bytes=0",
            "max-size-time=0",
            "!",
            "fdsink",
            "fd=1",
            "sync=false",
        ]
    );

    assert!(matches!(
        wayland_gstreamer_pipeline_args(0, None, 1280, 720, 60, CapturePixelFormat::Bgra8),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        wayland_gstreamer_pipeline_args(74, Some(-1), 1280, 720, 60, CapturePixelFormat::Bgra8),
        Err(CaptureError::InvalidConfig(_))
    ));
}
