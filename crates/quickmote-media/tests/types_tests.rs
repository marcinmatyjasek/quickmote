use quickmote_media::{
    Codec, EncodedPacket, EncoderBackendKind, EncoderConfig, FrameTimestamps, MediaError,
    PixelFormat, RawFrame, VideoDimensions,
};

#[test]
fn pixel_format_bytes_per_frame_and_ffmpeg_names() {
    // 1920x1080 BGRA8: 1920 * 1080 * 4 = 8_294_400 bytes
    assert_eq!(
        PixelFormat::Bgra8.bytes_per_frame(1920, 1080),
        Some(8_294_400)
    );
    assert_eq!(PixelFormat::Bgra8.ffmpeg_pix_fmt(), "bgra");

    // 1920x1080 RGB24: 1920 * 1080 * 3 = 6_220_800 bytes
    assert_eq!(
        PixelFormat::Rgb24.bytes_per_frame(1920, 1080),
        Some(6_220_800)
    );
    assert_eq!(PixelFormat::Rgb24.ffmpeg_pix_fmt(), "rgb24");

    // 1920x1080 NV12: 1920 * 1080 * 3 / 2 = 3_110_400 bytes
    assert_eq!(
        PixelFormat::Nv12.bytes_per_frame(1920, 1080),
        Some(3_110_400)
    );
    assert_eq!(PixelFormat::Nv12.ffmpeg_pix_fmt(), "nv12");

    // NV12 requires even width and height
    assert_eq!(PixelFormat::Nv12.bytes_per_frame(1921, 1080), None);
    assert_eq!(PixelFormat::Nv12.bytes_per_frame(1920, 1081), None);

    // Overflow must return None rather than wrap
    assert_eq!(PixelFormat::Bgra8.bytes_per_frame(u32::MAX, u32::MAX), None);
    assert_eq!(PixelFormat::Rgb24.bytes_per_frame(u32::MAX, u32::MAX), None);
    assert_eq!(
        PixelFormat::Nv12.bytes_per_frame(u32::MAX - 1, u32::MAX - 1),
        None
    );
}

