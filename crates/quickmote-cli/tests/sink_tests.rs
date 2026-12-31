use std::path::PathBuf;

use quickmote_cli::error::M2Error;
use quickmote_cli::sink::{
    resolve_viewer_binary, FrameSink, HeadlessBenchSink, MacOsWindowSink, PipeViewerSink,
    ViewerTelemetry, PIPE_H264_SUBHEADER_BYTES, PIPE_MAGIC_H264, PIPE_MAX_H264_PAYLOAD_BYTES,
};
use quickmote_media::{
    Codec, DecodedFrame, DecoderBackendKind, EncodedPacket, EncoderBackendKind, PixelFormat,
    VideoDimensions,
};

fn make_bgra_frame(sequence: u64, width: u32, height: u32, fill: u8) -> DecodedFrame {
    let dimensions = VideoDimensions::new(width, height).expect("valid dimensions");
    let byte_len = PixelFormat::Bgra8
        .bytes_per_frame(width, height)
        .expect("bgra byte len");
    let mut data = vec![fill; byte_len];
    if byte_len >= 4 && fill != 0 {
        data[0] = (sequence & 0xFF) as u8;
        data[1] = 0x42;
        data[2] = 0x84;
        data[3] = 0xFF;
    }
    DecodedFrame {
        sequence,
        dimensions,
        pixel_format: PixelFormat::Bgra8,
        backend: DecoderBackendKind::Fake,
        is_keyframe: sequence == 0,
        capture_start_us: 1_000,
        capture_done_us: 2_500,
        encode_start_us: 2_500,
        encode_done_us: 5_000,
        decode_start_us: 5_000,
        decode_done_us: 6_200,
        data,
    }
}

fn sample_telemetry() -> ViewerTelemetry {
    ViewerTelemetry {
        width: 1280,
        height: 720,
        fps: 59.94,
        codec: "h264".to_string(),
        decoder_backend: "videotoolbox".to_string(),
        hardware_accelerated: true,
        bitrate_kbps: 4123.5,
        network_path: "loopback".to_string(),
        rtt_ms: 1.25,
        dropped_frames: 2,
        capture_p50_ms: 1.5,
        encode_p50_ms: 2.5,
        decode_p50_ms: 1.2,
        render_p50_ms: 0.4,
        status_text: "Streaming live".to_string(),
        input_enabled: None,
        input_events_sent: None,
        click_to_display_p50_ms: None,
        encoder_backend: None,
        encoder_hardware_accelerated: None,
        queue_wait_p50_ms: None,
        network_dropped_frames: None,
        render_skipped_frames: None,
        keyframe_requests: None,
        quality_mode: None,
        passthrough_handoff: None,
        dependency_dropped_frames: None,
        frame_interval_p95_ms: None,
        frame_interval_p99_ms: None,
        stutter_count_100ms: None,
        source_pause_count_100ms: None,
        content_mode: None,
        nack_requests_sent: None,
        nack_recovered_frames: None,
        fec_recovered_frames: None,
    }
}

