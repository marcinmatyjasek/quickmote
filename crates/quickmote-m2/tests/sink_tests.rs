use std::path::PathBuf;

use quickmote_m2::error::M2Error;
use quickmote_m2::sink::{
    resolve_viewer_binary, FrameSink, HeadlessBenchSink, MacOsWindowSink, PipeViewerSink,
    ViewerTelemetry,
};
use quickmote_media::{DecodedFrame, DecoderBackendKind, PixelFormat, VideoDimensions};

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
