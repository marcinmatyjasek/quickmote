use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use quickmote_capture::{
    build_direct_gst_pipeline_desc, build_direct_gst_pipeline_desc_for_codec, encode_qmeh_frame,
    parse_encoded_bridge_control_line, read_next_qmeh_frame, CaptureError, CapturePixelFormat,
    CaptureSourceInfo, CaptureSourceKind, DirectEncoderKind, DirectEncoderPreference,
    DirectVideoCodec, EncodedCaptureFrame, EncodedFrameSource, PortalCursorMode, PortalSourceType,
    WaylandBackendPreference, WaylandEncodedConfig, WaylandEncodedH264Source, WaylandEncodedReady,
    DIRECT_H264_MAX_HARDWARE_DIMENSION, ENCODED_FRAME_FLAG_HEVC, ENCODED_FRAME_FLAG_KEYFRAME,
    ENCODED_FRAME_HEADER_BYTES, ENCODED_FRAME_MAGIC, MAX_ENCODED_FRAME_BYTES,
    WAYLAND_ENCODED_BRIDGE_SCRIPT,
};

#[test]
fn qmeh_round_trip_keyframe_and_delta_frames_preserves_flags_timings_and_payload() {
    let key_payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, 0x65, 0x88];
    let delta_payload = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x12, 0x34];

    let mut wire = Vec::new();
    let pkt0 = encode_qmeh_frame(true, 450, 1_850, &key_payload).expect("encode keyframe");
    let pkt1 = encode_qmeh_frame(false, 200, 1_100, &delta_payload).expect("encode delta frame");

    assert_eq!(pkt0.len(), ENCODED_FRAME_HEADER_BYTES + key_payload.len());
    assert_eq!(&pkt0[0..4], ENCODED_FRAME_MAGIC);
    assert_eq!(
        u32::from_le_bytes([pkt0[4], pkt0[5], pkt0[6], pkt0[7]]),
        ENCODED_FRAME_FLAG_KEYFRAME
    );
    assert_eq!(u32::from_le_bytes([pkt1[4], pkt1[5], pkt1[6], pkt1[7]]), 0);

    wire.extend_from_slice(&pkt0);
    wire.extend_from_slice(&pkt1);

    let mut cursor = Cursor::new(wire);

    let frame0 = read_next_qmeh_frame(&mut cursor, 0, 10_000).expect("read frame 0");
    assert_eq!(frame0.sequence, 0);
    assert!(frame0.is_keyframe);
    assert_eq!(frame0.encode_done_us, 10_000);
    assert_eq!(frame0.encode_start_us, 8_150);
    assert_eq!(frame0.capture_done_us, 8_150);
    assert_eq!(frame0.capture_start_us, 7_700);
    assert_eq!(frame0.capture_duration_us(), 450);
    assert_eq!(frame0.encode_duration_us(), 1_850);
    assert_eq!(frame0.payload, key_payload);

    let frame1 = read_next_qmeh_frame(&mut cursor, 1, 26_600).expect("read frame 1");
    assert_eq!(frame1.sequence, 1);
    assert!(!frame1.is_keyframe);
    assert_eq!(frame1.encode_done_us, 26_600);
    assert_eq!(frame1.encode_start_us, 25_500);
    assert_eq!(frame1.capture_done_us, 25_500);
    assert_eq!(frame1.capture_start_us, 25_300);
    assert_eq!(frame1.capture_duration_us(), 200);
    assert_eq!(frame1.encode_duration_us(), 1_100);
    assert_eq!(frame1.payload, delta_payload);

    assert_eq!(
        read_next_qmeh_frame(&mut cursor, 2, 40_000),
        Err(CaptureError::EndOfStream)
    );
}

#[test]
fn qmeh_clean_eof_at_frame_boundary_returns_end_of_stream() {
    let mut empty = Cursor::new(Vec::<u8>::new());
    assert_eq!(
        read_next_qmeh_frame(&mut empty, 0, 5_000),
        Err(CaptureError::EndOfStream)
    );
}

