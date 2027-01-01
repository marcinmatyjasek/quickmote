//! Integration tests for macOS ScreenCaptureKit `QMMC` framing, control-line parsing,
//! binary resolution, and [`MacOsScreenCaptureSource`].

use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use quickmote_capture::{
    encode_qmea_packet, encode_qmmc_frame, parse_macos_capture_control_line,
    parse_macos_encoded_ready_line, read_next_qmmc_frame, resolve_macos_capture_binary,
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    DirectVideoCodec, EncodedAudioPacket, EncodedFrameSource, FrameSource, MacOsCaptureConfig,
    MacOsEncodedCaptureSource, MacOsEncodedConfig, MacOsScreenCaptureSource,
    ENCODED_AUDIO_CODEC_OPUS, ENCODED_AUDIO_MAGIC, ENCODED_FRAME_FLAG_HEVC,
    ENCODED_FRAME_FLAG_KEYFRAME, ENCODED_FRAME_MAGIC, QMMC_HEADER_BYTES, QMMC_MAGIC,
    QMMC_MAX_PAYLOAD_BYTES,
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

/// Thread-safe in-memory [`Write`] sink for verifying control commands written to `stdin`.
#[derive(Clone, Default)]
struct SharedVecWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl SharedVecWriter {
    fn contents_utf8(&self) -> String {
        let guard = self.buf.lock().unwrap();
        String::from_utf8(guard.clone()).expect("control commands must be valid UTF-8")
    }
}

impl Write for SharedVecWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn build_qmeh_packet(flags: u32, capture_us: u64, encode_us: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + payload.len());
    out.extend_from_slice(ENCODED_FRAME_MAGIC);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&capture_us.to_le_bytes());
    out.extend_from_slice(&encode_us.to_le_bytes());
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn parses_ready_encoded_and_error_control_lines() {
    let hevc = parse_macos_encoded_ready_line(
        "READY_ENCODED width=5120 height=1440 fps=60 codec=hevc display_id=3 displays=2 scale=2.0 hw=true",
    )
    .expect("valid READY_ENCODED HEVC line");
    assert_eq!(hevc.width, 5120);
    assert_eq!(hevc.height, 1440);
    assert_eq!(hevc.fps, 60);
    assert_eq!(hevc.codec, DirectVideoCodec::Hevc);
    assert_eq!(hevc.display_id, 3);
    assert_eq!(hevc.display_count, 2);
    assert!((hevc.scale_factor - 2.0).abs() < f64::EPSILON);
    assert!(hevc.hardware_accelerated);

    let h264_sw = parse_macos_encoded_ready_line(
        "READY_ENCODED width=1920 height=1080 fps=30 codec=h264 display_id=1 displays=1 scale=1.0 hw=false",
    )
    .expect("valid READY_ENCODED H.264 line");
    assert_eq!(h264_sw.width, 1920);
    assert_eq!(h264_sw.height, 1080);
    assert_eq!(h264_sw.fps, 30);
    assert_eq!(h264_sw.codec, DirectVideoCodec::H264);
    assert_eq!(h264_sw.display_id, 1);
    assert_eq!(h264_sw.display_count, 1);
    assert!((h264_sw.scale_factor - 1.0).abs() < f64::EPSILON);
    assert!(!h264_sw.hardware_accelerated);

    // Rejects odd dimensions, unknown codec, missing hw flag, and wrong prefix
    assert!(parse_macos_encoded_ready_line(
        "READY_ENCODED width=1921 height=1080 fps=60 codec=hevc display_id=1 displays=1 scale=1.0 hw=true"
    )
    .is_err());
    assert!(parse_macos_encoded_ready_line(
        "READY_ENCODED width=1920 height=1080 fps=60 codec=vp9 display_id=1 displays=1 scale=1.0 hw=true"
    )
    .is_err());
    assert!(parse_macos_encoded_ready_line(
        "READY_ENCODED width=1920 height=1080 fps=60 codec=hevc display_id=1 displays=1 scale=1.0"
    )
    .is_err());
    assert!(parse_macos_encoded_ready_line(
        "READY width=1920 height=1080 fps=60 pixel_format=nv12 display_id=1 displays=1 scale=1.0"
    )
    .is_err());

    // Structured ERROR lines map to typed CaptureError variants
    assert!(matches!(
        parse_macos_encoded_ready_line(
            "ERROR code=permission_denied detail=Screen Recording permission not granted"
        ),
        Err(CaptureError::PermissionDenied(msg)) if msg.contains("Screen Recording")
    ));
    assert!(matches!(
        parse_macos_encoded_ready_line(
            "ERROR code=session_locked detail=screen is locked"
        ),
        Err(CaptureError::SessionLocked(msg)) if msg.contains("locked")
    ));
    assert!(matches!(
        parse_macos_encoded_ready_line("ERROR code=no_display detail=no displays"),
        Err(CaptureError::HeadlessNoVirtualOutput(msg)) if msg.contains("no displays")
    ));
    assert!(matches!(
        parse_macos_encoded_ready_line(
            "ERROR code=backend_unavailable detail=VideoToolbox failed"
        ),
        Err(CaptureError::BackendUnavailable(msg)) if msg.contains("VideoToolbox")
    ));
    assert!(matches!(
        parse_macos_encoded_ready_line("ERROR code=invalid_config detail=bad bitrate"),
        Err(CaptureError::InvalidConfig(msg)) if msg.contains("bad bitrate")
    ));
}

