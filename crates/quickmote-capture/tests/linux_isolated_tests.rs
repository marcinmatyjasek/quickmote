use std::io::{self, Cursor, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use quickmote_capture::{
    build_x11_gst_pipeline_desc, encode_qmeh_frame, parse_x11_encoded_control_line, CaptureError,
    CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, DirectEncoderKind,
    DirectEncoderPreference, DirectVideoCodec, EncodedFrameSource, IsolatedKioskConfig,
    IsolatedKioskSession, X11EncodedCaptureSource, X11EncodedReady, X11_ENCODED_BRIDGE_SCRIPT,
};

#[derive(Clone, Default)]
struct SharedBufferWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl SharedBufferWriter {
    fn contents(&self) -> String {
        let guard = self.buf.lock().expect("lock writer buffer");
        String::from_utf8_lossy(&guard).into_owned()
    }
}

impl Write for SharedBufferWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut guard = self.buf.lock().expect("lock writer buffer");
        guard.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn isolated_kiosk_config_defaults_are_valid() {
    let cfg = IsolatedKioskConfig::default();
    assert_eq!(cfg.width, 1280);
    assert_eq!(cfg.height, 800);
    assert_eq!(cfg.fps, 60);
    assert_eq!(cfg.encoder_preference, DirectEncoderPreference::Auto);
    assert_eq!(cfg.bitrate_kbps, 12_000);
    assert_eq!(cfg.gop_size, 120);
    assert!(!cfg.show_cursor);
    assert_eq!(cfg.max_frames, None);
    assert_eq!(cfg.start_timeout_secs, 15);
    assert!(cfg.validate().is_ok());
}

#[test]
fn isolated_kiosk_config_rejects_invalid_dimensions_and_rates() {
    let zero_w = IsolatedKioskConfig {
        width: 0,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        zero_w.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let zero_h = IsolatedKioskConfig {
        height: 0,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        zero_h.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let tiny_w = IsolatedKioskConfig {
        width: 62,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        tiny_w.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let tiny_h = IsolatedKioskConfig {
        height: 32,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        tiny_h.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let odd_w = IsolatedKioskConfig {
        width: 1281,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        odd_w.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let odd_h = IsolatedKioskConfig {
        height: 799,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        odd_h.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let zero_fps = IsolatedKioskConfig {
        fps: 0,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        zero_fps.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let zero_bitrate = IsolatedKioskConfig {
        bitrate_kbps: 0,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        zero_bitrate.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let zero_gop = IsolatedKioskConfig {
        gop_size: 0,
        ..IsolatedKioskConfig::default()
    };
    assert!(matches!(
        zero_gop.validate(),
        Err(CaptureError::InvalidConfig(_))
    ));

    let min_valid = IsolatedKioskConfig {
        width: 64,
        height: 64,
        fps: 1,
        bitrate_kbps: 500,
        gop_size: 1,
        ..IsolatedKioskConfig::default()
    };
    assert!(min_valid.validate().is_ok());
}

#[test]
fn build_isolated_app_command_for_native_gtk_app() {
    let xdg = Path::new("/run/user/1000");
    let (program, args, env) = IsolatedKioskSession::build_isolated_app_command(
        "gnome-calculator",
        &["--mode=basic".to_string()],
        "qm-app-42-1",
        xdg,
    );

    assert_eq!(program, "gnome-calculator");
    assert_eq!(args, vec!["--mode=basic"]);
    assert!(env.contains(&("WAYLAND_DISPLAY".to_string(), "qm-app-42-1".to_string())));
    assert!(env.contains(&("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string())));
    assert!(env.contains(&("GDK_BACKEND".to_string(), "wayland,x11".to_string())));
    assert!(env.contains(&("QT_QPA_PLATFORM".to_string(), "wayland;xcb".to_string())));
    assert!(env.contains(&("MOZ_ENABLE_WAYLAND".to_string(), "1".to_string())));
    assert!(env.contains(&(
        "ELECTRON_OZONE_PLATFORM_HINT".to_string(),
        "wayland".to_string()
    )));
    assert!(env.contains(&("NIXOS_OZONE_WL".to_string(), "1".to_string())));
    assert!(!args.iter().any(|arg| arg.contains("--ozone-platform")));
}

#[test]
fn build_isolated_app_command_injects_flatpak_wayland_flags_after_run() {
    let xdg = Path::new("/tmp/qm-xdg-test");
    let input_args = vec![
        "run".to_string(),
        "--branch=stable".to_string(),
        "app.zen_browser.zen".to_string(),
    ];

    let (program, args, env) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/flatpak",
        &input_args,
        "qm-app-99-2",
        xdg,
    );

    assert_eq!(program, "/usr/bin/flatpak");
    assert_eq!(args[0], "run");
    assert_eq!(args[1], "--socket=wayland");
    assert_eq!(args[2], "--env=WAYLAND_DISPLAY=qm-app-99-2");
    assert_eq!(args[3], "--env=GDK_BACKEND=wayland");
    assert_eq!(args[4], "--env=MOZ_ENABLE_WAYLAND=1");
    assert_eq!(args[5], "--env=ELECTRON_OZONE_PLATFORM_HINT=wayland");
    assert_eq!(args[6], "--branch=stable");
    assert_eq!(args[7], "app.zen_browser.zen");
    assert_eq!(args.len(), 8);
    assert!(env.contains(&("WAYLAND_DISPLAY".to_string(), "qm-app-99-2".to_string())));

    // Calling again when flags are already present must not duplicate them.
    let (_, dedup_args, _) =
        IsolatedKioskSession::build_isolated_app_command("flatpak", &args, "qm-app-99-2", xdg);
    assert_eq!(dedup_args, args);
}

#[test]
fn build_isolated_app_command_injects_electron_ozone_flag_without_duplication() {
    let xdg = Path::new("/run/user/1000");

    let (program, args, env) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/lib/claude-desktop/claude-desktop",
        &["--no-first-run".to_string()],
        "qm-app-7-3",
        xdg,
    );
    assert_eq!(program, "/usr/lib/claude-desktop/claude-desktop");
    assert_eq!(args, vec!["--no-first-run", "--ozone-platform=wayland"]);
    assert!(env.contains(&(
        "ELECTRON_OZONE_PLATFORM_HINT".to_string(),
        "wayland".to_string()
    )));

    // Already present: do not duplicate.
    let (_, already_present, _) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/lib/claude-desktop/claude-desktop",
        &["--ozone-platform=wayland".to_string()],
        "qm-app-7-3",
        xdg,
    );
    assert_eq!(already_present, vec!["--ozone-platform=wayland"]);

    // Flatpak Electron app gets both Flatpak Wayland overrides and --ozone-platform=wayland.
    let (_, flatpak_electron, _) = IsolatedKioskSession::build_isolated_app_command(
        "flatpak",
        &["run".to_string(), "md.obsidian.Obsidian".to_string()],
        "qm-app-7-4",
        xdg,
    );
    assert_eq!(flatpak_electron[0], "run");
    assert!(flatpak_electron.contains(&"--socket=wayland".to_string()));
    assert!(flatpak_electron.contains(&"--env=WAYLAND_DISPLAY=qm-app-7-4".to_string()));
    assert_eq!(
        flatpak_electron.last().map(String::as_str),
        Some("--ozone-platform=wayland")
    );
}

#[test]
fn build_x11_gst_pipeline_desc_supports_nvenc_vaapi_and_x264() {
    let nvenc_hevc = build_x11_gst_pipeline_desc(
        ":97",
        1280,
        800,
        60,
        false,
        DirectEncoderKind::Nvenc,
        DirectVideoCodec::Hevc,
        12_000,
        120,
    );
    assert!(nvenc_hevc.contains("ximagesrc display-name=:97 use-damage=false show-pointer=false"));
    assert!(nvenc_hevc.contains("video/x-raw,framerate=60/1"));
    assert!(nvenc_hevc.contains("videoconvert"));
    assert!(nvenc_hevc.contains("format=NV12,width=1280,height=800"));
    assert!(nvenc_hevc.contains("nvh265enc"));
    assert!(nvenc_hevc.contains("bitrate=12000"));
    assert!(nvenc_hevc.contains("gop-size=120"));
    assert!(nvenc_hevc.contains("h265parse"));
    assert!(nvenc_hevc.contains("video/x-h265,stream-format=byte-stream,alignment=au"));
    assert!(nvenc_hevc.contains("appsink"));

    let nvenc_h264 = build_x11_gst_pipeline_desc(
        ":97",
        1920,
        1080,
        60,
        true,
        DirectEncoderKind::Nvenc,
        DirectVideoCodec::H264,
        15_000,
        120,
    );
    assert!(nvenc_h264.contains("ximagesrc display-name=:97 use-damage=false show-pointer=true"));
    assert!(nvenc_h264.contains("nvh264enc"));
    assert!(nvenc_h264.contains("h264parse"));
    assert!(nvenc_h264.contains("video/x-h264,stream-format=byte-stream,alignment=au"));

    let vaapi_h264 = build_x11_gst_pipeline_desc(
        ":98",
        1280,
        800,
        30,
        false,
        DirectEncoderKind::VaApi,
        DirectVideoCodec::H264,
        8_000,
        60,
    );
    assert!(vaapi_h264.contains("ximagesrc display-name=:98 use-damage=false show-pointer=false"));
    assert!(vaapi_h264.contains("video/x-raw,framerate=30/1"));
    assert!(vaapi_h264.contains("format=NV12,width=1280,height=800"));
    assert!(vaapi_h264.contains("vaapih264enc"));
    assert!(vaapi_h264.contains("bitrate=8000"));
    assert!(vaapi_h264.contains("h264parse"));

    let x264 = build_x11_gst_pipeline_desc(
        ":99",
        1280,
        720,
        60,
        true,
        DirectEncoderKind::X264,
        DirectVideoCodec::H264,
        6_000,
        120,
    );
    assert!(x264.contains("ximagesrc display-name=:99 use-damage=false show-pointer=true"));
    assert!(x264.contains("format=I420,width=1280,height=720"));
    assert!(x264.contains("x264enc"));
    assert!(x264.contains("tune=zerolatency"));
    assert!(x264.contains("h264parse"));
}

#[test]
fn parse_x11_encoded_control_line_parses_ready_and_errors() {
    let ready = parse_x11_encoded_control_line(
        "READY_ENCODED encoder=nvenc codec=hevc width=1280 height=800 fps=60 display=:97",
    )
    .expect("READY_ENCODED should parse");
    assert_eq!(
        ready,
        X11EncodedReady {
            encoder: DirectEncoderKind::Nvenc,
            codec: DirectVideoCodec::Hevc,
            width: 1280,
            height: 800,
            fps: 60,
            display: ":97".to_string(),
        }
    );

    let err_enc = parse_x11_encoded_control_line(
        "ERROR code=encoder_unavailable msg=no GStreamer encoder found",
    )
    .expect_err("ERROR should map to BackendUnavailable");
    assert!(matches!(err_enc, CaptureError::BackendUnavailable(_)));

    let err_cfg = parse_x11_encoded_control_line("ERROR code=invalid_config msg=bad fps")
        .expect_err("invalid_config should map to InvalidConfig");
    assert!(matches!(err_cfg, CaptureError::InvalidConfig(_)));

    let err_bad = parse_x11_encoded_control_line("UNEXPECTED output")
        .expect_err("unexpected line should fail");
    assert!(matches!(err_bad, CaptureError::Io(_)));
}

#[test]
fn x11_encoded_capture_source_streams_qmeh_and_control_commands() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(
        &encode_qmeh_frame(true, 1_000, 2_500, &[0, 0, 0, 1, 0x40, 0x01]).expect("frame 0"),
    );
    bytes.extend_from_slice(
        &encode_qmeh_frame(false, 800, 1_500, &[0, 0, 0, 1, 0x02, 0x01]).expect("frame 1"),
    );

    let writer = SharedBufferWriter::default();
    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::LinuxIsolatedKiosk,
        width: 1280,
        height: 800,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "isolated-kiosk::97:nvenc-hevc (1280x800)".to_string(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    let mut source = X11EncodedCaptureSource::from_reader(
        info,
        DirectEncoderKind::Nvenc,
        DirectVideoCodec::Hevc,
        12_000,
        Box::new(Cursor::new(bytes)),
        Some(Box::new(writer.clone())),
    );

    assert_eq!(source.info().kind, CaptureSourceKind::LinuxIsolatedKiosk);
    assert_eq!(source.info().kind.as_str(), "linux-isolated-kiosk");
    assert_eq!(source.encoder_kind(), DirectEncoderKind::Nvenc);
    assert_eq!(source.codec(), DirectVideoCodec::Hevc);
    assert_eq!(source.initial_bitrate_kbps(), Some(12_000));

    let kf_trigger = source.keyframe_trigger().expect("keyframe trigger");
    let br_trigger = source.bitrate_trigger().expect("bitrate trigger");
    let stop_trigger = source.stop_trigger().expect("stop trigger");

    source.request_keyframe().expect("request_keyframe");
    kf_trigger().expect("keyframe_trigger");
    br_trigger(18_000).expect("bitrate_trigger");
    assert_eq!(source.initial_bitrate_kbps(), Some(18_000));
    assert!(matches!(br_trigger(0), Err(CaptureError::InvalidConfig(_))));

    let f0 = source.next_encoded_frame().expect("frame 0");
    assert_eq!(f0.sequence, 0);
    assert!(f0.is_keyframe);
    assert_eq!(f0.payload, vec![0, 0, 0, 1, 0x40, 0x01]);

    let f1 = source.next_encoded_frame().expect("frame 1");
    assert_eq!(f1.sequence, 1);
    assert!(!f1.is_keyframe);
    assert_eq!(f1.payload, vec![0, 0, 0, 1, 0x02, 0x01]);

    assert_eq!(source.next_encoded_frame(), Err(CaptureError::EndOfStream));
    stop_trigger();

    let sent = writer.contents();
    assert!(sent.contains("KEYFRAME\n"));
    assert!(sent.contains("BITRATE 18000\n"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("ximagesrc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("READY_ENCODED"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("QMEH"));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_isolated_kiosk_session_reports_unsupported_platform() {
    assert!(!IsolatedKioskSession::is_available());
    let err = IsolatedKioskSession::start(1280, 800)
        .expect_err("non-Linux host must return UnsupportedPlatform");
    assert!(matches!(err, CaptureError::UnsupportedPlatform(_)));
}

#[test]
fn embedded_x11_bridge_script_is_valid_python_and_has_required_elements() {
    use std::process::{Command, Stdio};

    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("ximagesrc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("use-damage"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("show-pointer"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("nvh265enc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("nvh264enc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("vaapih264enc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("x264enc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("KEYFRAME"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("BITRATE "));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("READY_ENCODED "));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("QMEH"));

    let mut child = Command::new("python3")
        .args([
            "-c",
            "import ast, sys; src = sys.stdin.read(); ast.parse(src); compile(src, '<x11-bridge>', 'exec')",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 must be available to syntax-check embedded X11 bridge script");

    {
        let stdin = child.stdin.as_mut().expect("python3 stdin");
        stdin
            .write_all(X11_ENCODED_BRIDGE_SCRIPT.as_bytes())
            .expect("write script to python3 stdin");
    }

    let output = child
        .wait_with_output()
        .expect("wait for python3 ast.parse");
    assert!(
        output.status.success(),
        "embedded X11 Python bridge script failed ast.parse: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