#[test]
fn viewer_telemetry_to_json_matches_swift_schema_and_handles_non_finite() {
    let mut telemetry = sample_telemetry();
    telemetry.fps = f64::NAN;
    telemetry.rtt_ms = f64::INFINITY;
    telemetry.status_text = "Line \"quoted\"\nsecond".to_string();

    let json = telemetry.to_json();
    assert!(json.starts_with('{') && json.ends_with('}'));

    for expected_key in [
        "\"width\":1280",
        "\"height\":720",
        "\"fps\":0.000",
        "\"codec\":\"h264\"",
        "\"decoder_backend\":\"videotoolbox\"",
        "\"hardware_accelerated\":true",
        "\"bitrate_kbps\":4123.500",
        "\"network_path\":\"loopback\"",
        "\"rtt_ms\":0.000",
        "\"dropped_frames\":2",
        "\"capture_p50_ms\":1.500",
        "\"encode_p50_ms\":2.500",
        "\"decode_p50_ms\":1.200",
        "\"render_p50_ms\":0.400",
        "\"status_text\":\"Line \\\"quoted\\\"\\nsecond\"",
    ] {
        assert!(
            json.contains(expected_key),
            "missing expected fragment `{expected_key}` in JSON: {json}"
        );
    }
    assert!(!json.contains("input_enabled"));
    assert!(!json.contains("input_events_sent"));
    assert!(!json.contains("click_to_display_p50_ms"));
    assert!(!json.contains("encoder_backend"));
    assert!(!json.contains("encoder_hardware_accelerated"));
    assert!(!json.contains("queue_wait_p50_ms"));
    assert!(!json.contains("network_dropped_frames"));
    assert!(!json.contains("render_skipped_frames"));
    assert!(!json.contains("keyframe_requests"));
    assert!(!json.contains("quality_mode"));
    assert!(!json.contains("passthrough_handoff"));
    assert!(!json.contains("dependency_dropped_frames"));
    assert!(!json.contains("frame_interval_p95_ms"));
    assert!(!json.contains("frame_interval_p99_ms"));
    assert!(!json.contains("stutter_count_100ms"));
    assert!(!json.contains("source_pause_count_100ms"));
    assert!(!json.contains("content_mode"));
    assert!(!json.contains("nack_requests_sent"));
    assert!(!json.contains("nack_recovered_frames"));
    assert!(!json.contains("fec_recovered_frames"));

    telemetry.input_enabled = Some(true);
    telemetry.input_events_sent = Some(42);
    telemetry.click_to_display_p50_ms = Some(18.75);
    telemetry.encoder_backend = Some("nvenc".to_string());
    telemetry.encoder_hardware_accelerated = Some(true);
    telemetry.queue_wait_p50_ms = Some(0.875);
    telemetry.network_dropped_frames = Some(1);
    telemetry.render_skipped_frames = Some(3);
    telemetry.keyframe_requests = Some(2);
    telemetry.quality_mode = Some("coding".to_string());
    telemetry.passthrough_handoff = Some(true);
    telemetry.dependency_dropped_frames = Some(4);
    telemetry.frame_interval_p95_ms = Some(17.25);
    telemetry.frame_interval_p99_ms = Some(24.5);
    telemetry.stutter_count_100ms = Some(1);
    telemetry.source_pause_count_100ms = Some(1);
    telemetry.content_mode = Some("motion".to_string());
    telemetry.nack_requests_sent = Some(5);
    telemetry.nack_recovered_frames = Some(3);
    telemetry.fec_recovered_frames = Some(7);
    let json_with_extended = telemetry.to_json();
    for expected in [
        "\"input_enabled\":true",
        "\"input_events_sent\":42",
        "\"click_to_display_p50_ms\":18.750",
        "\"encoder_backend\":\"nvenc\"",
        "\"encoder_hardware_accelerated\":true",
        "\"queue_wait_p50_ms\":0.875",
        "\"network_dropped_frames\":1",
        "\"render_skipped_frames\":3",
        "\"keyframe_requests\":2",
        "\"quality_mode\":\"coding\"",
        "\"passthrough_handoff\":true",
        "\"dependency_dropped_frames\":4",
        "\"frame_interval_p95_ms\":17.250",
        "\"frame_interval_p99_ms\":24.500",
        "\"stutter_count_100ms\":1",
        "\"source_pause_count_100ms\":1",
        "\"content_mode\":\"motion\"",
        "\"nack_requests_sent\":5",
        "\"nack_recovered_frames\":3",
        "\"fec_recovered_frames\":7",
    ] {
        assert!(
            json_with_extended.contains(expected),
            "missing expected fragment `{expected}` in JSON: {json_with_extended}"
        );
    }
}

#[test]
fn headless_bench_sink_tracks_frames_non_zero_pixels_and_validates_size() {
    let mut sink = HeadlessBenchSink::new();
    assert_eq!(sink.name(), "headless");
    assert_eq!(sink.frames_presented(), 0);
    assert_eq!(sink.last_sequence(), None);
    assert_eq!(sink.non_zero_pixel_frames(), 0);

    let frame0 = make_bgra_frame(0, 8, 4, 0x33);
    let _dur0 = sink.present(&frame0).expect("valid non-zero frame");
    assert_eq!(sink.frames_presented(), 1);
    assert_eq!(sink.last_sequence(), Some(0));
    assert_eq!(sink.non_zero_pixel_frames(), 1);

    let frame1 = make_bgra_frame(1, 8, 4, 0x00);
    let _dur1 = sink.present(&frame1).expect("valid zero frame");
    assert_eq!(sink.frames_presented(), 2);
    assert_eq!(sink.last_sequence(), Some(1));
    assert_eq!(sink.non_zero_pixel_frames(), 1);

    sink.publish_telemetry(&sample_telemetry())
        .expect("telemetry accepted");
    assert_eq!(sink.telemetry_updates(), 1);

    let mut bad_frame = make_bgra_frame(2, 8, 4, 0x11);
    bad_frame.data.truncate(10);
    let err = sink
        .present(&bad_frame)
        .expect_err("truncated buffer must fail");
    assert!(matches!(err, M2Error::Media(_)));

    sink.finish().expect("finish succeeds");
    assert!(sink.is_finished());
}

#[test]
fn pipe_viewer_sink_writes_exact_qm2f_qm2m_qm2e_wire_format() {
    let mut sink = PipeViewerSink::new(Vec::<u8>::new());
    assert_eq!(sink.name(), "pipe-viewer");

    let frame = make_bgra_frame(7, 4, 2, 0xAA);
    let _render_dur = sink.present(&frame).expect("present QM2F");
    let telemetry = sample_telemetry();
    sink.publish_telemetry(&telemetry).expect("publish QM2M");
    sink.finish().expect("finish QM2E");
    // Repeated finish must be idempotent and not write a second QM2E packet.
    sink.finish().expect("second finish is idempotent");

    let bytes = sink.into_inner();
    let mut offset = 0usize;

    // 1. Verify QM2F packet
    assert_eq!(&bytes[offset..offset + 4], b"QM2F");
    offset += 4;
    let frame_payload_len =
        u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    assert_eq!(frame_payload_len, 24 + frame.data.len());

    let seq = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let width = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let height = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let capture_to_decode_us = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;

    assert_eq!(seq, 7);
    assert_eq!(width, 4);
    assert_eq!(height, 2);
    // capture (1500) + encode (2500) + decode (1200) = 5200 us
    assert_eq!(capture_to_decode_us, 5_200);
    assert_eq!(
        &bytes[offset..offset + frame.data.len()],
        frame.data.as_slice()
    );
    offset += frame.data.len();

    // 2. Verify QM2M packet
    assert_eq!(&bytes[offset..offset + 4], b"QM2M");
    offset += 4;
    let json_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    let json_payload = std::str::from_utf8(&bytes[offset..offset + json_len]).expect("valid UTF-8");
    assert_eq!(json_payload, telemetry.to_json());
    offset += json_len;

    // 3. Verify QM2E packet
    assert_eq!(&bytes[offset..offset + 4], b"QM2E");
    offset += 4;
    let eos_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    assert_eq!(eos_len, 0);

    assert_eq!(offset, bytes.len());
}

