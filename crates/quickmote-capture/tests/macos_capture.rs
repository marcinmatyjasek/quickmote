//! Integration tests for macOS ScreenCaptureKit `QMMC` framing, control-line parsing,
//! binary resolution, and [`MacOsScreenCaptureSource`].

use std::io::Cursor;
use std::path::PathBuf;

use quickmote_capture::{
    encode_qmmc_frame, parse_macos_capture_control_line, read_next_qmmc_frame,
    resolve_macos_capture_binary, CaptureError, CapturePixelFormat, CaptureSourceInfo,
    CaptureSourceKind, CapturedFrame, FrameSource, MacOsCaptureConfig, MacOsScreenCaptureSource,
    QMMC_HEADER_BYTES, QMMC_MAGIC, QMMC_MAX_PAYLOAD_BYTES,
};

#[test]
fn macos_source_kind_identifier_is_stable() {
    assert_eq!(
        CaptureSourceKind::MacOsScreenCaptureKit.as_str(),
        "macos-screencapturekit"
    );
    assert_eq!(
        CaptureSourceKind::MacOsScreenCaptureKit.to_string(),
        "macos-screencapturekit"
    );
}

#[test]
fn qmmc_frame_round_trips_bgra8_and_nv12_big_endian() {
    assert_eq!(QMMC_MAGIC, b"QMMC");
    assert_eq!(QMMC_HEADER_BYTES, 41);
    assert_eq!(QMMC_MAX_PAYLOAD_BYTES, 64 * 1024 * 1024);

    let bgra = CapturedFrame {
        sequence: 5,
        width: 4,
        height: 2,
        pixel_format: CapturePixelFormat::Bgra8,
        capture_start_us: 100_000,
        capture_done_us: 101_500,
        data: (0..32u8).collect(),
    };
    let nv12 = CapturedFrame {
        sequence: 6,
        width: 4,
        height: 4,
        pixel_format: CapturePixelFormat::Nv12,
        capture_start_us: 116_666,
        capture_done_us: 117_900,
        data: (0..24u8).collect(),
    };

    let mut wire = encode_qmmc_frame(&bgra).expect("bgra8 encode should succeed");
    assert_eq!(&wire[0..4], b"QMMC");
    assert_eq!(u64::from_be_bytes(wire[4..12].try_into().unwrap()), 5);
    assert_eq!(wire[20], 0);
    assert_eq!(u32::from_be_bytes(wire[37..41].try_into().unwrap()), 32);

    let nv12_wire = encode_qmmc_frame(&nv12).expect("nv12 encode should succeed");
    assert_eq!(nv12_wire[20], 1);
    wire.extend_from_slice(&nv12_wire);

    let mut cursor = Cursor::new(wire);
    assert_eq!(
        read_next_qmmc_frame(&mut cursor).expect("first frame"),
        Some(bgra)
    );
    assert_eq!(
        read_next_qmmc_frame(&mut cursor).expect("second frame"),
        Some(nv12)
    );
    assert_eq!(read_next_qmmc_frame(&mut cursor).expect("clean EOF"), None);
}

#[test]
fn qmmc_reader_rejects_bad_magic_truncated_data_and_length_mismatch() {
    // Bad magic
    let mut bad_magic = vec![0u8; QMMC_HEADER_BYTES];
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(read_next_qmmc_frame(&mut Cursor::new(bad_magic)).is_err());

    // Truncated header (non-empty)
    let truncated_hdr = b"QMMC\x00\x00".to_vec();
    assert!(read_next_qmmc_frame(&mut Cursor::new(truncated_hdr)).is_err());

    // Truncated payload
    let valid = CapturedFrame {
        sequence: 0,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Nv12,
        capture_start_us: 10,
        capture_done_us: 20,
        data: vec![1, 2, 3, 4, 5, 6],
    };
    let mut truncated_payload = encode_qmmc_frame(&valid).unwrap();
    truncated_payload.pop();
    assert!(read_next_qmmc_frame(&mut Cursor::new(truncated_payload)).is_err());

    // Payload length mismatch in header
    let mut bad_len = encode_qmmc_frame(&valid).unwrap();
    bad_len[37..41].copy_from_slice(&99u32.to_be_bytes());
    assert!(read_next_qmmc_frame(&mut Cursor::new(bad_len)).is_err());

    // Unsupported pixel format on encode
    let rgb_frame = CapturedFrame {
        sequence: 0,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Rgb24,
        capture_start_us: 0,
        capture_done_us: 1,
        data: vec![0; 12],
    };
    assert!(matches!(
        encode_qmmc_frame(&rgb_frame),
        Err(CaptureError::InvalidConfig(_))
    ));
}