#[test]
fn video_dimensions_validation_rejects_zero_and_overflow() {
    let dims = VideoDimensions::new(1280, 720).expect("valid 720p dimensions");
    assert_eq!(dims.width, 1280);
    assert_eq!(dims.height, 720);

    assert!(matches!(
        VideoDimensions::new(0, 720),
        Err(MediaError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        VideoDimensions::new(1280, 0),
        Err(MediaError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        VideoDimensions::new(u32::MAX, u32::MAX),
        Err(MediaError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        VideoDimensions::new(u32::MAX, 2),
        Err(MediaError::InvalidDimensions { .. })
    ));
}

#[test]
fn frame_timestamps_capture_duration_uses_saturating_sub() {
    let normal = FrameTimestamps {
        capture_start_us: 10_000,
        capture_done_us: 14_250,
    };
    assert_eq!(normal.capture_duration_us(), 4_250);

    let skewed = FrameTimestamps {
        capture_start_us: 20_000,
        capture_done_us: 19_500,
    };
    assert_eq!(skewed.capture_duration_us(), 0);
}

#[test]
fn raw_frame_validates_payload_length_and_format_compatibility() {
    let dims = VideoDimensions::new(4, 2).expect("valid dimensions");
    let ts = FrameTimestamps {
        capture_start_us: 100,
        capture_done_us: 200,
    };

    // 4x2 BGRA8 = 32 bytes
    let ok = RawFrame::new(7, dims, PixelFormat::Bgra8, ts, vec![0u8; 32])
        .expect("exact BGRA8 buffer should succeed");
    assert_eq!(ok.sequence, 7);
    assert_eq!(ok.data.len(), 32);

    // Wrong buffer size rejected
    assert_eq!(
        RawFrame::new(8, dims, PixelFormat::Bgra8, ts, vec![0u8; 31]),
        Err(MediaError::FrameSizeMismatch {
            expected: 32,
            actual: 31,
        })
    );

    // Odd dimensions with NV12 rejected
    let odd_dims = VideoDimensions::new(3, 2).expect("valid non-zero dimensions");
    assert!(matches!(
        RawFrame::new(9, odd_dims, PixelFormat::Nv12, ts, vec![0u8; 9]),
        Err(MediaError::InvalidDimensions { .. })
    ));
}

#[test]
fn codec_and_backend_kind_metadata() {
    assert_eq!(Codec::H264.as_str(), "h264");
    assert_eq!(Codec::Hevc.as_str(), "hevc");
    assert_eq!(Codec::Av1.as_str(), "av1");

    assert_eq!(EncoderBackendKind::VaApi.as_str(), "vaapi");
    assert!(EncoderBackendKind::VaApi.is_hardware());
    assert_eq!(
        EncoderBackendKind::VaApi.ffmpeg_encoder_name(),
        Some("h264_vaapi")
    );

    assert_eq!(EncoderBackendKind::Nvenc.as_str(), "nvenc");
    assert!(EncoderBackendKind::Nvenc.is_hardware());
    assert_eq!(
        EncoderBackendKind::Nvenc.ffmpeg_encoder_name(),
        Some("h264_nvenc")
    );

    assert_eq!(EncoderBackendKind::VideoToolbox.as_str(), "videotoolbox");
    assert!(EncoderBackendKind::VideoToolbox.is_hardware());
    assert_eq!(
        EncoderBackendKind::VideoToolbox.ffmpeg_encoder_name(),
        Some("h264_videotoolbox")
    );

    assert_eq!(EncoderBackendKind::SoftwareX264.as_str(), "software-x264");
    assert!(!EncoderBackendKind::SoftwareX264.is_hardware());
    assert_eq!(
        EncoderBackendKind::SoftwareX264.ffmpeg_encoder_name(),
        Some("libx264")
    );

    assert_eq!(EncoderBackendKind::Fake.as_str(), "fake");
    assert!(!EncoderBackendKind::Fake.is_hardware());
    assert_eq!(EncoderBackendKind::Fake.ffmpeg_encoder_name(), None);
}

#[test]
fn encoder_config_validation() {
    let valid = EncoderConfig {
        dimensions: VideoDimensions::new(640, 360).expect("valid"),
        fps: 60,
        bitrate_kbps: 4_000,
        keyframe_interval: 60,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };
    assert_eq!(valid.validate(), Ok(()));

    let zero_fps = EncoderConfig {
        fps: 0,
        ..valid.clone()
    };
    assert!(matches!(
        zero_fps.validate(),
        Err(MediaError::InvalidConfig { .. })
    ));

    let zero_bitrate = EncoderConfig {
        bitrate_kbps: 0,
        ..valid.clone()
    };
    assert!(matches!(
        zero_bitrate.validate(),
        Err(MediaError::InvalidConfig { .. })
    ));

    let zero_gop = EncoderConfig {
        keyframe_interval: 0,
        ..valid.clone()
    };
    assert!(matches!(
        zero_gop.validate(),
        Err(MediaError::InvalidConfig { .. })
    ));

    let odd_nv12 = EncoderConfig {
        dimensions: VideoDimensions::new(641, 360).expect("valid"),
        input_format: PixelFormat::Nv12,
        ..valid.clone()
    };
    assert!(matches!(
        odd_nv12.validate(),
        Err(MediaError::InvalidDimensions { .. })
    ));

    let blank_vaapi = EncoderConfig {
        vaapi_device: Some("   ".to_string()),
        ..valid
    };
    assert!(matches!(
        blank_vaapi.validate(),
        Err(MediaError::InvalidConfig { .. })
    ));
}

#[test]
fn encoded_packet_duration_calculations() {
    let packet = EncodedPacket {
        sequence: 3,
        codec: Codec::H264,
        backend: EncoderBackendKind::VideoToolbox,
        is_keyframe: true,
        capture_start_us: 1_000,
        capture_done_us: 3_500,
        encode_start_us: 3_600,
        encode_done_us: 8_100,
        payload: vec![0x00, 0x00, 0x00, 0x01, 0x65],
    };

    assert_eq!(packet.capture_duration_us(), 2_500);
    assert_eq!(packet.encode_duration_us(), 4_500);
    assert_eq!(packet.total_duration_us(), 7_100);
}