#[test]
fn qmeh_rejects_truncated_header_and_truncated_payload_as_io_error() {
    let valid = encode_qmeh_frame(true, 100, 200, &[1, 2, 3, 4, 5, 6]).expect("encode valid");

    let mut short_header = Cursor::new(valid[..12].to_vec());
    assert!(matches!(
        read_next_qmeh_frame(&mut short_header, 0, 1_000),
        Err(CaptureError::Io(msg)) if msg.contains("truncated QMEH frame header")
    ));

    let mut short_payload = Cursor::new(valid[..ENCODED_FRAME_HEADER_BYTES + 3].to_vec());
    assert!(matches!(
        read_next_qmeh_frame(&mut short_payload, 0, 1_000),
        Err(CaptureError::Io(msg)) if msg.contains("payload")
    ));
}

#[test]
fn qmeh_rejects_invalid_magic_zero_length_and_oversized_payload() {
    let mut bad_magic = encode_qmeh_frame(false, 10, 20, &[0xaa, 0xbb]).expect("encode");
    bad_magic[0..4].copy_from_slice(b"NOPE");
    let mut cursor = Cursor::new(bad_magic);
    assert!(matches!(
        read_next_qmeh_frame(&mut cursor, 0, 1_000),
        Err(CaptureError::Io(msg)) if msg.contains("magic")
    ));

    let mut zero_len = [0u8; ENCODED_FRAME_HEADER_BYTES];
    zero_len[0..4].copy_from_slice(ENCODED_FRAME_MAGIC);
    let mut cursor = Cursor::new(zero_len.to_vec());
    assert!(matches!(
        read_next_qmeh_frame(&mut cursor, 0, 1_000),
        Err(CaptureError::Io(msg)) if msg.contains("0 bytes")
    ));

    let mut oversized = [0u8; ENCODED_FRAME_HEADER_BYTES];
    oversized[0..4].copy_from_slice(ENCODED_FRAME_MAGIC);
    let over = MAX_ENCODED_FRAME_BYTES + 1;
    oversized[24..28].copy_from_slice(&over.to_le_bytes());
    let mut cursor = Cursor::new(oversized.to_vec());
    assert!(matches!(
        read_next_qmeh_frame(&mut cursor, 0, 1_000),
        Err(CaptureError::Io(msg)) if msg.contains("exceeds maximum")
    ));
}

#[test]
fn encode_qmeh_frame_rejects_empty_and_oversized_payload() {
    assert!(matches!(
        encode_qmeh_frame(true, 0, 0, &[]),
        Err(CaptureError::InvalidConfig(_))
    ));

    let too_large = vec![0u8; (MAX_ENCODED_FRAME_BYTES as usize) + 1];
    assert!(matches!(
        encode_qmeh_frame(false, 0, 0, &too_large),
        Err(CaptureError::InvalidConfig(_))
    ));
}

#[test]
fn parse_encoded_bridge_control_line_parses_all_encoder_kinds_and_tokens() {
    let cases = [
        ("nvenc-cuda", DirectEncoderKind::NvencCuda),
        ("nvenc", DirectEncoderKind::Nvenc),
        ("vaapi", DirectEncoderKind::VaApi),
        ("x264", DirectEncoderKind::X264),
    ];

    for (wire_enc, expected_enc) in cases {
        let line = format!(
            "READY backend=mutter-screencast encoder={wire_enc} node_id=77 stream_width=2560 stream_height=1440 used_restore_token=false display_picker_shown=false restore_token=\n"
        );
        let parsed = parse_encoded_bridge_control_line(&line).expect("valid READY line");
        assert_eq!(
            parsed,
            WaylandEncodedReady {
                backend: "mutter-screencast".to_string(),
                encoder: expected_enc,
                codec: DirectVideoCodec::H264,
                pipewire_node_id: 77,
                stream_width: 2560,
                stream_height: 1440,
                used_restore_token: false,
                display_picker_shown: false,
                restore_token: None,
            }
        );
    }

    let portal_line = "READY backend=xdg-desktop-portal encoder=nvenc-cuda node_id=92 stream_width=1920 stream_height=1080 used_restore_token=true display_picker_shown=false restore_token=tok_rotated_999";
    let parsed_portal = parse_encoded_bridge_control_line(portal_line).expect("portal READY");
    assert_eq!(parsed_portal.backend, "xdg-desktop-portal");
    assert_eq!(parsed_portal.encoder, DirectEncoderKind::NvencCuda);
    assert_eq!(parsed_portal.pipewire_node_id, 92);
    assert!(parsed_portal.used_restore_token);
    assert!(!parsed_portal.display_picker_shown);
    assert_eq!(
        parsed_portal.restore_token.as_deref(),
        Some("tok_rotated_999")
    );
}

