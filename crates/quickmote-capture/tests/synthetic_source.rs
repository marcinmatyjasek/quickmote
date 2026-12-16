use std::time::Instant;

use quickmote_capture::{
    CaptureError, CapturePixelFormat, CaptureSourceKind, FrameSource, SyntheticFrameSource,
    SyntheticSourceConfig,
};

#[test]
fn synthetic_config_rejects_invalid_dimensions_and_zero_fps() {
    let cases = [
        SyntheticSourceConfig {
            width: 0,
            height: 16,
            fps: 30,
            pixel_format: CapturePixelFormat::Bgra8,
            max_frames: Some(1),
            pace_realtime: false,
        },
        SyntheticSourceConfig {
            width: 16,
            height: 0,
            fps: 30,
            pixel_format: CapturePixelFormat::Rgb24,
            max_frames: Some(1),
            pace_realtime: false,
        },
        SyntheticSourceConfig {
            width: 16,
            height: 16,
            fps: 0,
            pixel_format: CapturePixelFormat::Bgra8,
            max_frames: Some(1),
            pace_realtime: false,
        },
        SyntheticSourceConfig {
            width: 15,
            height: 16,
            fps: 30,
            pixel_format: CapturePixelFormat::Nv12,
            max_frames: Some(1),
            pace_realtime: false,
        },
    ];

    for cfg in cases {
        let err = SyntheticFrameSource::new(cfg).expect_err("invalid config should fail");
        assert!(matches!(err, CaptureError::InvalidConfig(_)));
    }
}

#[test]
fn synthetic_source_generates_deterministic_moving_pattern_and_corner_markers() {
    for format in [
        CapturePixelFormat::Bgra8,
        CapturePixelFormat::Rgb24,
        CapturePixelFormat::Nv12,
    ] {
        let cfg = SyntheticSourceConfig {
            width: 32,
            height: 16,
            fps: 60,
            pixel_format: format,
            max_frames: Some(3),
            pace_realtime: false,
        };
        let expected_len = format
            .bytes_per_frame(32, 16)
            .expect("valid test dimensions");

        let mut src_a = SyntheticFrameSource::new(cfg.clone()).expect("valid config");
        let mut src_b = SyntheticFrameSource::new(cfg).expect("valid config");

        let info = src_a.source_info();
        assert_eq!(info.kind, CaptureSourceKind::Synthetic);
        assert_eq!(info.width, 32);
        assert_eq!(info.height, 16);
        assert_eq!(info.fps, 60);
        assert_eq!(info.pixel_format, format);
        assert!(!info.used_restore_token);
        assert!(!info.display_picker_shown);

        let f0_a = src_a.next_frame().expect("frame 0");
        let f0_b = src_b.next_frame().expect("frame 0 repeat");
        let f1_a = src_a.next_frame().expect("frame 1");
        let f2_a = src_a.next_frame().expect("frame 2");

        assert_eq!(f0_a.sequence, 0);
        assert_eq!(f1_a.sequence, 1);
        assert_eq!(f2_a.sequence, 2);
        assert_eq!(f0_a.data.len(), expected_len);
        assert_eq!(f1_a.data.len(), expected_len);
        assert!(f0_a.capture_done_us >= f0_a.capture_start_us);

        // Byte-for-byte deterministic across independent sources.
        assert_eq!(f0_a.data, f0_b.data);

        // Consecutive frames must differ in the top-left corner marker AND overall frame body.
        assert_ne!(f0_a.data[0], f1_a.data[0]);
        assert_eq!(f0_a.data[0], f2_a.data[0]);
        assert_ne!(f0_a.data, f1_a.data);
        assert_ne!(f1_a.data, f2_a.data);

        // Max frames limit returns EndOfStream.
        assert_eq!(src_a.next_frame(), Err(CaptureError::EndOfStream));
    }
}

#[test]
fn synthetic_source_stop_ends_stream_immediately() {
    let mut src = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 16,
        height: 16,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: None,
        pace_realtime: false,
    })
    .expect("valid config");

    assert!(src.next_frame().is_ok());
    src.stop();
    assert_eq!(src.next_frame(), Err(CaptureError::EndOfStream));
}

#[test]
fn synthetic_source_paces_frames_when_realtime_enabled() {
    let mut src = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 8,
        height: 8,
        fps: 50, // 20 ms per frame -> 3 frames span 2 intervals (~40 ms)
        pixel_format: CapturePixelFormat::Rgb24,
        max_frames: Some(3),
        pace_realtime: true,
    })
    .expect("valid config");

    let start = Instant::now();
    for expected_seq in 0..3 {
        let frame = src.next_frame().expect("paced frame");
        assert_eq!(frame.sequence, expected_seq);
    }
    let elapsed_ms = start.elapsed().as_millis();
    assert!(
        elapsed_ms >= 30,
        "expected >= 30ms for 3 frames at 50 fps, got {elapsed_ms}ms"
    );
    assert_eq!(src.next_frame(), Err(CaptureError::EndOfStream));
}