#[test]
fn macos_encoded_source_reads_h264_and_hevc_qmeh_packets_and_forwards_control_commands() {
    // 1. HEVC stream: keyframe (flags = KEYFRAME | HEVC) followed by delta (flags = HEVC)
    let hevc_kf_payload = vec![
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x00, 0x00, 0x00, 0x01, 0x26, 0x01,
    ];
    let hevc_delta_payload = vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xAA, 0xBB];

    let mut hevc_wire = build_qmeh_packet(
        ENCODED_FRAME_FLAG_KEYFRAME | ENCODED_FRAME_FLAG_HEVC,
        1_200,
        2_300,
        &hevc_kf_payload,
    );
    hevc_wire.extend_from_slice(&build_qmeh_packet(
        ENCODED_FRAME_FLAG_HEVC,
        800,
        1_400,
        &hevc_delta_payload,
    ));

    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::MacOsScreenCaptureKit,
        width: 2560,
        height: 1440,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "macos-display-1:videotoolbox-hevc (2560x1440@2.0x)".into(),
        used_restore_token: false,
        display_picker_shown: false,
    };
    let writer = SharedVecWriter::default();

    let mut source = MacOsEncodedCaptureSource::from_reader(
        info.clone(),
        DirectVideoCodec::Hevc,
        15_000,
        Box::new(Cursor::new(hevc_wire)),
        Some(Box::new(writer.clone())),
    );

    assert_eq!(source.info(), &info);
    assert_eq!(source.codec(), DirectVideoCodec::Hevc);
    assert_eq!(source.initial_bitrate_kbps(), Some(15_000));
    assert!(source.encoder_kind().is_hardware());

    let f0 = source.next_encoded_frame().expect("HEVC keyframe");
    assert_eq!(f0.sequence, 0);
    assert!(f0.is_keyframe);
    assert_eq!(f0.capture_duration_us(), 1_200);
    assert_eq!(f0.encode_duration_us(), 2_300);
    assert_eq!(f0.payload, hevc_kf_payload);

    // Trigger keyframe & bitrate changes via both direct methods and thread-safe triggers
    source.request_keyframe().expect("request_keyframe");
    source.set_bitrate_kbps(12_000).expect("set_bitrate_kbps");
    assert_eq!(
        source.set_bitrate_kbps(0),
        Err(CaptureError::InvalidConfig(
            "live bitrate_kbps must be greater than zero".into()
        ))
    );

    let kf_trigger = source.keyframe_trigger().expect("keyframe_trigger present");
    kf_trigger().expect("keyframe_trigger invocation");

    let br_trigger = source.bitrate_trigger().expect("bitrate_trigger present");
    br_trigger(20_000).expect("bitrate_trigger invocation");
    assert!(matches!(br_trigger(0), Err(CaptureError::InvalidConfig(_))));
    assert_eq!(source.initial_bitrate_kbps(), Some(20_000));

    let f1 = source.next_encoded_frame().expect("HEVC delta frame");
    assert_eq!(f1.sequence, 1);
    assert!(!f1.is_keyframe);
    assert_eq!(f1.capture_duration_us(), 800);
    assert_eq!(f1.encode_duration_us(), 1_400);
    assert_eq!(f1.payload, hevc_delta_payload);

    let stop_trigger = source.stop_trigger().expect("stop_trigger present");
    stop_trigger();
    source.stop();
    assert_eq!(source.next_encoded_frame(), Err(CaptureError::EndOfStream));
    assert_eq!(source.request_keyframe(), Err(CaptureError::EndOfStream));
    assert_eq!(kf_trigger(), Err(CaptureError::EndOfStream));
    assert_eq!(br_trigger(10_000), Err(CaptureError::EndOfStream));

    assert_eq!(
        writer.contents_utf8(),
        "KEYFRAME\nBITRATE 12000\nKEYFRAME\nBITRATE 20000\nSTOP\n"
    );

    // 2. H.264 stream: keyframe (flags = KEYFRAME) followed by delta (flags = 0) and clean EOF
    let h264_kf = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88,
    ];
    let h264_delta = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A];
    let mut h264_wire = build_qmeh_packet(ENCODED_FRAME_FLAG_KEYFRAME, 500, 1_100, &h264_kf);
    h264_wire.extend_from_slice(&build_qmeh_packet(0, 400, 900, &h264_delta));

    let mut h264_source = MacOsEncodedCaptureSource::from_reader(
        info,
        DirectVideoCodec::H264,
        8_000,
        Box::new(Cursor::new(h264_wire)),
        None,
    );
    assert_eq!(h264_source.codec(), DirectVideoCodec::H264);
    assert_eq!(h264_source.initial_bitrate_kbps(), Some(8_000));

    let h0 = h264_source.next_encoded_frame().expect("H.264 keyframe");
    assert_eq!(h0.sequence, 0);
    assert!(h0.is_keyframe);
    assert_eq!(h0.payload, h264_kf);

    let h1 = h264_source.next_encoded_frame().expect("H.264 delta");
    assert_eq!(h1.sequence, 1);
    assert!(!h1.is_keyframe);
    assert_eq!(h1.payload, h264_delta);

    assert_eq!(
        h264_source.next_encoded_frame(),
        Err(CaptureError::EndOfStream)
    );
    h264_source.stop();
    assert_eq!(
        h264_source.next_encoded_frame(),
        Err(CaptureError::EndOfStream)
    );
}