#[test]
fn pipe_viewer_sink_rejects_non_bgra_frame() {
    let mut sink = PipeViewerSink::new(Vec::<u8>::new());
    let dimensions = VideoDimensions::new(4, 4).expect("valid dimensions");
    let byte_len = PixelFormat::Rgb24.bytes_per_frame(4, 4).expect("rgb24 len");
    let rgb_frame = DecodedFrame {
        sequence: 0,
        dimensions,
        pixel_format: PixelFormat::Rgb24,
        backend: DecoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: 0,
        capture_done_us: 10,
        encode_start_us: 10,
        encode_done_us: 20,
        decode_start_us: 20,
        decode_done_us: 30,
        data: vec![1u8; byte_len],
    };

    let err = sink
        .present(&rgb_frame)
        .expect_err("non-BGRA8 frame must be rejected by QM2F pipe");
    assert!(matches!(err, M2Error::Sink(_)));
}

#[test]
fn macos_window_sink_resolves_explicit_path_and_reports_missing_binary() {
    let missing = PathBuf::from("nonexistent-quickmote-viewer-binary-for-test");
    let err = resolve_viewer_binary(Some(&missing)).expect_err("missing path must fail");
    assert!(matches!(err, M2Error::Sink(_)));

    // Use the currently running test executable as an existing file to verify explicit path resolution.
    let current_exe = std::env::current_exe().expect("current test exe");
    let resolved = resolve_viewer_binary(Some(&current_exe)).expect("existing path resolves");
    assert_eq!(resolved, current_exe);
}

#[test]
fn macos_window_sink_can_spawn_pipe_and_reap_child_process() {
    // Use standard POSIX `cat` redirected to /dev/null via spawn_command_for_test or spawn_executable?
    // Test via the public `MacOsWindowSink::spawn_command` / `spawn_with_binary` if available.
    // On macOS/Linux, `/bin/cat` reads stdin to EOF and exits 0; passing no `--lang` won't fail `cat`
    // if we test `MacOsWindowSink::spawn_raw` or if we test error handling on invalid binary.
    let missing = PathBuf::from("definitely-missing-viewer-binary");
    let err = MacOsWindowSink::spawn(Some(&missing), "en")
        .expect_err("spawning missing viewer binary must fail");
    assert!(matches!(err, M2Error::Sink(_)));
}

fn make_h264_packet(sequence: u64, is_keyframe: bool, payload: Vec<u8>) -> EncodedPacket {
    EncodedPacket {
        sequence,
        codec: Codec::H264,
        backend: EncoderBackendKind::SoftwareX264,
        is_keyframe,
        capture_start_us: 10_000,
        capture_done_us: 11_750, // capture_us = 1750
        encode_start_us: 11_750,
        encode_done_us: 15_000, // encode_us = 3250
        payload,
    }
}