#[test]
fn parse_encoded_bridge_control_line_maps_error_codes_and_rejects_malformed_lines() {
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=encoder_unavailable msg=no nvh264enc found"),
        Err(CaptureError::BackendUnavailable(msg)) if msg.contains("nvh264enc")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=backend_unavailable msg=no screencast bus"),
        Err(CaptureError::BackendUnavailable(msg)) if msg.contains("screencast")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=permission_denied msg=cancelled by user"),
        Err(CaptureError::PermissionDenied(msg)) if msg.contains("cancelled")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=restore_token_rejected msg=expired token"),
        Err(CaptureError::RestoreTokenRejected(msg)) if msg.contains("expired")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=invalid_config msg=bad args"),
        Err(CaptureError::InvalidConfig(msg)) if msg.contains("bad args")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("ERROR code=io msg=broken pipe"),
        Err(CaptureError::Io(msg)) if msg.contains("broken pipe")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("READY backend=mutter-screencast encoder=unknown node_id=42 stream_width=1920 stream_height=1080 used_restore_token=false display_picker_shown=false"),
        Err(CaptureError::Io(msg)) if msg.contains("encoder")
    ));
    assert!(matches!(
        parse_encoded_bridge_control_line("UNEXPECTED OUTPUT"),
        Err(CaptureError::Io(_))
    ));
}

#[test]
fn build_direct_gst_pipeline_desc_builds_all_four_encoders_without_videorate() {
    let pre_q = "queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream";
    let suffix = "h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false";

    let nvenc_cuda = build_direct_gst_pipeline_desc(
        81,
        None,
        1920,
        1080,
        8000,
        120,
        DirectEncoderKind::NvencCuda,
    )
    .expect("NvencCuda pipeline");
    assert_eq!(
        nvenc_cuda,
        format!(
            "pipewiresrc path=81 do-timestamp=true ! {pre_q} ! video/x-raw ! cudaupload ! cudaconvertscale ! video/x-raw(memory:CUDAMemory),format=NV12,width=1920,height=1080,colorimetry=bt709 ! nvh264enc preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate=8000 gop-size=120 bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 qp-min=10 qp-max=44 temporal-aq=false aud=false repeat-sequence-header=true ! {suffix}"
        )
    );
    assert!(!nvenc_cuda.contains("videorate"));
    assert!(!nvenc_cuda.contains("drop=true"));
    assert!(
        nvenc_cuda.find("leaky=downstream").expect("leaky queue")
            < nvenc_cuda.find("nvh264enc").expect("encoder")
    );

    let nvenc =
        build_direct_gst_pipeline_desc(81, None, 1920, 1080, 8000, 120, DirectEncoderKind::Nvenc)
            .expect("Nvenc pipeline");
    assert_eq!(
        nvenc,
        format!(
            "pipewiresrc path=81 do-timestamp=true ! {pre_q} ! videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format={{BGRx,BGRA,NV12}},width=1920,height=1080 ! nvh264enc preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate=8000 gop-size=120 bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 qp-min=10 qp-max=44 temporal-aq=false aud=false repeat-sequence-header=true ! {suffix}"
        )
    );
    assert!(!nvenc.contains("videorate"));
    assert!(!nvenc.contains("drop=true"));
    assert!(
        nvenc.find("leaky=downstream").expect("leaky queue")
            < nvenc.find("nvh264enc").expect("encoder")
    );

    let vaapi =
        build_direct_gst_pipeline_desc(81, None, 1280, 720, 4500, 60, DirectEncoderKind::VaApi)
            .expect("VaApi pipeline");
    assert_eq!(
        vaapi,
        format!(
            "pipewiresrc path=81 do-timestamp=true ! {pre_q} ! videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format=NV12,width=1280,height=720 ! vah264enc rate-control=cbr bitrate=4500 key-int-max=60 b-frames=0 ! {suffix}"
        )
    );
    assert!(!vaapi.contains("videorate"));
    assert!(!vaapi.contains("drop=true"));
    assert!(
        vaapi.find("leaky=downstream").expect("leaky queue")
            < vaapi.find("vah264enc").expect("encoder")
    );

    let x264 =
        build_direct_gst_pipeline_desc(81, None, 1280, 720, 3500, 60, DirectEncoderKind::X264)
            .expect("X264 pipeline");
    assert_eq!(
        x264,
        format!(
            "pipewiresrc path=81 do-timestamp=true ! {pre_q} ! videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format=I420,width=1280,height=720 ! x264enc tune=zerolatency speed-preset=ultrafast bitrate=3500 key-int-max=60 bframes=0 byte-stream=true ! {suffix}"
        )
    );
    assert!(!x264.contains("videorate"));
    assert!(!x264.contains("drop=true"));
    assert!(
        x264.find("leaky=downstream").expect("leaky queue")
            < x264.find("x264enc").expect("encoder")
    );
}