#[test]
fn parses_ready_and_error_control_lines() {
    let ready = parse_macos_capture_control_line(
        "READY width=2560 height=1440 fps=60 pixel_format=nv12 display_id=3 displays=1 scale=2.0",
    )
    .expect("valid READY line");
    assert_eq!(ready.width, 2560);
    assert_eq!(ready.height, 1440);
    assert_eq!(ready.fps, 60);
    assert_eq!(ready.pixel_format, CapturePixelFormat::Nv12);
    assert_eq!(ready.display_id, 3);
    assert_eq!(ready.display_count, 1);
    assert!((ready.scale_factor - 2.0).abs() < f64::EPSILON);

    assert!(matches!(
        parse_macos_capture_control_line(
            "ERROR code=permission_denied detail=Screen Recording permission not granted"
        ),
        Err(CaptureError::PermissionDenied(msg)) if msg.contains("Screen Recording")
    ));
    assert!(matches!(
        parse_macos_capture_control_line(
            "ERROR code=session_locked detail=screen is currently locked"
        ),
        Err(CaptureError::SessionLocked(msg)) if msg.contains("locked")
    ));
    assert!(matches!(
        parse_macos_capture_control_line("ERROR code=no_display detail=no displays connected"),
        Err(CaptureError::HeadlessNoVirtualOutput(msg)) if msg.contains("no displays")
    ));
    assert!(matches!(
        parse_macos_capture_control_line(
            "ERROR code=backend_unavailable detail=SCStream failed to start"
        ),
        Err(CaptureError::BackendUnavailable(msg)) if msg.contains("SCStream")
    ));
    assert!(matches!(
        parse_macos_capture_control_line("ERROR code=invalid_config detail=bad fps"),
        Err(CaptureError::InvalidConfig(msg)) if msg.contains("bad fps")
    ));
}