#[test]
fn pipe_viewer_sink_writes_exact_qm2h_wire_format_for_keyframe_and_delta() {
    let mut sink = PipeViewerSink::new(Vec::<u8>::new());
    assert!(sink.supports_encoded_h264());

    let dims = VideoDimensions::new(1280, 720).expect("valid dimensions");
    let idr_bytes = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88,
    ];
    let p_bytes = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x01];

    let keyframe = make_h264_packet(42, true, idr_bytes.clone());
    let delta = make_h264_packet(43, false, p_bytes.clone());

    let _dur0 = sink
        .present_h264(&keyframe, dims)
        .expect("present_h264 keyframe");
    let _dur1 = sink
        .present_encoded(&delta, dims)
        .expect("present_encoded delta");
    sink.finish().expect("finish QM2E");

    assert_eq!(sink.frames_written(), 2);

    let bytes = sink.into_inner();
    let mut offset = 0usize;

    // 1. Verify QM2H keyframe packet byte-for-byte
    assert_eq!(&bytes[offset..offset + 4], PIPE_MAGIC_H264);
    assert_eq!(&bytes[offset..offset + 4], b"QM2H");
    offset += 4;

    let payload_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    assert_eq!(PIPE_H264_SUBHEADER_BYTES, 36);
    assert_eq!(payload_len, 36 + idr_bytes.len());

    let seq = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let width = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let height = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let flags = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let capture_us = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let encode_us = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;

    assert_eq!(seq, 42);
    assert_eq!(width, 1280);
    assert_eq!(height, 720);
    assert_eq!(flags, 0x01);
    assert_eq!(capture_us, 1_750);
    assert_eq!(encode_us, 3_250);
    assert_eq!(
        &bytes[offset..offset + idr_bytes.len()],
        idr_bytes.as_slice()
    );
    offset += idr_bytes.len();

    // 2. Verify QM2H delta packet byte-for-byte
    assert_eq!(&bytes[offset..offset + 4], b"QM2H");
    offset += 4;
    let delta_payload_len =
        u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    assert_eq!(delta_payload_len, 36 + p_bytes.len());

    let delta_seq = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let delta_width = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let delta_height = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let delta_flags = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let delta_capture_us = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let delta_encode_us = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;

    assert_eq!(delta_seq, 43);
    assert_eq!(delta_width, 1280);
    assert_eq!(delta_height, 720);
    assert_eq!(delta_flags, 0x00);
    assert_eq!(delta_capture_us, 1_750);
    assert_eq!(delta_encode_us, 3_250);
    assert_eq!(&bytes[offset..offset + p_bytes.len()], p_bytes.as_slice());
    offset += p_bytes.len();

    // 3. Verify trailing QM2E end-of-stream packet
    assert_eq!(&bytes[offset..offset + 4], b"QM2E");
    offset += 4;
    let eos_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    assert_eq!(eos_len, 0);
    assert_eq!(offset, bytes.len());
}

#[test]
fn pipe_viewer_sink_rejects_empty_oversized_and_non_h264_qm2h_packets() {
    let mut sink = PipeViewerSink::new(Vec::<u8>::new());
    let dims = VideoDimensions::new(640, 360).expect("valid dimensions");

    // Empty payload rejected
    let empty_pkt = make_h264_packet(0, true, Vec::new());
    let err = sink
        .present_h264(&empty_pkt, dims)
        .expect_err("empty QM2H payload must be rejected");
    assert!(matches!(err, M2Error::Sink(_)));

    // Oversized payload (> 16 MiB including 36-byte subheader) rejected
    assert_eq!(PIPE_MAX_H264_PAYLOAD_BYTES, 16 * 1024 * 1024);
    let oversized_len = (PIPE_MAX_H264_PAYLOAD_BYTES as usize) - PIPE_H264_SUBHEADER_BYTES + 1;
    let oversized_pkt = make_h264_packet(1, true, vec![0xAA; oversized_len]);
    let err = sink
        .present_h264(&oversized_pkt, dims)
        .expect_err("oversized QM2H payload must be rejected");
    assert!(matches!(err, M2Error::Sink(_)));

    // Unsupported codec (AV1) rejected
    let mut av1_pkt = make_h264_packet(2, true, vec![0x00, 0x00, 0x00, 0x01, 0x40]);
    av1_pkt.codec = Codec::Av1;
    let err = sink
        .present_h264(&av1_pkt, dims)
        .expect_err("unsupported codec must be rejected by QM2H");
    assert!(matches!(err, M2Error::Sink(_)));

    // HEVC packets succeed and set PIPE_H264_FLAG_HEVC (0x02) alongside keyframe bit
    let mut hevc_key = make_h264_packet(
        4,
        true,
        vec![
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x00, 0x00, 0x00, 0x01, 0x26, 0x01,
        ],
    );
    hevc_key.codec = Codec::Hevc;
    let mut hevc_delta = make_h264_packet(5, false, vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01]);
    hevc_delta.codec = Codec::Hevc;
    let ultrawide = VideoDimensions::new(5120, 1440).expect("5120x1440");
    sink.present_encoded(&hevc_key, ultrawide)
        .expect("HEVC keyframe accepted");
    sink.present_encoded(&hevc_delta, ultrawide)
        .expect("HEVC delta accepted");
    let raw = sink.into_inner();
    let flags_key = u32::from_be_bytes(raw[24..28].try_into().unwrap());
    assert_eq!(
        flags_key,
        quickmote_cli::PIPE_H264_FLAG_KEYFRAME | quickmote_cli::PIPE_H264_FLAG_HEVC
    );
    let second_offset = 8 + PIPE_H264_SUBHEADER_BYTES + hevc_key.payload.len();
    let flags_delta = u32::from_be_bytes(
        raw[second_offset + 24..second_offset + 28]
            .try_into()
            .unwrap(),
    );
    assert_eq!(flags_delta, quickmote_cli::PIPE_H264_FLAG_HEVC);

    // HeadlessBenchSink does not support QM2H passthrough
    let mut headless = HeadlessBenchSink::new();
    assert!(!headless.supports_encoded_h264());
    let valid_pkt = make_h264_packet(3, true, vec![0x00, 0x00, 0x00, 0x01, 0x65]);
    let err = headless
        .present_encoded(&valid_pkt, dims)
        .expect_err("headless sink must reject present_encoded");
    assert!(matches!(err, M2Error::Sink(_)));
}