#[test]
fn macos_encoded_connect_validates_config_or_platform() {
    let bad = MacOsEncodedConfig {
        fps: 0,
        ..MacOsEncodedConfig::default()
    };
    let result = MacOsEncodedCaptureSource::connect(bad);
    #[cfg(target_os = "macos")]
    assert!(matches!(result, Err(CaptureError::InvalidConfig(_))));
    #[cfg(not(target_os = "macos"))]
    assert!(matches!(result, Err(CaptureError::UnsupportedPlatform(_))));
}

#[test]
fn parse_macos_find_window_json_parses_bounds_and_rejects_not_found() {
    let raw = r#"{"found":true,"height":1352,"width":2194,"window_id":81292,"owner_pid":42,"x":2920,"y":74}"#;
    let parsed = quickmote_capture::parse_macos_find_window_json(raw).expect("valid window JSON");
    assert_eq!(parsed.window_id, 81292);
    assert_eq!(parsed.owner_pid, 42);
    for invalid in ["0", "-1", "3.5", "2147483648", "null"] {
        assert!(quickmote_capture::parse_macos_find_window_json(
            &raw.replace("42,", &format!("{invalid},"))
        )
        .is_none());
    }
    assert!(
        quickmote_capture::parse_macos_find_window_json(&raw.replace("\"owner_pid\":42,", ""))
            .is_none()
    );
    assert_eq!(parsed.x, 2920.0);
    assert_eq!(parsed.y, 74.0);
    assert_eq!(parsed.width, 2194.0);
    assert_eq!(parsed.height, 1352.0);
    assert!(
        parsed.on_screen,
        "legacy JSON without on_screen defaults true"
    );
    assert!(
        parsed.has_title,
        "legacy JSON without has_title defaults true"
    );

    let offscreen_phantom = r#"{"found":true,"has_title":false,"height":500,"on_screen":false,"owner_pid":77,"width":500,"window_id":999,"x":0,"y":940}"#;
    let parsed_phantom = quickmote_capture::parse_macos_find_window_json(offscreen_phantom)
        .expect("off-screen metadata JSON parses");
    assert_eq!(parsed_phantom.window_id, 999);
    assert!(!parsed_phantom.on_screen);
    assert!(!parsed_phantom.has_title);

    assert!(quickmote_capture::parse_macos_find_window_json(r#"{"found":false}"#).is_none());
}

#[test]
fn macos_encoded_source_parses_interleaved_qmea_audio_and_qmeh_video_packets() {
    let opus_0 = vec![0xFC, 0x01, 0x02, 0x03, 0x04];
    let opus_1 = vec![0xFC, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
    let opus_2 = vec![0xFC, 0x10, 0x20];
    let hevc_kf = vec![
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x00, 0x00, 0x00, 0x01, 0x26, 0x01,
    ];
    let hevc_delta = vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0x55, 0x66];

    let mut wire = Vec::new();
    // Audio ahead of first video frame
    wire.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_0).expect("qmea 0"),
    );
    wire.extend_from_slice(&build_qmeh_packet(
        ENCODED_FRAME_FLAG_KEYFRAME | ENCODED_FRAME_FLAG_HEVC,
        1_000,
        2_000,
        &hevc_kf,
    ));
    // Audio interleaved between video frames
    wire.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_1).expect("qmea 1"),
    );
    wire.extend_from_slice(&build_qmeh_packet(
        ENCODED_FRAME_FLAG_HEVC,
        700,
        1_100,
        &hevc_delta,
    ));
    // Trailing audio packet while window is static before EOF
    wire.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_2).expect("qmea 2"),
    );

    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::MacOsScreenCaptureKit,
        width: 1920,
        height: 1080,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "macos-display-42:videotoolbox-hevc (1920x1080@2.0x)".into(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    let mut source = MacOsEncodedCaptureSource::from_reader(
        info,
        DirectVideoCodec::Hevc,
        15_000,
        Box::new(Cursor::new(wire)),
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
    assert_eq!(f0.payload, hevc_kf);

    let f1 = source.next_encoded_frame().expect("frame 1");
    assert_eq!(f1.sequence, 1);
    assert!(!f1.is_keyframe);
    assert_eq!(f1.payload, hevc_delta);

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
}

#[test]
fn macos_encoded_source_rejects_invalid_qmea_length_and_channel_count() {
    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::MacOsScreenCaptureKit,
        width: 1280,
        height: 720,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "macos-display-1".into(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    // 1. Payload length > 4096
    let mut bad_len = Vec::new();
    bad_len.extend_from_slice(ENCODED_AUDIO_MAGIC);
    bad_len.extend_from_slice(&4097u32.to_be_bytes());
    bad_len.extend_from_slice(&48_000u32.to_be_bytes());
    bad_len.push(2);
    bad_len.push(ENCODED_AUDIO_CODEC_OPUS);
    bad_len.extend_from_slice(&0u16.to_be_bytes());

    let mut src_bad_len = MacOsEncodedCaptureSource::from_reader(
        info.clone(),
        DirectVideoCodec::Hevc,
        12_000,
        Box::new(Cursor::new(bad_len)),
        None,
    );
    assert!(matches!(
        src_bad_len.next_encoded_frame(),
        Err(CaptureError::Io(msg)) if msg.contains("invalid QMEA audio payload length")
    ));

    // 2. Channels out of 1..=8 range (e.g. 9)
    let mut bad_ch = Vec::new();
    bad_ch.extend_from_slice(ENCODED_AUDIO_MAGIC);
    bad_ch.extend_from_slice(&4u32.to_be_bytes());
    bad_ch.extend_from_slice(&48_000u32.to_be_bytes());
    bad_ch.push(9);
    bad_ch.push(ENCODED_AUDIO_CODEC_OPUS);
    bad_ch.extend_from_slice(&0u16.to_be_bytes());
    bad_ch.extend_from_slice(&[0xFC, 1, 2, 3]);

    let mut src_bad_ch = MacOsEncodedCaptureSource::from_reader(
        info,
        DirectVideoCodec::Hevc,
        12_000,
        Box::new(Cursor::new(bad_ch)),
        None,
    );
    assert!(matches!(
        src_bad_ch.next_encoded_frame(),
        Err(CaptureError::Io(msg)) if msg.contains("invalid QMEA audio channel count")
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_encoded_connect_passes_audio_flag_only_when_capture_audio_enabled() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let tmp_dir = std::env::temp_dir().join(format!(
        "quickmote_macos_encoded_audio_arg_test_{}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&tmp_dir);

    let args_file = tmp_dir.join("captured_args.txt");
    let script = tmp_dir.join("mock_encoded.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'ERROR code=no_display detail=arg_probe' >&2\nexit 1\n",
            args_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // Default capture_audio = false must NOT pass --audio
    let _ = MacOsEncodedCaptureSource::connect(MacOsEncodedConfig {
        capture_bin: Some(script.clone()),
        ..MacOsEncodedConfig::default()
    });
    let recorded_off = fs::read_to_string(&args_file).expect("recorded args without audio");
    let args_off: Vec<&str> = recorded_off.lines().collect();
    assert!(
        !args_off.contains(&"--audio"),
        "expected no --audio when capture_audio=false, got {args_off:?}"
    );

    // capture_audio = true MUST pass --audio
    let _ = MacOsEncodedCaptureSource::connect(MacOsEncodedConfig {
        capture_audio: true,
        capture_bin: Some(script),
        ..MacOsEncodedConfig::default()
    });
    let recorded_on = fs::read_to_string(&args_file).expect("recorded args with audio");
    let args_on: Vec<&str> = recorded_on.lines().collect();
    assert!(
        args_on.contains(&"--audio"),
        "expected --audio when capture_audio=true, got {args_on:?}"
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn macos_encoded_source_delivers_qmea_immediately_while_window_is_static() {
    use std::collections::VecDeque;
    use std::io::Read;
    use std::sync::Condvar;
    use std::thread;
    use std::time::Duration;

    // Blocking in-memory pipe simulating stdout from QuickmoteMacCapture while a macOS window is
    // completely static (producing QMEA packets every 20 ms with zero QMEH video frames).
    struct PipeState {
        buf: VecDeque<u8>,
        closed: bool,
    }
    #[derive(Clone)]
    struct BlockingPipe(Arc<(Mutex<PipeState>, Condvar)>);
    impl BlockingPipe {
        fn new() -> Self {
            Self(Arc::new((
                Mutex::new(PipeState {
                    buf: VecDeque::new(),
                    closed: false,
                }),
                Condvar::new(),
            )))
        }
        fn push(&self, data: &[u8]) {
            let (lock, cvar) = &*self.0;
            let mut st = lock.lock().unwrap();
            st.buf.extend(data);
            cvar.notify_all();
        }
        fn close(&self) {
            let (lock, cvar) = &*self.0;
            let mut st = lock.lock().unwrap();
            st.closed = true;
            cvar.notify_all();
        }
    }
    impl Read for BlockingPipe {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let (lock, cvar) = &*self.0;
            let mut st = lock.lock().unwrap();
            while st.buf.is_empty() && !st.closed {
                st = cvar.wait(st).unwrap();
            }
            if st.buf.is_empty() {
                return Ok(0);
            }
            let n = out.len().min(st.buf.len());
            for slot in out.iter_mut().take(n) {
                *slot = st.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    let pipe = BlockingPipe::new();
    let info = CaptureSourceInfo {
        kind: CaptureSourceKind::MacOsScreenCaptureKit,
        width: 1280,
        height: 720,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "macos-window-77".into(),
        used_restore_token: false,
        display_picker_shown: false,
    };

    let mut source = MacOsEncodedCaptureSource::from_reader(
        info,
        DirectVideoCodec::Hevc,
        12_000,
        Box::new(pipe.clone()),
        None,
    );
    let audio_rx = source.take_audio_rx().expect("audio receiver present");

    // Simulate runner.rs video worker blocked inside next_encoded_frame() waiting for video.
    let worker = thread::spawn(move || source.next_encoded_frame());

    // Push 3 QMEA packets with ZERO QMEH video frames while the window is static.
    let payloads = [vec![0xFC, 1, 2], vec![0xFC, 3, 4, 5], vec![0xFC, 6, 7]];
    for p in &payloads {
        pipe.push(&encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, p).unwrap());
    }

    // Audio packets MUST arrive immediately without waiting for any QMEH video frame or EOF!
    for expected in &payloads {
        let pkt = audio_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("QMEA packet must be delivered immediately on static window");
        assert_eq!(pkt.sample_rate_hz, 48_000);
        assert_eq!(pkt.channels, 2);
        assert_eq!(&pkt.payload, expected);
    }

    // Now end the stream cleanly; video worker unblocks with EndOfStream.
    pipe.close();
    assert_eq!(worker.join().unwrap(), Err(CaptureError::EndOfStream));
}