#[test]
fn from_reader_streams_frames_and_respects_stop() {
    let f0 = CapturedFrame {
        sequence: 0,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Nv12,
        capture_start_us: 100,
        capture_done_us: 200,
        data: vec![10, 20, 30, 40, 128, 128],
    };
    let f1 = CapturedFrame {
        sequence: 1,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Nv12,
        capture_start_us: 16_766,
        capture_done_us: 16_900,
        data: vec![50, 60, 70, 80, 128, 128],
    };

    let mut bytes = encode_qmmc_frame(&f0).unwrap();
    bytes.extend_from_slice(&encode_qmmc_frame(&f1).unwrap());

    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::MacOsScreenCaptureKit,
        width: 2,
        height: 2,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "macos-display-1".into(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    let mut source =
        MacOsScreenCaptureSource::from_reader(info.clone(), Box::new(Cursor::new(bytes)));
    assert_eq!(source.source_info(), &info);
    assert_eq!(source.next_frame().unwrap(), f0);

    source.stop();
    assert_eq!(source.next_frame(), Err(CaptureError::EndOfStream));
}

#[test]
fn binary_resolver_rejects_missing_explicit_path() {
    let missing = PathBuf::from("/nonexistent/quickmote-mac-capture-bin");
    assert!(matches!(
        resolve_macos_capture_binary(Some(&missing)),
        Err(CaptureError::BackendUnavailable(_))
    ));
}

#[test]
fn connect_rejects_invalid_config_before_spawning() {
    let bad = MacOsCaptureConfig {
        fps: 0,
        ..MacOsCaptureConfig::default()
    };
    let result = MacOsScreenCaptureSource::connect(bad);
    #[cfg(target_os = "macos")]
    assert!(matches!(result, Err(CaptureError::InvalidConfig(_))));
    #[cfg(not(target_os = "macos"))]
    assert!(matches!(result, Err(CaptureError::UnsupportedPlatform(_))));

    let bad_scale = MacOsCaptureConfig {
        scale_percent: 25,
        ..MacOsCaptureConfig::default()
    };
    let scale_result = MacOsScreenCaptureSource::connect(bad_scale);
    #[cfg(target_os = "macos")]
    assert!(matches!(scale_result, Err(CaptureError::InvalidConfig(_))));
    #[cfg(not(target_os = "macos"))]
    assert!(matches!(
        scale_result,
        Err(CaptureError::UnsupportedPlatform(_))
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn connect_forwards_scale_percent_flag_when_below_100() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let tmp_dir =
        std::env::temp_dir().join(format!("quickmote_macos_scale_test_{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp_dir);

    let args_file = tmp_dir.join("captured_args.txt");
    let script = tmp_dir.join("mock_scale.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'ERROR code=no_display detail=arg_probe' >&2\nexit 1\n",
            args_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let _ = MacOsScreenCaptureSource::connect(MacOsCaptureConfig {
        width: 3840,
        height: 2160,
        scale_percent: 75,
        capture_bin: Some(script),
        ..MacOsCaptureConfig::default()
    });

    let recorded = fs::read_to_string(&args_file).expect("recorded args file");
    let args: Vec<&str> = recorded.lines().collect();
    assert!(
        args.windows(2).any(|w| w == ["--scale-percent", "75"]),
        "expected --scale-percent 75 in {args:?}"
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[cfg(target_os = "macos")]
#[test]
fn connect_handles_mock_helper_error_and_ready_qmmc_stream() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let tmp_dir = std::env::temp_dir().join(format!(
        "quickmote_macos_capture_test_{}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&tmp_dir);

    // 1. Mock helper emitting ERROR code=permission_denied
    let err_script = tmp_dir.join("mock_err.sh");
    fs::write(
        &err_script,
        "#!/bin/sh\necho 'ERROR code=permission_denied detail=mock denied' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&err_script, fs::Permissions::from_mode(0o755)).unwrap();

    let err = MacOsScreenCaptureSource::connect(MacOsCaptureConfig {
        capture_bin: Some(err_script.clone()),
        ..MacOsCaptureConfig::default()
    })
    .err()
    .expect("expected permission denied error");
    assert!(matches!(err, CaptureError::PermissionDenied(msg) if msg.contains("mock denied")));

    // 2. Mock helper emitting READY + 1 QMMC frame payload stored in a temp file
    let frame = CapturedFrame {
        sequence: 0,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Nv12,
        capture_start_us: 1_000,
        capture_done_us: 1_500,
        data: vec![16, 32, 48, 64, 128, 128],
    };
    let frame_bin = tmp_dir.join("frame.qmmc");
    fs::write(&frame_bin, encode_qmmc_frame(&frame).unwrap()).unwrap();

    let ok_script = tmp_dir.join("mock_ok.sh");
    fs::write(
        &ok_script,
        format!(
            "#!/bin/sh\necho 'READY width=2 height=2 fps=60 pixel_format=nv12 display_id=7 displays=1 scale=2.0' >&2\ncat '{}'\n",
            frame_bin.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ok_script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut source = MacOsScreenCaptureSource::connect(MacOsCaptureConfig {
        width: 2,
        height: 2,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        max_frames: Some(1),
        capture_bin: Some(ok_script.clone()),
        ..MacOsCaptureConfig::default()
    })
    .expect("mock READY handshake should succeed");

    let ready = source.ready_metadata().expect("ready metadata present");
    assert_eq!(ready.display_id, 7);
    assert_eq!(
        source.source_info().kind,
        CaptureSourceKind::MacOsScreenCaptureKit
    );
    assert_eq!(source.next_frame().unwrap(), frame);
    assert_eq!(source.next_frame(), Err(CaptureError::EndOfStream));

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[cfg(target_os = "macos")]
#[test]
fn connect_streams_live_frame_from_built_swift_helper_when_available() {
    let Ok(bin) = resolve_macos_capture_binary(None) else {
        return;
    };

    let config = MacOsCaptureConfig {
        width: 320,
        height: 180,
        fps: 30,
        pixel_format: CapturePixelFormat::Nv12,
        max_frames: Some(1),
        capture_bin: Some(bin),
        start_timeout_secs: 10,
        ..MacOsCaptureConfig::default()
    };

    match MacOsScreenCaptureSource::connect(config) {
        Ok(mut source) => {
            assert_eq!(
                source.source_info().kind,
                CaptureSourceKind::MacOsScreenCaptureKit
            );
            let info = source.source_info().clone();
            let frame = source
                .next_frame()
                .expect("first live ScreenCaptureKit frame");
            assert_eq!(frame.sequence, 0);
            assert_eq!(frame.width, info.width);
            assert_eq!(frame.height, info.height);
            assert!(frame.width > 0 && frame.width <= 320);
            assert!(frame.height > 0 && frame.height <= 180);
            assert_eq!(frame.pixel_format, CapturePixelFormat::Nv12);
            assert_eq!(
                frame.data.len(),
                CapturePixelFormat::Nv12
                    .bytes_per_frame(frame.width, frame.height)
                    .expect("valid NV12 size")
            );
            assert!(frame.data.iter().any(|&b| b != 0));
            assert_eq!(source.next_frame(), Err(CaptureError::EndOfStream));
        }
        Err(CaptureError::PermissionDenied(_))
        | Err(CaptureError::SessionLocked(_))
        | Err(CaptureError::HeadlessNoVirtualOutput(_)) => {
            // Valid structured error on macOS hosts without Screen Recording TCC or active display.
        }
        Err(other) => panic!("unexpected macOS live capture error: {other}"),
    }
}
