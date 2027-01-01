use std::io::{self, Cursor, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use quickmote_capture::{
    app_needs_user_systemd_runtime, build_app_scope_unit_name, build_pw_cli_null_sink_props,
    build_systemd_run_scope_args, build_x11_gst_pipeline_desc, encode_qmea_packet,
    encode_qmeh_frame, isolated_audio_sink_name, parse_pactl_loaded_module_id,
    parse_pw_cli_node_id, parse_x11_encoded_control_line, CaptureError, CapturePixelFormat,
    CaptureSourceInfo, CaptureSourceKind, DirectEncoderKind, DirectEncoderPreference,
    DirectVideoCodec, EncodedAudioPacket, EncodedFrameSource, IsolatedKioskConfig,
    IsolatedKioskSession, X11EncodedCaptureSource, X11EncodedReady, ENCODED_AUDIO_CODEC_OPUS,
    X11_ENCODED_BRIDGE_SCRIPT,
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
    assert_eq!(args[1], "--die-with-parent");
    assert_eq!(args[2], "--socket=wayland");
    assert_eq!(args[3], "--env=WAYLAND_DISPLAY=qm-app-99-2");
    assert_eq!(args[4], "--env=GDK_BACKEND=wayland");
    assert_eq!(args[5], "--env=MOZ_ENABLE_WAYLAND=1");
    assert_eq!(args[6], "--env=ELECTRON_OZONE_PLATFORM_HINT=wayland");
    assert_eq!(args[7], "--branch=stable");
    assert_eq!(args[8], "app.zen_browser.zen");
    assert_eq!(args.len(), 9);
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
    assert_eq!(
        args,
        vec![
            "--no-first-run",
            "--user-data-dir=/run/user/1000/profile",
            "--ozone-platform=wayland"
        ]
    );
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
    assert_eq!(
        already_present,
        vec![
            "--ozone-platform=wayland",
            "--user-data-dir=/run/user/1000/profile"
        ]
    );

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
    assert!(flatpak_electron.contains(&"--user-data-dir=/tmp/qm-app-7-4-profile".to_string()));
    assert_eq!(
        flatpak_electron.last().map(String::as_str),
        Some("--ozone-platform=wayland")
    );
}

#[test]
fn build_isolated_app_command_keeps_gnome_terminal_and_ptyxis_isolated_without_exiting() {
    let xdg = Path::new("/run/user/1000/qm-app-7-5");

    let (gt_prog, gt_args, _) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/gnome-terminal",
        &["--".to_string(), "bash".to_string()],
        "qm-app-7-5",
        xdg,
    );
    assert_eq!(gt_prog, "/usr/bin/gnome-terminal");
    assert_eq!(gt_args, vec!["--wait", "--", "bash"]);

    let (_, gt_dedup, _) = IsolatedKioskSession::build_isolated_app_command(
        "gnome-terminal",
        &["--wait".to_string()],
        "qm-app-7-5",
        xdg,
    );
    assert_eq!(gt_dedup, vec!["--wait"]);

    let (px_prog, px_args, _) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/ptyxis",
        &["--new-window".to_string()],
        "qm-app-7-5",
        xdg,
    );
    assert_eq!(px_prog, "/usr/bin/ptyxis");
    assert_eq!(px_args, vec!["--standalone", "--new-window"]);

    let (_, px_short, _) = IsolatedKioskSession::build_isolated_app_command(
        "ptyxis",
        &["-s".to_string(), "--".to_string(), "zsh".to_string()],
        "qm-app-7-5",
        xdg,
    );
    assert_eq!(px_short, vec!["-s", "--", "zsh"]);
}

#[test]
fn kiosk_replaces_physical_browser_flags_and_preserves_ordinary_document_arguments() {
    let runtime = Path::new("/tmp/qm-test");
    let (_, args, _) = IsolatedKioskSession::build_isolated_app_command(
        "chromium",
        &[
            "--user-data-dir=/old",
            "--ozone-platform",
            "x11",
            "--user-data-dir",
            "/other",
            "--",
            "document",
        ]
        .map(String::from),
        "qm-test",
        runtime,
    );
    assert_eq!(
        args,
        [
            "--user-data-dir=/tmp/qm-test/profile",
            "--ozone-platform=wayland",
            "--",
            "document"
        ]
    );

    let (_, args, _) = IsolatedKioskSession::build_isolated_app_command(
        "text-editor",
        &["code.txt".into()],
        "qm-test",
        runtime,
    );
    assert_eq!(args, ["code.txt"]);
}