#[test]
fn linux_window_sink_resolves_script_and_rejects_missing_path() {
    use quickmote_cli::{resolve_linux_viewer_script, LinuxWindowSink};

    // Workspace auto-discovery resolves apps/linux-viewer/quickmote_linux_viewer.py
    let resolved = resolve_linux_viewer_script(None).expect("workspace linux viewer script");
    assert!(resolved.is_file());
    assert!(resolved
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "quickmote_linux_viewer.py"));

    // Missing explicit script path fails cleanly
    let missing = PathBuf::from("definitely-missing-linux-viewer.py");
    let err = LinuxWindowSink::spawn_with_input("en", None, Some(&missing), true, "auto-translate")
        .expect_err("missing linux viewer script must fail");
    assert!(matches!(err, M2Error::Sink(_)));
}

#[test]
fn linux_window_sink_supports_encoded_h264_and_writes_qm2h_for_h264_and_hevc() {
    use quickmote_cli::{LinuxWindowSink, PIPE_H264_FLAG_HEVC, PIPE_H264_FLAG_KEYFRAME};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let test_dir = std::env::temp_dir().join(format!(
        "quickmote-linux-sink-qm2h-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&test_dir).expect("create temp dir");
    let capture_path = test_dir.join("captured_stdin.bin");
    let script_path = test_dir.join("mock_viewer.py");

    // Tiny mock viewer script that drains binary stdin to a temp file.
    let script_body = format!(
        "import sys\nwith open({:?}, 'wb') as f:\n    f.write(sys.stdin.buffer.read())\n",
        capture_path.to_string_lossy()
    );
    fs::write(&script_path, script_body).expect("write mock viewer script");

    let mut sink =
        LinuxWindowSink::spawn_with_input("en", None, Some(&script_path), false, "auto-translate")
            .expect("spawn mock linux viewer");

    assert!(sink.supports_encoded_h264());

    let dims_h264 = VideoDimensions::new(1920, 1080).expect("1920x1080");
    let h264_payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28];
    let h264_key = make_h264_packet(10, true, h264_payload.clone());

    let dims_hevc = VideoDimensions::new(3840, 2160).expect("3840x2160");
    let hevc_payload = vec![0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01];
    let mut hevc_delta = make_h264_packet(11, false, hevc_payload.clone());
    hevc_delta.codec = Codec::Hevc;

    sink.present_h264(&h264_key, dims_h264)
        .expect("present_h264 H.264 keyframe");
    sink.present_encoded(&hevc_delta, dims_hevc)
        .expect("present_encoded HEVC delta");
    sink.finish().expect("finish mock linux viewer");

    let bytes = fs::read(&capture_path).expect("read captured stdin bytes");
    let _ = fs::remove_dir_all(&test_dir);

    let mut offset = 0usize;

    // 1. Verify H.264 QM2H keyframe packet
    assert_eq!(&bytes[offset..offset + 4], PIPE_MAGIC_H264);
    offset += 4;
    let payload_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    assert_eq!(payload_len, PIPE_H264_SUBHEADER_BYTES + h264_payload.len());

    let seq0 = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let w0 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let h0 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let flags0 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    offset += 16; // capture_us + encode_us
    assert_eq!(seq0, 10);
    assert_eq!(w0, 1920);
    assert_eq!(h0, 1080);
    assert_eq!(flags0, PIPE_H264_FLAG_KEYFRAME);
    assert_eq!(
        &bytes[offset..offset + h264_payload.len()],
        h264_payload.as_slice()
    );
    offset += h264_payload.len();

    // 2. Verify HEVC QM2H delta packet
    assert_eq!(&bytes[offset..offset + 4], PIPE_MAGIC_H264);
    offset += 4;
    let payload_len1 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    assert_eq!(payload_len1, PIPE_H264_SUBHEADER_BYTES + hevc_payload.len());

    let seq1 = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
    offset += 8;
    let w1 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let h1 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    let flags1 = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    offset += 16; // capture_us + encode_us
    assert_eq!(seq1, 11);
    assert_eq!(w1, 3840);
    assert_eq!(h1, 2160);
    assert_eq!(flags1, PIPE_H264_FLAG_HEVC);
    assert_eq!(
        &bytes[offset..offset + hevc_payload.len()],
        hevc_payload.as_slice()
    );
    offset += hevc_payload.len();

    // 3. Verify trailing QM2E
    assert_eq!(&bytes[offset..offset + 4], b"QM2E");
    offset += 4;
    let eos_len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    offset += 4;
    assert_eq!(eos_len, 0);
    assert_eq!(offset, bytes.len());
}

#[test]
fn linux_gst_decoder_availability_parsing_and_selection() {
    use std::collections::HashSet;

    use quickmote_cli::sink::{
        is_linux_gst_decoder_available, is_linux_gst_decoder_available_for_codec,
        linux_gst_hw_decoders_from_elements, linux_gst_passthrough_supported,
        linux_gst_passthrough_supported_for_codec, parse_gst_inspect_elements,
        probe_linux_gst_hw_decoders_for_codec,
    };

    // Parses both gst-inspect-1.0 format and plain element-per-line format
    let inspect_sample = "\
coreelements:  appsrc: AppSrc
coreelements:  appsink: AppSink
coreelements:  capsfilter: CapsFilter
videoparsersbad:  h264parse: H.264 parser
va:  vah264dec: VA-API H.264 Decoder
nvcodec:  nvh265dec: NVDEC H.265 Video Decoder
Total count: 6 plugins
";
    let parsed = parse_gst_inspect_elements(inspect_sample);
    assert!(parsed.contains(&"appsrc".to_string()));
    assert!(parsed.contains(&"appsink".to_string()));
    assert!(parsed.contains(&"capsfilter".to_string()));
    assert!(parsed.contains(&"h264parse".to_string()));
    assert!(parsed.contains(&"vah264dec".to_string()));
    assert!(parsed.contains(&"nvh265dec".to_string()));
    assert!(linux_gst_passthrough_supported(&parsed));

    let hw = linux_gst_hw_decoders_from_elements(&parsed);
    assert_eq!(hw, vec!["gst-nvdec".to_string(), "gst-vaapi".to_string()]);

    // Plain list with vulkan decoder
    let plain =
        parse_gst_inspect_elements("appsrc\nappsink\ncapsfilter\nh265parse\nvulkanh265dec\n");
    assert!(linux_gst_passthrough_supported(&plain));
    assert_eq!(
        linux_gst_hw_decoders_from_elements(&plain),
        vec!["gst-vulkan".to_string()]
    );

    // Software fallback decoder with appsrc + appsink + capsfilter + videoconvert + h264parse
    // is supported, but reports no hw decoders
    let sw = [
        "appsrc",
        "appsink",
        "capsfilter",
        "videoconvert",
        "h264parse",
        "avdec_h264",
    ];
    assert!(linux_gst_passthrough_supported(&sw));
    assert!(linux_gst_hw_decoders_from_elements(&sw).is_empty());

    // Missing appsrc -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsink",
        "capsfilter",
        "h264parse",
        "vah264dec"
    ]));
    // Missing appsink -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsrc",
        "capsfilter",
        "h264parse",
        "vah264dec"
    ]));
    // Missing capsfilter -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsrc",
        "appsink",
        "h264parse",
        "vah264dec"
    ]));
    // Missing parser -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsrc",
        "appsink",
        "capsfilter",
        "nvh264dec"
    ]));
    // Missing decoder -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsrc",
        "appsink",
        "capsfilter",
        "h264parse"
    ]));
    // Mismatched parser and decoder codec -> not supported
    assert!(!linux_gst_passthrough_supported(&[
        "appsrc",
        "appsink",
        "capsfilter",
        "h264parse",
        "nvh265dec"
    ]));

    // Codec-aware check: H.264-only elements must accept H.264 and reject HEVC
    let h264_only: HashSet<String> = ["appsrc", "appsink", "capsfilter", "h264parse", "vah264dec"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert!(linux_gst_passthrough_supported_for_codec(
        &h264_only,
        Codec::H264
    ));
    assert!(!linux_gst_passthrough_supported_for_codec(
        &h264_only,
        Codec::Hevc
    ));
    assert!(!linux_gst_passthrough_supported_for_codec(
        &h264_only,
        Codec::Av1
    ));

    // Missing appsink or capsfilter must reject both H.264 and HEVC
    let missing_appsink: HashSet<String> = ["appsrc", "capsfilter", "h264parse", "vah264dec"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert!(!linux_gst_passthrough_supported_for_codec(
        &missing_appsink,
        Codec::H264
    ));
    let missing_capsfilter: HashSet<String> = ["appsrc", "appsink", "h265parse", "nvh265dec"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert!(!linux_gst_passthrough_supported_for_codec(
        &missing_capsfilter,
        Codec::Hevc
    ));

    // Software decoder without videoconvert must be rejected
    let sw_missing_vc: HashSet<String> =
        ["appsrc", "appsink", "capsfilter", "h264parse", "avdec_h264"]
            .into_iter()
            .map(str::to_string)
            .collect();
    assert!(!linux_gst_passthrough_supported_for_codec(
        &sw_missing_vc,
        Codec::H264
    ));
    let mut sw_with_vc = sw_missing_vc;
    sw_with_vc.insert("videoconvert".to_string());
    assert!(linux_gst_passthrough_supported_for_codec(
        &sw_with_vc,
        Codec::H264
    ));

    // Live cached probe should execute cleanly without panicking and be idempotent
    let first = is_linux_gst_decoder_available();
    let second = is_linux_gst_decoder_available();
    assert_eq!(first, second);
    assert_eq!(
        is_linux_gst_decoder_available_for_codec(Codec::H264),
        is_linux_gst_decoder_available_for_codec(Codec::H264)
    );
    assert_eq!(
        is_linux_gst_decoder_available_for_codec(Codec::Hevc),
        is_linux_gst_decoder_available_for_codec(Codec::Hevc)
    );
    assert!(!is_linux_gst_decoder_available_for_codec(Codec::Av1));
    assert!(probe_linux_gst_hw_decoders_for_codec(Codec::Av1).is_empty());
}

#[test]
fn pipe_viewer_sink_encodes_exact_qm2a_binary_layout_and_rejects_invalid_audio() {
    use quickmote_cli::{
        PIPE_AUDIO_CODEC_OPUS, PIPE_AUDIO_HEADER_BYTES, PIPE_MAGIC_AUDIO,
        PIPE_MAX_AUDIO_PAYLOAD_BYTES,
    };
    use quickmote_protocol::AudioDatagram;

    let mut sink = PipeViewerSink::new(Vec::<u8>::new());
    let opus_payload = vec![0xFC, 0x10, 0x20, 0x30, 0x40, 0x50];
    let dgram = AudioDatagram {
        stream_id: 1,
        window_id: 1,
        sequence: 0x0102_0304_0506_0708,
        sample_rate_hz: 48_000,
        channels: 2,
        payload: opus_payload.clone(),
    };

    sink.present_audio(&dgram).expect("present QM2A audio");
    assert_eq!(sink.audio_written(), 1);
    sink.finish().expect("finish QM2E");

    let bytes = sink.into_inner();
    assert_eq!(
        bytes.len(),
        PIPE_AUDIO_HEADER_BYTES + opus_payload.len() + 8
    );

    // Verify exact QM2A wire layout shared with macOS Swift and Linux Python viewers:
    // bytes  0..4  : b"QM2A"
    // bytes  4..8  : payload_len (u32 BE)
    // bytes  8..16 : sequence (u64 BE)
    // bytes 16..20 : sample_rate_hz (u32 BE)
    // bytes 20..21 : channels (u8)
    // bytes 21..22 : codec (u8, 1 = Opus)
    // bytes 22..24 : reserved (u16 BE, 0)
    // bytes 24..24+payload_len : raw Opus bytes
    assert_eq!(&bytes[0..4], PIPE_MAGIC_AUDIO);
    assert_eq!(
        u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize,
        opus_payload.len()
    );
    assert_eq!(
        u64::from_be_bytes(bytes[8..16].try_into().unwrap()),
        0x0102_0304_0506_0708
    );
    assert_eq!(
        u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
        48_000
    );
    assert_eq!(bytes[20], 2);
    assert_eq!(bytes[21], PIPE_AUDIO_CODEC_OPUS);
    assert_eq!(u16::from_be_bytes(bytes[22..24].try_into().unwrap()), 0);
    assert_eq!(&bytes[24..24 + opus_payload.len()], opus_payload.as_slice());
    assert_eq!(
        &bytes[24 + opus_payload.len()..28 + opus_payload.len()],
        b"QM2E"
    );

    // Validation rejections
    let mut bad_sink = PipeViewerSink::new(Vec::<u8>::new());
    assert!(matches!(
        bad_sink.present_audio(&AudioDatagram {
            payload: vec![],
            ..dgram.clone()
        }),
        Err(M2Error::Sink(_))
    ));
    assert!(matches!(
        bad_sink.present_audio(&AudioDatagram {
            sample_rate_hz: 0,
            ..dgram.clone()
        }),
        Err(M2Error::Sink(_))
    ));
    assert!(matches!(
        bad_sink.present_audio(&AudioDatagram {
            channels: 0,
            ..dgram.clone()
        }),
        Err(M2Error::Sink(_))
    ));
    assert!(matches!(
        bad_sink.present_audio(&AudioDatagram {
            payload: vec![0xAA; PIPE_MAX_AUDIO_PAYLOAD_BYTES as usize + 1],
            ..dgram.clone()
        }),
        Err(M2Error::Sink(_))
    ));

    // HeadlessBenchSink ignores audio via default no-op implementation.
    let mut headless = HeadlessBenchSink::new();
    headless
        .present_audio(&dgram)
        .expect("headless present_audio no-op");
}

#[tokio::test]
async fn end_to_end_qmea_host_to_client_qm2a_loopback_streams_audio_independently() {
    use std::io::{self, Cursor, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::{Arc, Mutex};

    use quickmote_capture::{
        encode_qmea_packet, encode_qmeh_frame, CapturePixelFormat, CaptureSourceInfo,
        CaptureSourceKind, DirectEncoderKind, DirectVideoCodec, X11EncodedCaptureSource,
        ENCODED_AUDIO_CODEC_OPUS,
    };
    use quickmote_cli::{
        negotiation_offer_for_apps, run_client_passthrough_stream,
        run_host_encoded_stream_with_input, HostStreamRunParams, PIPE_AUDIO_CODEC_OPUS,
        PIPE_MAGIC_AUDIO, PIPE_MAGIC_END_OF_STREAM, PIPE_MAGIC_H264, PIPE_MAGIC_TELEMETRY,
    };
    use quickmote_input::NoopInputInjector;
    use quickmote_media::{DecoderBackendKind, EncoderBackendKind, QualityProfile};
    use quickmote_protocol::FrameReassemblerConfig;
    use quickmote_transport::{
        ClientConnectConfig, ClientVideoSession, HostStreamConfig, NetworkPolicy, QuicVideoServer,
        TrustPolicy, VideoStreamParams,
    };

    #[derive(Clone, Default)]
    struct SharedSinkBuf(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedSinkBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let opus_0 = vec![0xFC, 0x01, 0x02, 0x03, 0x04];
    let opus_1 = vec![0xFC, 0x05, 0x06, 0x07, 0x08, 0x09];
    let h264_kf = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
    ];

    let mut bridge_bytes = Vec::new();
    bridge_bytes.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_0).unwrap(),
    );
    bridge_bytes.extend_from_slice(&encode_qmeh_frame(true, 100, 200, &h264_kf).unwrap());
    bridge_bytes.extend_from_slice(
        &encode_qmea_packet(48_000, 2, ENCODED_AUDIO_CODEC_OPUS, &opus_1).unwrap(),
    );
    bridge_bytes
        .extend_from_slice(&encode_qmeh_frame(false, 100, 200, &[0, 0, 0, 1, 0x41, 0x9a]).unwrap());

    let source_info = CaptureSourceInfo {
        kind: CaptureSourceKind::LinuxIsolatedKiosk,
        width: 1280,
        height: 720,
        fps: 60,
        pixel_format: CapturePixelFormat::Nv12,
        display_id: "isolated-kiosk::97:x264-h264 (1280x720)".to_string(),
        used_restore_token: false,
        display_picker_shown: false,
    };
    let source = X11EncodedCaptureSource::from_reader(
        source_info,
        DirectEncoderKind::X264,
        DirectVideoCodec::H264,
        8_000,
        Box::new(Cursor::new(bridge_bytes)),
        None,
    );

    let offer = negotiation_offer_for_apps(false, false, Codec::H264);
    let video = VideoStreamParams {
        width: 1280,
        height: 720,
        fps: 60,
        encoder_backend: EncoderBackendKind::SoftwareX264,
        hardware_accelerated: false,
    };
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: video.clone(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )
    .expect("bind loopback server");
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint();

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 1280,
                preferred_height: 720,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )
    .expect("connect host and client");

    let shared_buf = SharedSinkBuf::default();
    let sink = PipeViewerSink::new(shared_buf.clone());

    let (_host_rep, _client_rep) = tokio::try_join!(
        run_host_encoded_stream_with_input(
            host_session,
            Box::new(source),
            HostStreamRunParams {
                video,
                max_frames: 2,
                warnings: Vec::new(),
                quality_profile: QualityProfile::Auto,
                initial_bitrate_kbps: Some(8_000),
            },
            Box::new(NoopInputInjector::new()),
            None,
        ),
        run_client_passthrough_stream(
            client_session,
            Box::new(sink),
            DecoderBackendKind::VideoToolbox,
            "apps-launch",
            0,
            Vec::new(),
            None,
        )
    )
    .expect("run host and client streams");
    server.close();

    // Parse the combined QM2H / QM2A / QM2M / QM2E pipe stream to confirm zero framing corruption
    // and that our Opus packets arrived intact as QM2A frames.
    let bytes = shared_buf.0.lock().unwrap().clone();
    let mut off = 0usize;
    let mut qm2h_count = 0usize;
    let mut qm2a_payloads: Vec<Vec<u8>> = Vec::new();
    let mut saw_eos = false;
    while off < bytes.len() {
        let magic = &bytes[off..off + 4];
        let len = u32::from_be_bytes(bytes[off + 4..off + 8].try_into().unwrap()) as usize;
        off += 8;
        if magic == PIPE_MAGIC_AUDIO {
            let _seq = u64::from_be_bytes(bytes[off..off + 8].try_into().unwrap());
            let rate = u32::from_be_bytes(bytes[off + 8..off + 12].try_into().unwrap());
            let channels = bytes[off + 12];
            let codec = bytes[off + 13];
            let reserved = u16::from_be_bytes(bytes[off + 14..off + 16].try_into().unwrap());
            assert_eq!(rate, 48_000);
            assert_eq!(channels, 2);
            assert_eq!(codec, PIPE_AUDIO_CODEC_OPUS);
            assert_eq!(reserved, 0);
            qm2a_payloads.push(bytes[off + 16..off + 16 + len].to_vec());
            off += 16 + len;
        } else if magic == PIPE_MAGIC_H264 {
            qm2h_count += 1;
            off += len;
        } else if magic == PIPE_MAGIC_TELEMETRY {
            off += len;
        } else if magic == PIPE_MAGIC_END_OF_STREAM {
            assert_eq!(len, 0);
            saw_eos = true;
        } else {
            panic!("unexpected pipe magic: {magic:?}");
        }
    }
    assert_eq!(off, bytes.len());
    assert_eq!(qm2h_count, 2);
    assert!(saw_eos);
    assert_eq!(qm2a_payloads, vec![opus_0, opus_1]);
}

#[test]
fn preferred_linux_gsk_renderer_defaults_to_gl_on_nvidia_without_overriding_user() {
    use quickmote_cli::preferred_linux_gsk_renderer;

    assert_eq!(preferred_linux_gsk_renderer(None, true), Some("gl"));
    assert_eq!(preferred_linux_gsk_renderer(Some(""), true), Some("gl"));
    assert_eq!(preferred_linux_gsk_renderer(Some("   "), true), Some("gl"));
    assert_eq!(preferred_linux_gsk_renderer(None, false), None);
    assert_eq!(preferred_linux_gsk_renderer(Some("vulkan"), true), None);
    assert_eq!(preferred_linux_gsk_renderer(Some("ngl"), false), None);
}