#[test]
fn build_direct_gst_pipeline_desc_includes_optional_pipewire_fd() {
    let with_fd = build_direct_gst_pipeline_desc(
        74,
        Some(19),
        1920,
        1080,
        6000,
        120,
        DirectEncoderKind::NvencCuda,
    )
    .expect("pipeline with pw_fd");
    assert!(with_fd.starts_with(
        "pipewiresrc fd=19 path=74 do-timestamp=true ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! video/x-raw ! cudaupload"
    ));
}

#[test]
fn build_direct_gst_pipeline_desc_validates_invalid_parameters() {
    assert!(matches!(
        build_direct_gst_pipeline_desc(0, None, 1920, 1080, 6000, 60, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(
            74,
            Some(-1),
            1920,
            1080,
            6000,
            60,
            DirectEncoderKind::Nvenc
        ),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(74, None, 1, 1080, 6000, 60, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(74, None, 1920, 1, 6000, 60, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(74, None, 1921, 1080, 6000, 60, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(74, None, 1920, 1080, 0, 60, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        build_direct_gst_pipeline_desc(74, None, 1920, 1080, 6000, 0, DirectEncoderKind::Nvenc),
        Err(CaptureError::InvalidConfig(_))
    ));
}

#[test]
fn encoder_preference_and_kind_strings_and_hardware_flags() {
    assert_eq!(
        DirectEncoderPreference::default(),
        DirectEncoderPreference::Auto
    );
    assert_eq!(DirectEncoderPreference::Auto.as_str(), "auto");
    assert_eq!(DirectEncoderPreference::Nvenc.as_str(), "nvenc");
    assert_eq!(DirectEncoderPreference::VaApi.as_str(), "vaapi");
    assert_eq!(DirectEncoderPreference::X264.as_str(), "x264");

    assert_eq!(DirectEncoderKind::NvencCuda.as_str(), "nvenc-cuda");
    assert_eq!(DirectEncoderKind::Nvenc.as_str(), "nvenc");
    assert_eq!(DirectEncoderKind::VaApi.as_str(), "vaapi");
    assert_eq!(DirectEncoderKind::X264.as_str(), "x264");

    assert!(DirectEncoderKind::NvencCuda.is_hardware());
    assert!(DirectEncoderKind::Nvenc.is_hardware());
    assert!(DirectEncoderKind::VaApi.is_hardware());
    assert!(!DirectEncoderKind::X264.is_hardware());

    let unsupported = CaptureError::UnsupportedPlatform("macOS host".into());
    assert!(unsupported.to_string().contains("macOS host"));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_connect_returns_unsupported_platform() {
    let config = WaylandEncodedConfig {
        width: 1920,
        height: 1080,
        scale_percent: 100,
        fps: 60,
        bitrate_kbps: 8000,
        gop_size: 120,
        max_frames: Some(5),
        profile: "default".to_string(),
        token_store_dir: PathBuf::from("/tmp/quickmote-unused-token-dir"),
        source_types: vec![PortalSourceType::Monitor],
        cursor_mode: PortalCursorMode::Embedded,
        allow_interactive: false,
        start_timeout_secs: 5,
        backend_preference: WaylandBackendPreference::Auto,
        encoder_preference: DirectEncoderPreference::Auto,
        connector: None,
    };

    let err = WaylandEncodedH264Source::connect(config)
        .expect_err("non-Linux Wayland encoded connect must fail honestly");
    assert!(matches!(err, CaptureError::UnsupportedPlatform(_)));
}

#[test]
fn wayland_encoded_config_preserves_pipeline_and_portal_settings() {
    let config = WaylandEncodedConfig {
        width: 1920,
        height: 1080,
        scale_percent: 100,
        fps: 60,
        bitrate_kbps: 8000,
        gop_size: 120,
        max_frames: Some(10),
        profile: "default".to_string(),
        token_store_dir: PathBuf::from("/tmp/quickmote-config-test"),
        source_types: vec![PortalSourceType::Monitor, PortalSourceType::Virtual],
        cursor_mode: PortalCursorMode::Embedded,
        allow_interactive: false,
        start_timeout_secs: 10,
        backend_preference: WaylandBackendPreference::MutterDirect,
        encoder_preference: DirectEncoderPreference::Nvenc,
        connector: Some("DP-1".to_string()),
    };

    assert_eq!(config.width, 1920);
    assert_eq!(config.height, 1080);
    assert_eq!(config.fps, 60);
    assert_eq!(config.bitrate_kbps, 8000);
    assert_eq!(config.gop_size, 120);
    assert_eq!(config.max_frames, Some(10));
    assert_eq!(
        config.backend_preference,
        WaylandBackendPreference::MutterDirect
    );
    assert_eq!(config.encoder_preference, DirectEncoderPreference::Nvenc);
    assert_eq!(config.connector.as_deref(), Some("DP-1"));
    assert_eq!(config.source_types.len(), 2);
}

#[test]
fn encoded_frame_source_trait_supports_pull_keyframe_and_send() {
    fn assert_send<T: Send>() {}
    assert_send::<WaylandEncodedH264Source>();

    struct StubEncodedSource {
        info: CaptureSourceInfo,
        encoder: DirectEncoderKind,
        keyframe_requested: bool,
        stopped: bool,
        seq: u64,
    }

    impl EncodedFrameSource for StubEncodedSource {
        fn info(&self) -> &CaptureSourceInfo {
            &self.info
        }

        fn encoder_kind(&self) -> DirectEncoderKind {
            self.encoder
        }

        fn next_encoded_frame(&mut self) -> Result<EncodedCaptureFrame, CaptureError> {
            if self.stopped {
                return Err(CaptureError::EndOfStream);
            }
            let seq = self.seq;
            self.seq += 1;
            let is_keyframe = seq == 0 || std::mem::take(&mut self.keyframe_requested);
            Ok(EncodedCaptureFrame {
                sequence: seq,
                is_keyframe,
                capture_start_us: 100,
                capture_done_us: 300,
                encode_start_us: 300,
                encode_done_us: 1_500,
                payload: vec![0, 0, 0, 1, if is_keyframe { 0x65 } else { 0x41 }],
            })
        }

        fn request_keyframe(&mut self) -> Result<(), CaptureError> {
            if self.stopped {
                return Err(CaptureError::EndOfStream);
            }
            self.keyframe_requested = true;
            Ok(())
        }

        fn stop(&mut self) {
            self.stopped = true;
        }
    }

    let mut src = StubEncodedSource {
        info: CaptureSourceInfo {
            kind: CaptureSourceKind::WaylandPortalPipeWire,
            width: 1920,
            height: 1080,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: "mutter-screencast:pipewire-node-81:nvenc-cuda (1920x1080)".into(),
            used_restore_token: false,
            display_picker_shown: false,
        },
        encoder: DirectEncoderKind::NvencCuda,
        keyframe_requested: false,
        stopped: false,
        seq: 0,
    };

    assert_eq!(src.encoder_kind(), DirectEncoderKind::NvencCuda);
    assert_eq!(src.info().width, 1920);
    assert!(src.next_encoded_frame().expect("frame 0").is_keyframe);
    assert!(!src.next_encoded_frame().expect("frame 1").is_keyframe);
    src.request_keyframe().expect("request keyframe");
    assert!(src.next_encoded_frame().expect("frame 2 IDR").is_keyframe);
    src.stop();
    assert_eq!(src.next_encoded_frame(), Err(CaptureError::EndOfStream));
    assert_eq!(src.request_keyframe(), Err(CaptureError::EndOfStream));
}

#[test]
fn embedded_python_bridge_script_is_valid_python_and_has_required_elements() {
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("GstForceKeyUnit"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("video_event_new_upstream_force_key_unit"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("configure_nvh264enc"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("configure_nvh265enc"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("nvh265enc"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("h265parse"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("choose_codec_and_candidates"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("BGRx"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("cudaconvert"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("cudascale"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("rc-lookahead"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("spatial-aq"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("temporal-aq"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("low-latency-hp"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("PIPELINE_FALLBACK"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("b\"QMEH\""));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("DELTA_UNIT"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("alignment=au"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("encoder_unavailable"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("acquire_idle_inhibit"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("release_idle_inhibit"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("org.gnome.SessionManager"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("WARN keyframe_request_failed"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("reacquire_mutter"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("pre_enc_q"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("\"leaky\""));
    assert!(
        WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(sink, \"max-buffers\", 8)")
    );
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(sink, \"drop\", False)"));
    assert!(!WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(sink, \"drop\", True)"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(enc, \"max-bitrate\""));
    assert!(
        WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(enc, \"vbv-buffer-size\"")
    );
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains(
        "set_enum_candidates(enc, \"rc-mode\", [\"cbr-ld-hq\", \"cbr-hq\", \"cbr\", \"vbr\"])"
    ));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(enc, \"qp-min\", 10)"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("set_prop_if_supported(enc, \"qp-max\", 44)"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT
        .contains("return max(200, min(1200, (bitrate_kbps * 2) // 60))"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("QUICKMOTE_INTRA_REFRESH"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT
        .contains("set_prop_if_supported(enc, \"intra-refresh\", True)"));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT
        .contains("set_prop_if_supported(enc, \"intra-refresh-period\""));
    assert!(WAYLAND_ENCODED_BRIDGE_SCRIPT
        .contains("os.environ.get(\"QUICKMOTE_PREFER_HEVC\", \"1\").strip() != \"0\""));
    assert!(!WAYLAND_ENCODED_BRIDGE_SCRIPT.contains("videorate"));

    let mut child = Command::new("python3")
        .args([
            "-c",
            "import ast, sys; src = sys.stdin.read(); ast.parse(src); compile(src, '<bridge>', 'exec')",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 must be available to syntax-check embedded bridge script");

    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("python3 stdin");
        stdin
            .write_all(WAYLAND_ENCODED_BRIDGE_SCRIPT.as_bytes())
            .expect("write script to python3 stdin");
    }

    let output = child
        .wait_with_output()
        .expect("wait for python3 ast.parse");
    assert!(
        output.status.success(),
        "embedded Python bridge script failed ast.parse: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn classify_unexpected_bridge_eof_surfaces_gst_errors_and_nonzero_exits() {
    let clean =
        quickmote_capture::classify_unexpected_bridge_eof(Some(0), "READY backend=mutter\n");
    assert_eq!(clean, CaptureError::EndOfStream);

    let gst_err = quickmote_capture::classify_unexpected_bridge_eof(
        Some(0),
        "READY backend=mutter\nGST_ERROR nvenc session lost\n",
    );
    assert!(
        matches!(gst_err, CaptureError::Io(ref msg) if msg.contains("GST_ERROR nvenc session lost")),
        "expected CaptureError::Io with GST_ERROR detail, got {gst_err:?}"
    );

    let nonzero =
        quickmote_capture::classify_unexpected_bridge_eof(Some(1), "WARN stream_interrupted\n");
    assert!(
        matches!(nonzero, CaptureError::Io(ref msg) if msg.contains("exit_code=1")),
        "expected CaptureError::Io on non-zero exit, got {nonzero:?}"
    );
}

#[test]
fn ultrawide_5120x1440_selects_direct_hevc_pipeline_and_parses_hevc_ready_line() {
    assert_eq!(DIRECT_H264_MAX_HARDWARE_DIMENSION, 4096);
    assert_eq!(ENCODED_FRAME_FLAG_HEVC, 0x02);
    assert_eq!(
        DirectVideoCodec::recommended_for_dimensions(3840, 2160),
        DirectVideoCodec::H264
    );
    assert_eq!(
        DirectVideoCodec::recommended_for_dimensions(5120, 1440),
        DirectVideoCodec::Hevc
    );

    let hevc_nvenc = build_direct_gst_pipeline_desc_for_codec(
        81,
        None,
        5120,
        1440,
        24_000,
        120,
        DirectEncoderKind::NvencCuda,
        DirectVideoCodec::Hevc,
    )
    .expect("5120x1440 HEVC NVENC CUDA pipeline");
    assert!(hevc_nvenc.contains("nvh265enc"));
    assert!(hevc_nvenc.contains("h265parse config-interval=-1"));
    assert!(hevc_nvenc.contains("video/x-h265,stream-format=byte-stream,alignment=au"));
    assert!(hevc_nvenc.contains("width=5120,height=1440"));
    assert!(hevc_nvenc
        .contains("queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream"));
    assert!(hevc_nvenc
        .contains("appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false"));
    assert!(!hevc_nvenc.contains("drop=true"));
    assert!(
        hevc_nvenc.find("leaky=downstream").expect("leaky queue")
            < hevc_nvenc.find("nvh265enc").expect("nvh265enc")
    );
    assert!(!hevc_nvenc.contains("videorate"));

    let ready_hevc = "READY backend=mutter-screencast encoder=nvenc-cuda codec=hevc node_id=88 stream_width=5120 stream_height=1440 used_restore_token=false display_picker_shown=false restore_token=";
    let parsed = parse_encoded_bridge_control_line(ready_hevc).expect("HEVC READY line");
    assert_eq!(parsed.codec, DirectVideoCodec::Hevc);
    assert_eq!(parsed.encoder, DirectEncoderKind::NvencCuda);
    assert_eq!(parsed.stream_width, 5120);
    assert_eq!(parsed.stream_height, 1440);
}

#[test]
fn wayland_encoded_bridge_script_passes_python_syntax_and_scaling_invariants() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let script = quickmote_capture::WAYLAND_ENCODED_BRIDGE_SCRIPT;
    let mut child = Command::new("python3")
        .args(["-c", "import ast, sys; ast.parse(sys.stdin.read())"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3 for WAYLAND_ENCODED_BRIDGE_SCRIPT syntax check");
    child
        .stdin
        .take()
        .expect("python3 stdin")
        .write_all(script.as_bytes())
        .expect("write script to python3 stdin");
    let output = child.wait_with_output().expect("wait for python3");
    assert!(
        output.status.success(),
        "WAYLAND_ENCODED_BRIDGE_SCRIPT has Python syntax error: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Native resolution scaling and READY reporting invariants.
    assert!(script.contains("QUICKMOTE_SCALE_PERCENT"));
    assert!(script.contains("scaled_w = (raw_w * scale_percent) // 100"));
    assert!(script.contains("stream_width={eff_w} stream_height={eff_h}"));
    assert!(!script.contains("stream_width={stream_w} stream_height={stream_h}"));
    // Mutter direct path must clean up and classify encoder_unavailable on pipeline resolution errors.
    assert!(script.contains("stop_mutter()\n            emit_error(\"encoder_unavailable\""));
    // HEVC flag check must reference stream_codec (not undefined active_codec).
    assert!(script.contains("if stream_codec == \"hevc\":"));
    assert!(!script.contains("active_codec"));
}

#[test]
fn embedded_bridge_nvenc_rate_control_vbv_and_hevc_defaults_behavior() {
    use std::io::Write;

    let harness = r#"
import ast
import os
import sys

src = sys.stdin.read()
tree = ast.parse(src)
compile(src, '<bridge>', 'exec')

# Extract pure helper definitions from the embedded bridge script without requiring gi/Gst.
needed = {
    'H264_MAX_HARDWARE_DIMENSION',
    'set_prop_if_supported',
    'set_enum_candidates',
    'candidate_encoders',
    'choose_codec_and_candidates',
    'nvenc_vbv_kbits',
    'nvenc_max_bitrate_kbps',
    'configure_nvh264enc',
}
selected = []
for node in tree.body:
    if isinstance(node, ast.FunctionDef) and node.name in needed:
        selected.append(node)
    elif isinstance(node, ast.Assign):
        for target in node.targets:
            if isinstance(target, ast.Name) and target.id in needed:
                selected.append(node)
                break

mod = ast.Module(body=selected, type_ignores=[])
ns = {'os': os, 'has_element': lambda _name: False}
exec(compile(mod, '<bridge-helpers>', 'exec'), ns)

# 1. Verify tighter 2-frame VBV bounds (200..=1200 kbits).
nvenc_vbv_kbits = ns['nvenc_vbv_kbits']
assert nvenc_vbv_kbits(1_000) == 200
assert nvenc_vbv_kbits(12_000) == 400
assert nvenc_vbv_kbits(24_000) == 800
assert nvenc_vbv_kbits(36_000) == 1200
assert nvenc_vbv_kbits(100_000) == 1200
for kbps in (500, 4_000, 8_000, 15_000, 25_000, 50_000, 80_000):
    vbv = nvenc_vbv_kbits(kbps)
    assert 200 <= vbv <= 1200, f"unexpected vbv {vbv} for {kbps} kbps"

# 2. Verify configure_nvh264enc prefers cbr-ld-hq, qp-max=44, and optional intra-refresh.
class FakeEnc:
    def __init__(self, supported):
        self.supported = set(supported)
        self.props = {}
    def find_property(self, name):
        return object() if name in self.supported else None
    def set_property(self, name, val):
        self.props[name] = val

all_props = {
    'preset', 'zerolatency', 'rc-mode', 'bitrate', 'max-bitrate',
    'vbv-buffer-size', 'qp-min', 'qp-max', 'gop-size', 'bframes',
    'rc-lookahead', 'spatial-aq', 'aq-strength', 'temporal-aq',
    'aud', 'repeat-sequence-header', 'intra-refresh', 'intra-refresh-period',
}

os.environ.pop('QUICKMOTE_INTRA_REFRESH', None)
enc_default = FakeEnc(all_props)
ns['configure_nvh264enc'](enc_default, 18_000, 120)
assert enc_default.props['rc-mode'] == 'cbr-ld-hq'
assert enc_default.props['qp-min'] == 10
assert enc_default.props['qp-max'] == 44
assert enc_default.props['vbv-buffer-size'] == 600
assert 'intra-refresh' not in enc_default.props

os.environ['QUICKMOTE_INTRA_REFRESH'] = '1'
enc_ir = FakeEnc(all_props)
ns['configure_nvh264enc'](enc_ir, 18_000, 120)
assert enc_ir.props['intra-refresh'] is True
assert enc_ir.props['intra-refresh-period'] == 120
os.environ.pop('QUICKMOTE_INTRA_REFRESH', None)

# 3. Verify hardware HEVC is preferred by default, with clean fallback to H.264.
hw_elems = {
    'h265parse', 'h264parse', 'cudaupload', 'cudaconvertscale',
    'nvh265enc', 'nvh264enc', 'videoconvert', 'videoscale', 'x264enc', 'x265enc',
}
ns['has_element'] = lambda name: name in hw_elems
os.environ.pop('QUICKMOTE_PREFER_HEVC', None)
codec, cands = ns['choose_codec_and_candidates']('auto', 1920, 1080)
assert codec == 'hevc' and 'nvenc-cuda' in cands and 'x264' not in cands

# Explicit x264 preference must stay on H.264 for <= 4096 dimensions.
codec, cands = ns['choose_codec_and_candidates']('x264', 1920, 1080)
assert codec == 'h264' and cands == ['x264']

# Explicit QUICKMOTE_PREFER_HEVC=0 forces H.264 for <= 4096 dimensions.
os.environ['QUICKMOTE_PREFER_HEVC'] = '0'
codec, cands = ns['choose_codec_and_candidates']('auto', 1920, 1080)
assert codec == 'h264' and 'nvenc-cuda' in cands

# Ultrawide > 4096 still uses HEVC even when QUICKMOTE_PREFER_HEVC=0.
codec, cands = ns['choose_codec_and_candidates']('auto', 5120, 1440)
assert codec == 'hevc' and 'nvenc-cuda' in cands

# Without hardware HEVC plugins, default falls back cleanly to H.264.
os.environ.pop('QUICKMOTE_PREFER_HEVC', None)
ns['has_element'] = lambda name: name in {'h265parse', 'h264parse', 'videoconvert', 'videoscale', 'x264enc', 'x265enc'}
codec, cands = ns['choose_codec_and_candidates']('auto', 1920, 1080)
assert codec == 'h264' and cands == ['x264']
"#;

    let mut child = Command::new("python3")
        .args(["-c", harness])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3 for embedded bridge behavior test");

    child
        .stdin
        .take()
        .expect("python3 stdin")
        .write_all(WAYLAND_ENCODED_BRIDGE_SCRIPT.as_bytes())
        .expect("write bridge script to python3 stdin");

    let output = child.wait_with_output().expect("wait for python3 harness");
    assert!(
        output.status.success(),
        "embedded bridge behavior harness failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