#[test]
fn firefox_uses_a_private_profile_and_does_not_activate_the_desktop_browser() {
    let (_, args, _) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/firefox",
        &[],
        "qm-test",
        Path::new("/tmp/qm-test"),
    );
    assert_eq!(args, ["--no-remote", "--profile", "/tmp/qm-test/profile"]);
}

#[test]
fn allocate_wayland_socket_name_uses_snap_compatible_high_numbers_and_skips_occupied() {
    let dir = std::env::temp_dir().join(format!("qm-wayland-alloc-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let first = IsolatedKioskSession::allocate_wayland_socket_name(Some(&dir), 1234, 1);
    let first_num: u64 = first
        .strip_prefix("wayland-")
        .expect("wayland-<N> prefix")
        .parse()
        .expect("numeric suffix");
    assert!((100..900).contains(&first_num), "unexpected socket {first}");

    // Occupying the socket file forces the allocator to pick the next free number.
    std::fs::write(dir.join(&first), b"").unwrap();
    let second = IsolatedKioskSession::allocate_wayland_socket_name(Some(&dir), 1234, 1);
    assert_ne!(second, first);

    // Occupying the `.lock` file alone also reserves that slot.
    std::fs::write(dir.join(format!("{second}.lock")), b"").unwrap();
    let third = IsolatedKioskSession::allocate_wayland_socket_name(Some(&dir), 1234, 1);
    assert_ne!(third, first);
    assert_ne!(third, second);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snap_invocations_and_env_wrappers_are_detected_and_configured_safely() {
    let xdg = Path::new("/run/user/1000/qm-app-99-1");

    let snap_store_args = vec![
        "BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/snap-store_snap-store.desktop"
            .to_string(),
        "/snap/bin/snap-store".to_string(),
    ];
    assert!(IsolatedKioskSession::is_snap_invocation(
        "env",
        &snap_store_args
    ));
    assert!(IsolatedKioskSession::is_snap_invocation(
        "/snap/bin/snap-store",
        &[]
    ));
    assert!(IsolatedKioskSession::is_snap_invocation(
        "/usr/bin/snap",
        &["run".into(), "firefox".into()]
    ));
    assert!(!IsolatedKioskSession::is_snap_invocation(
        "/usr/bin/firefox",
        &[]
    ));
    assert!(!IsolatedKioskSession::is_snap_invocation(
        "env",
        &["FOO=1".into(), "/usr/bin/ptyxis".into()]
    ));

    // Snap scope tag resolution matches snapd's cgroup tag naming.
    assert_eq!(
        IsolatedKioskSession::snap_scope_tag("/snap/bin/firefox", &[]).as_deref(),
        Some("snap.firefox.firefox")
    );
    assert_eq!(
        IsolatedKioskSession::snap_scope_tag("/snap/bin/snap-store", &[]).as_deref(),
        Some("snap.snap-store.snap-store")
    );
    assert_eq!(
        IsolatedKioskSession::snap_scope_tag("/snap/bin/snap-store.show-updates", &[]).as_deref(),
        Some("snap.snap-store.show-updates")
    );
    assert_eq!(
        IsolatedKioskSession::snap_scope_tag(
            "/usr/bin/snap",
            &["run".into(), "--shell".into(), "firefox".into()]
        )
        .as_deref(),
        Some("snap.firefox.firefox")
    );

    // App Center snap preserves env wrapper, gets host XDG_RUNTIME_DIR and Snap-compatible WAYLAND_DISPLAY.
    let host_xdg = Path::new("/run/user/1000");
    let (prog, args, env) = IsolatedKioskSession::build_isolated_app_command_with_host_runtime(
        "env",
        &snap_store_args,
        "wayland-105",
        xdg,
        Some(host_xdg),
    );
    assert_eq!(prog, "env");
    assert_eq!(args, snap_store_args);
    assert!(env.contains(&("WAYLAND_DISPLAY".to_string(), "wayland-105".to_string())));
    assert!(env.contains(&("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string())));

    // Chromium/Electron snap uses private /tmp profile (reachable inside snap-private-tmp)
    // and places flags after the wrapped Snap binary, not before `env` assignments.
    let snap_code_args = vec![
        "BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/code_code.desktop".to_string(),
        "/snap/bin/code".to_string(),
    ];
    let (_, code_args, _) = IsolatedKioskSession::build_isolated_app_command(
        "env",
        &snap_code_args,
        "wayland-106",
        xdg,
    );
    assert_eq!(
        code_args,
        vec![
            snap_code_args[0].as_str(),
            "/snap/bin/code",
            "--user-data-dir=/tmp/wayland-106-profile",
            "--ozone-platform=wayland",
        ]
    );

    // Firefox snap adds --no-remote and an AppArmor-permitted temp profile under
    // `/run/user/<uid>/snap.firefox/qm-prof-...` when host_runtime_dir is known.
    let snap_ff_args = vec![
        "BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/firefox_firefox.desktop"
            .to_string(),
        "/snap/bin/firefox".to_string(),
    ];
    let (_, ff_args, ff_env) = IsolatedKioskSession::build_isolated_app_command_with_host_runtime(
        "env",
        &snap_ff_args,
        "wayland-107",
        xdg,
        Some(host_xdg),
    );
    assert_eq!(
        ff_args,
        vec![
            snap_ff_args[0].as_str(),
            "/snap/bin/firefox",
            "--no-remote",
            "--profile",
            "/run/user/1000/snap.firefox/qm-prof-qm-app-99-1",
        ]
    );
    assert!(ff_env.contains(&("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string())));

    // Without host_runtime_dir, Firefox snap omits unreachable host profile paths.
    let (_, ff_no_host_args, _) =
        IsolatedKioskSession::build_isolated_app_command("env", &snap_ff_args, "wayland-107", xdg);
    assert_eq!(
        ff_no_host_args,
        vec![snap_ff_args[0].as_str(), "/snap/bin/firefox", "--no-remote"]
    );

    // Flatpak Zed gets --die-with-parent, --env=ZED_ALLOW_EMULATED_GPU=1, and --foreground
    // after dev.zed.Zed so dbus-run-session stays alive and GPUI runs cleanly on Pixman wl_shm.
    let (_, zed_args, zed_env) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/flatpak",
        &[
            "run".into(),
            "--branch=stable".into(),
            "--arch=x86_64".into(),
            "--command=zed-wrapper".into(),
            "dev.zed.Zed".into(),
        ],
        "wayland-109",
        xdg,
    );
    assert!(zed_args.contains(&"--die-with-parent".to_string()));
    assert!(zed_args.contains(&"--env=ZED_ALLOW_EMULATED_GPU=1".to_string()));
    assert!(zed_env.contains(&("ZED_ALLOW_EMULATED_GPU".to_string(), "1".to_string())));
    assert_eq!(zed_args.last().map(String::as_str), Some("--foreground"));
    assert_eq!(zed_args[zed_args.len() - 2].as_str(), "dev.zed.Zed");

    // Re-running command builder with flags already present does not duplicate ZED_ALLOW_EMULATED_GPU.
    let (_, zed_dedup_args, _) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/flatpak",
        &zed_args,
        "wayland-109",
        xdg,
    );
    assert_eq!(
        zed_dedup_args
            .iter()
            .filter(|a| a.starts_with("--env=ZED_ALLOW_EMULATED_GPU="))
            .count(),
        1
    );

    // Native Zed also gets --foreground and ZED_ALLOW_EMULATED_GPU=1 without duplication.
    let (_, native_zed, native_zed_env) = IsolatedKioskSession::build_isolated_app_command(
        "/usr/bin/zed",
        &["project".into()],
        "wayland-110",
        xdg,
    );
    assert_eq!(native_zed, vec!["--foreground", "project"]);
    assert!(native_zed_env.contains(&("ZED_ALLOW_EMULATED_GPU".to_string(), "1".to_string())));

    // Non-Zed apps do not receive ZED_ALLOW_EMULATED_GPU.
    let (_, ptyxis_args, ptyxis_env) = IsolatedKioskSession::build_isolated_app_command(
        "env",
        &["GTK_THEME=Adwaita".into(), "/usr/bin/ptyxis".into()],
        "wayland-108",
        xdg,
    );
    assert_eq!(
        ptyxis_args,
        vec!["GTK_THEME=Adwaita", "/usr/bin/ptyxis", "--standalone"]
    );
    assert!(!ptyxis_env
        .iter()
        .any(|(k, _)| k == "ZED_ALLOW_EMULATED_GPU"));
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
    bytes.extend_from_slice(b"QMSZ");
    bytes.extend_from_slice(&1920u16.to_le_bytes());
    bytes.extend_from_slice(&1080u16.to_le_bytes());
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
    source.request_resize(1920, 1080).unwrap();
    for (w, h) in [(0, 720), (1921, 1080), (2562, 720), (1280, 1602)] {
        assert!(matches!(
            source.request_resize(w, h),
            Err(CaptureError::InvalidConfig(_))
        ));
    }
    assert_eq!(source.initial_bitrate_kbps(), Some(18_000));
    assert!(matches!(br_trigger(0), Err(CaptureError::InvalidConfig(_))));

    let f0 = source.next_encoded_frame().expect("frame 0");
    assert_eq!((source.info().width, source.info().height), (1280, 800));
    assert_eq!(f0.sequence, 0);
    assert!(f0.is_keyframe);
    assert_eq!(f0.payload, vec![0, 0, 0, 1, 0x40, 0x01]);

    let f1 = source.next_encoded_frame().expect("frame 1");
    assert_eq!((source.info().width, source.info().height), (1920, 1080));
    assert_eq!(f1.sequence, 1);
    assert!(!f1.is_keyframe);
    assert_eq!(f1.payload, vec![0, 0, 0, 1, 0x02, 0x01]);

    assert_eq!(source.next_encoded_frame(), Err(CaptureError::EndOfStream));
    stop_trigger();

    let sent = writer.contents();
    assert!(sent.contains("KEYFRAME\n"));
    assert!(sent.contains("BITRATE 18000\n"));
    assert_eq!(sent.matches("RESIZE ").count(), 1);
    assert!(sent.contains("RESIZE 1920 1080\n"));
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
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("weston-debug"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("parse_weston_app_view_sizes"));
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

#[test]
fn embedded_x11_bridge_parses_weston_scene_graph_views() {
    use std::process::{Command, Stdio};

    let harness = r#"
import ast, re, sys

src = sys.stdin.read()
tree = ast.parse(src)
fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "parse_weston_app_view_sizes")
ns = {"re": re}
exec(compile(ast.Module(body=[fn], type_ignores=[]), "<bridge>", "exec"), ns)
parse = ns["parse_weston_app_view_sizes"]

sample = """
Layer 1 (pos 0x10000000):
    View 0 (role wl_pointer-cursor, PID 100, surface ID 5):
        width: 32, height: 32
Layer 3 (pos 0x50000000):
    View 0 (role xdg_toplevel, PID 200, surface ID 12):
        position: (-410, -100) -> (690, 700)
        width: 1100, height: 800
    View 1 (role wl_subsurface, PID 200, surface ID 15):
        position: (-410, -100) -> (1510, 900)
        width: 1920, height: 1000
    View 2 (role xwayland, PID 300, surface ID 18):
        not mapped
        width: 2000, height: 1200
Layer 4 (pos 0x0):
    View 0 (role kiosk-shell-background, PID 100, surface ID 1):
        width: 1920, height: 1000
"""
assert parse(sample) == [(1100, 800), (1920, 1000)], parse(sample)
"#;

    let mut child = Command::new("python3")
        .args(["-c", harness])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 must be available");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(X11_ENCODED_BRIDGE_SCRIPT.as_bytes())
        .expect("write script");
    let output = child.wait_with_output().expect("wait for python3");
    assert!(
        output.status.success(),
        "weston scene-graph parser test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn systemd_scope_args_wrap_snap_flatpak_and_native_with_fast_stop_and_collect_mode() {
    let snap_unit = build_app_scope_unit_name(
        "/snap/bin/firefox",
        &[],
        4242,
        7,
        0,
        "11111111-2222-4333-8444-555555555555",
    );
    assert_eq!(
        snap_unit,
        "snap.firefox.firefox-11111111-2222-4333-8444-555555555555.scope"
    );

    let flatpak_unit = build_app_scope_unit_name(
        "/usr/bin/flatpak",
        &["run".into(), "dev.zed.Zed".into()],
        4242,
        7,
        1,
        "unused-uuid",
    );
    assert_eq!(flatpak_unit, "quickmote-app-4242-7-1.scope");

    let native_unit =
        build_app_scope_unit_name("/usr/bin/gnome-calculator", &[], 4242, 7, 2, "unused-uuid");
    assert_eq!(native_unit, "quickmote-app-4242-7-2.scope");

    let args = build_systemd_run_scope_args(
        &flatpak_unit,
        &["DISPLAY", "DBUS_SESSION_BUS_ADDRESS"],
        &[
            ("WAYLAND_DISPLAY".into(), "wayland-105".into()),
            ("PULSE_SINK".into(), "qm_app_4242_7".into()),
        ],
        Some(Path::new(
            "/run/user/1000/qm-app-4242-7/dbus-session-1.conf",
        )),
        "/usr/bin/flatpak",
        &["run".into(), "dev.zed.Zed".into()],
    );

    assert_eq!(
        &args[..9],
        &[
            "--user",
            "--scope",
            "--unit=quickmote-app-4242-7-1.scope",
            "-p",
            "TimeoutStopSec=2s",
            "-p",
            "CollectMode=inactive-or-failed",
            "--",
            "env",
        ]
    );
    assert!(args.windows(2).any(|w| w == ["-u", "DISPLAY"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["-u", "DBUS_SESSION_BUS_ADDRESS"]));
    assert!(args.contains(&"WAYLAND_DISPLAY=wayland-105".to_string()));
    assert!(args.contains(&"PULSE_SINK=qm_app_4242_7".to_string()));
    assert!(args.contains(&"dbus-run-session".to_string()));
    assert!(args
        .contains(&"--config-file=/run/user/1000/qm-app-4242-7/dbus-session-1.conf".to_string()));
    assert_eq!(
        &args[args.len() - 4..],
        &["--", "/usr/bin/flatpak", "run", "dev.zed.Zed"]
    );
}

#[test]
fn only_terminals_request_user_systemd_runtime_symlink() {
    assert!(app_needs_user_systemd_runtime("ptyxis", &[]));
    assert!(app_needs_user_systemd_runtime(
        "/usr/bin/ptyxis",
        &["--standalone".into()]
    ));
    assert!(app_needs_user_systemd_runtime("gnome-terminal", &[]));
    assert!(app_needs_user_systemd_runtime(
        "/usr/libexec/gnome-terminal.real",
        &[]
    ));
    assert!(app_needs_user_systemd_runtime(
        "env",
        &["GTK_THEME=Adwaita".into(), "/usr/bin/ptyxis".into()]
    ));

    // Flatpak, Snap, and ordinary native apps must NOT receive `<xdg_runtime_dir>/systemd`.
    assert!(!app_needs_user_systemd_runtime(
        "/usr/bin/flatpak",
        &["run".into(), "dev.zed.Zed".into()]
    ));
    assert!(!app_needs_user_systemd_runtime(
        "/usr/bin/flatpak",
        &["run".into(), "app.zen_browser.zen".into()]
    ));
    assert!(!app_needs_user_systemd_runtime("/snap/bin/firefox", &[]));
    assert!(!app_needs_user_systemd_runtime("/usr/bin/zed", &[]));
    assert!(!app_needs_user_systemd_runtime("gnome-calculator", &[]));
}

#[test]
fn audio_sink_env_and_flatpak_flags_are_injected_without_duplication() {
    let xdg = Path::new("/run/user/1000/qm-app-77-3");
    let host_xdg = Path::new("/run/user/1000");
    let sink_name = isolated_audio_sink_name(77, 3);
    assert_eq!(sink_name, "qm_app_77_3");

    // 1. Native app gets private PULSE_SERVER + PULSE_SINK + PIPEWIRE_NODE.
    let (_prog, _args, native_env) =
        IsolatedKioskSession::build_isolated_app_command_with_audio_sink(
            "/usr/bin/firefox",
            &[],
            "wayland-112",
            xdg,
            Some(host_xdg),
            Some(&sink_name),
        );
    assert!(native_env.contains(&(
        "PULSE_SERVER".to_string(),
        "unix:/run/user/1000/qm-app-77-3/pulse/native".to_string()
    )));
    assert!(native_env.contains(&("PULSE_SINK".to_string(), "qm_app_77_3".to_string())));
    assert!(native_env.contains(&("PIPEWIRE_NODE".to_string(), "qm_app_77_3".to_string())));

    // 2. Flatpak app gets --socket=pulseaudio, --env=PULSE_SINK, --env=PIPEWIRE_NODE (deduplicated).
    let flatpak_in = vec![
        "run".to_string(),
        "--branch=stable".to_string(),
        "app.zen_browser.zen".to_string(),
    ];
    let (_fp_prog, fp_args, fp_env) =
        IsolatedKioskSession::build_isolated_app_command_with_audio_sink(
            "/usr/bin/flatpak",
            &flatpak_in,
            "wayland-112",
            xdg,
            Some(host_xdg),
            Some(&sink_name),
        );
    assert!(fp_args.contains(&"--socket=pulseaudio".to_string()));
    assert!(fp_args.contains(&"--env=PULSE_SINK=qm_app_77_3".to_string()));
    assert!(fp_args.contains(&"--env=PIPEWIRE_NODE=qm_app_77_3".to_string()));
    assert!(fp_env.contains(&(
        "PULSE_SERVER".to_string(),
        "unix:/run/user/1000/qm-app-77-3/pulse/native".to_string()
    )));
    assert!(fp_env.contains(&("PULSE_SINK".to_string(), "qm_app_77_3".to_string())));
    assert!(fp_env.contains(&("PIPEWIRE_NODE".to_string(), "qm_app_77_3".to_string())));

    // Re-running with already-present flags must not duplicate any audio flags.
    let (_, fp_dedup, _) = IsolatedKioskSession::build_isolated_app_command_with_audio_sink(
        "/usr/bin/flatpak",
        &fp_args,
        "wayland-112",
        xdg,
        Some(host_xdg),
        Some(&sink_name),
    );
    assert_eq!(fp_dedup, fp_args);

    // 3. Snap app gets PULSE_SINK + PIPEWIRE_NODE without overriding PULSE_SERVER (uses host XDG_RUNTIME_DIR).
    let (_snap_prog, _snap_args, snap_env) =
        IsolatedKioskSession::build_isolated_app_command_with_audio_sink(
            "/snap/bin/firefox",
            &[],
            "wayland-112",
            xdg,
            Some(host_xdg),
            Some(&sink_name),
        );
    assert!(snap_env.contains(&("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string())));
    assert!(snap_env.contains(&("PULSE_SINK".to_string(), "qm_app_77_3".to_string())));
    assert!(snap_env.contains(&("PIPEWIRE_NODE".to_string(), "qm_app_77_3".to_string())));
    assert!(!snap_env.iter().any(|(k, _)| k == "PULSE_SERVER"));

    // 4. Without an audio sink, zero audio routing env/flags are injected.
    let (_, fp_no_audio_args, fp_no_audio_env) =
        IsolatedKioskSession::build_isolated_app_command_with_audio_sink(
            "/usr/bin/flatpak",
            &flatpak_in,
            "wayland-112",
            xdg,
            Some(host_xdg),
            None,
        );
    assert!(!fp_no_audio_args.contains(&"--socket=pulseaudio".to_string()));
    assert!(!fp_no_audio_env
        .iter()
        .any(|(k, _)| matches!(k.as_str(), "PULSE_SERVER" | "PULSE_SINK" | "PIPEWIRE_NODE")));
}

#[test]
fn pw_cli_node_id_and_pactl_module_id_parsers() {
    let props = build_pw_cli_null_sink_props("qm_app_1234_1");
    assert!(props.contains("factory.name=support.null-audio-sink"));
    assert!(props.contains("node.name=\"qm_app_1234_1\""));
    assert!(props.contains("media.class=Audio/Sink"));
    assert!(props.contains("object.linger=true"));
    assert!(props.contains("audio.position=[FL FR]"));
    assert!(props.contains("monitor.channel-volumes=true"));

    let pw_ls_output = "\
\tid 42, type PipeWire:Interface:Node/3
\t\tobject.serial = \"1001\"
\t\tfactory.id = \"18\"
\t\tnode.name = \"alsa_output.pci-0000_00_1f.3.analog-stereo\"
\t\tmedia.class = \"Audio/Sink\"
\tid 84, type PipeWire:Interface:Node/3
\t\tobject.serial = \"2997\"
\t\tfactory.id = \"19\"
\t\tnode.description = \"Quickmote App\"
\t\tnode.name = \"qm_app_1234_1\"
\t\tmedia.class = \"Audio/Sink\"
\tid 99, type PipeWire:Interface:Node/3
\t\tobject.serial = \"3010\"
\t\tnode.name = \"qm_app_1234_2\"
";

    assert_eq!(
        parse_pw_cli_node_id(pw_ls_output, "qm_app_1234_1"),
        Some(84)
    );
    assert_eq!(
        parse_pw_cli_node_id(pw_ls_output, "qm_app_1234_2"),
        Some(99)
    );
    assert_eq!(parse_pw_cli_node_id(pw_ls_output, "qm_app_9999_1"), None);
    assert_eq!(parse_pw_cli_node_id("", "qm_app_1234_1"), None);

    assert_eq!(parse_pactl_loaded_module_id("27\n"), Some(27));
    assert_eq!(parse_pactl_loaded_module_id("  104 \n"), Some(104));
    assert_eq!(
        parse_pactl_loaded_module_id("Failure: No such entity\n"),
        None
    );
}

#[test]
fn x11_encoded_capture_source_parses_interleaved_qmea_audio_packets() {
    let opus_0 = vec![0xFC, 0x01, 0x02, 0x03, 0x04];
    let opus_1 = vec![0xFC, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
    let opus_2 = vec![0xFC, 0x10, 0x20];

    let mut bytes = Vec::new();
    // Audio packet ahead of first video frame
    bytes.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_0).expect("qmea 0"),
    );
    bytes.extend_from_slice(
        &encode_qmeh_frame(true, 1_000, 2_000, &[0, 0, 0, 1, 0x65, 0x88]).expect("frame 0"),
    );
    // Resize marker followed immediately by an audio packet before the resized video frame
    bytes.extend_from_slice(b"QMSZ");
    bytes.extend_from_slice(&1600u16.to_le_bytes());
    bytes.extend_from_slice(&900u16.to_le_bytes());
    bytes.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_1).expect("qmea 1"),
    );
    bytes.extend_from_slice(
        &encode_qmeh_frame(false, 900, 1_200, &[0, 0, 0, 1, 0x41, 0x9A]).expect("frame 1"),
    );
    // Trailing audio packet before EOF
    bytes.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_2).expect("qmea 2"),
    );

    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::LinuxIsolatedKiosk,
        width: 1280,
        height: 800,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "isolated-kiosk::97:nvenc-h264 (1280x800)".to_string(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    let mut source = X11EncodedCaptureSource::from_reader(
        info,
        DirectEncoderKind::Nvenc,
        DirectVideoCodec::H264,
        12_000,
        Box::new(Cursor::new(bytes)),
        None,
    );

    let audio_rx = source
        .take_audio_rx()
        .expect("audio receiver available once");
    assert!(
        source.take_audio_rx().is_none(),
        "second take_audio_rx must return None"
    );

    let f0 = source.next_encoded_frame().expect("frame 0");
    assert_eq!(f0.sequence, 0);
    assert!(f0.is_keyframe);
    assert_eq!((source.info().width, source.info().height), (1280, 800));

    let f1 = source.next_encoded_frame().expect("frame 1");
    assert_eq!(f1.sequence, 1);
    assert!(!f1.is_keyframe);
    assert_eq!((source.info().width, source.info().height), (1600, 900));

    assert_eq!(source.next_encoded_frame(), Err(CaptureError::EndOfStream));

    let received_audio: Vec<EncodedAudioPacket> = audio_rx.try_iter().collect();
    assert_eq!(
        received_audio,
        vec![
            EncodedAudioPacket {
                sample_rate_hz: 48_000,
                channels: 2,
                payload: opus_0,
            },
            EncodedAudioPacket {
                sample_rate_hz: 48_000,
                channels: 2,
                payload: opus_1,
            },
            EncodedAudioPacket {
                sample_rate_hz: 48_000,
                channels: 2,
                payload: opus_2,
            },
        ]
    );

    // Bridge script includes both verified audio backends, Opus encoding, QMEA framing, and stdout_lock.
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("QUICKMOTE_KIOSK_AUDIO_SINK"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("pulsesrc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("pipewiresrc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("p,stream.capture.sink=true"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("opusenc"));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("ENCODED_AUDIO_MAGIC = b\"QMEA\""));
    assert!(X11_ENCODED_BRIDGE_SCRIPT.contains("stdout_lock"));
}
