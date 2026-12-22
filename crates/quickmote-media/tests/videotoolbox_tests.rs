use quickmote_media::videotoolbox::compute_vt_data_rate_limits;
use quickmote_media::{
    annexb_to_avcc, avcc_to_annexb, is_native_videotoolbox_available, parse_annex_b_nals,
    AvccAccessUnit, MediaError, NalUnitType,
};

#[test]
fn compute_vt_data_rate_limits_caps_bursts_at_125_percent_over_half_second() {
    let (bytes_8m, window_8m) = compute_vt_data_rate_limits(8_000);
    assert_eq!(bytes_8m, 625_000);
    assert!((window_8m - 0.5).abs() < f64::EPSILON);

    let (bytes_2m, window_2m) = compute_vt_data_rate_limits(2_000);
    assert_eq!(bytes_2m, 156_250);
    assert!((window_2m - 0.5).abs() < f64::EPSILON);

    let (bytes_20m, window_20m) = compute_vt_data_rate_limits(20_000);
    assert_eq!(bytes_20m, 1_562_500);
    assert!((window_20m - 0.5).abs() < f64::EPSILON);

    // Zero and tiny bitrates clamp to a sane positive byte floor over 0.5 s
    let (bytes_zero, window_zero) = compute_vt_data_rate_limits(0);
    assert!(bytes_zero >= 1_024);
    assert!((window_zero - 0.5).abs() < f64::EPSILON);

    let (bytes_one, _) = compute_vt_data_rate_limits(1);
    assert!(bytes_one >= 1_024);

    // Extreme u32::MAX must not overflow i64
    let (bytes_max, window_max) = compute_vt_data_rate_limits(u32::MAX);
    assert!(bytes_max > 0);
    assert!((window_max - 0.5).abs() < f64::EPSILON);
}

#[test]
fn native_videotoolbox_availability_matches_target_os() {
    assert_eq!(
        is_native_videotoolbox_available(),
        cfg!(target_os = "macos")
    );
}

#[test]
fn annexb_to_avcc_extracts_sps_pps_and_prefixes_idr_and_sei() {
    let sps = [0x67, 0x42, 0xC0, 0x1F, 0xDA];
    let pps = [0x68, 0xCE, 0x3C, 0x80];
    let aud = [0x09, 0x10];
    let filler = [0x0C, 0xFF, 0xFF];
    let sei = [0x06, 0x05, 0x01, 0xAA];
    let idr = [0x65, 0x88, 0x84, 0x21, 0x43, 0x65];

    let mut annex_b = Vec::new();
    // Mix 4-byte and 3-byte Annex-B start codes
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&aud);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&sps);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&pps);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&filler);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&sei);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&idr);

    let au: AvccAccessUnit = annexb_to_avcc(&annex_b).expect("valid Annex-B keyframe");
    assert_eq!(au.sps.as_deref(), Some(&sps[..]));
    assert_eq!(au.pps.as_deref(), Some(&pps[..]));
    assert!(au.is_keyframe);

    let mut expected_avcc = Vec::new();
    expected_avcc.extend_from_slice(&(sei.len() as u32).to_be_bytes());
    expected_avcc.extend_from_slice(&sei);
    expected_avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
    expected_avcc.extend_from_slice(&idr);
    assert_eq!(au.avcc_data, expected_avcc);
}

#[test]
fn annexb_to_avcc_handles_non_idr_p_frame() {
    let p_slice = [0x41, 0x9A, 0x24, 0x00, 0x11];
    let mut annex_b = vec![0x00, 0x00, 0x01];
    annex_b.extend_from_slice(&p_slice);

    let au = annexb_to_avcc(&annex_b).expect("valid non-IDR Annex-B frame");
    assert_eq!(au.sps, None);
    assert_eq!(au.pps, None);
    assert!(!au.is_keyframe);

    let mut expected = Vec::new();
    expected.extend_from_slice(&(p_slice.len() as u32).to_be_bytes());
    expected.extend_from_slice(&p_slice);
    assert_eq!(au.avcc_data, expected);
}

#[test]
fn annexb_to_avcc_rejects_empty_or_non_annexb_input() {
    assert!(matches!(
        annexb_to_avcc(&[]),
        Err(MediaError::InvalidConfig { .. })
    ));
    assert!(matches!(
        annexb_to_avcc(&[0x12, 0x34, 0x56, 0x78]),
        Err(MediaError::InvalidConfig { .. })
    ));
}

#[test]
fn avcc_to_annexb_round_trips_with_and_without_param_sets() {
    let sps = [0x67, 0x64, 0x00, 0x1F];
    let pps = [0x68, 0xEB, 0xE3, 0xCB];
    let idr = [0x65, 0x88, 0x80, 0x40, 0x20];
    let p_slice = [0x41, 0x9A, 0x01, 0x02];

    let mut avcc = Vec::new();
    avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
    avcc.extend_from_slice(&idr);

    let with_params =
        avcc_to_annexb(&avcc, Some(&sps), Some(&pps), true).expect("keyframe annex-b");
    let nals = parse_annex_b_nals(&with_params);
    assert_eq!(nals.len(), 3);
    assert_eq!(nals[0].nal_type, NalUnitType::Sps);
    assert_eq!(nals[0].payload, &sps);
    assert_eq!(nals[1].nal_type, NalUnitType::Pps);
    assert_eq!(nals[1].payload, &pps);
    assert_eq!(nals[2].nal_type, NalUnitType::IdrSlice);
    assert_eq!(nals[2].payload, &idr);

    // Round-trip back to AVCC
    let round_tripped = annexb_to_avcc(&with_params).expect("round-trip to avcc");
    assert_eq!(round_tripped.sps.as_deref(), Some(&sps[..]));
    assert_eq!(round_tripped.pps.as_deref(), Some(&pps[..]));
    assert!(round_tripped.is_keyframe);
    assert_eq!(round_tripped.avcc_data, avcc);

    // Non-keyframe without parameter sets
    let mut avcc_p = Vec::new();
    avcc_p.extend_from_slice(&(p_slice.len() as u32).to_be_bytes());
    avcc_p.extend_from_slice(&p_slice);
    let without_params =
        avcc_to_annexb(&avcc_p, Some(&sps), Some(&pps), false).expect("p-frame annex-b");
    let p_nals = parse_annex_b_nals(&without_params);
    assert_eq!(p_nals.len(), 1);
    assert_eq!(p_nals[0].nal_type, NalUnitType::NonIdrSlice);
    assert_eq!(p_nals[0].payload, &p_slice);
}

#[test]
fn avcc_to_annexb_rejects_truncated_lengths_and_payloads() {
    // Truncated 4-byte length header
    assert!(matches!(
        avcc_to_annexb(&[0x00, 0x00, 0x01], None, None, false),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Zero-length NAL unit
    assert!(matches!(
        avcc_to_annexb(&[0x00, 0x00, 0x00, 0x00], None, None, false),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Declared length exceeds remaining bytes
    assert!(matches!(
        avcc_to_annexb(&[0x00, 0x00, 0x00, 0x05, 0x65, 0x88], None, None, false),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Huge u32::MAX length must not overflow
    assert!(matches!(
        avcc_to_annexb(&[0xFF, 0xFF, 0xFF, 0xFF, 0x65], None, None, false),
        Err(MediaError::InvalidConfig { .. })
    ));
}

#[cfg(target_os = "macos")]
mod macos_encoder_tests {
    use quickmote_media::{
        contains_keyframe, contains_parameter_sets, Codec, EncoderBackendKind, EncoderConfig,
        FrameTimestamps, MediaError, NativeVideoToolboxEncoder, PixelFormat, RawFrame,
        VideoDimensions, VideoEncoder,
    };

    fn assert_send<T: Send>() {}

    fn make_bgra_frame(sequence: u64, width: u32, height: u32, r: u8, g: u8, b: u8) -> RawFrame {
        let dims = VideoDimensions::new(width, height).expect("valid dimensions");
        let pixel_count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            data.extend_from_slice(&[b, g, r, 0xFF]);
        }
        RawFrame::new(
            sequence,
            dims,
            PixelFormat::Bgra8,
            FrameTimestamps {
                capture_start_us: sequence * 16_667,
                capture_done_us: sequence * 16_667 + 500,
            },
            data,
        )
        .expect("valid bgra frame")
    }

    fn make_nv12_frame(sequence: u64, width: u32, height: u32, y: u8, u: u8, v: u8) -> RawFrame {
        let dims = VideoDimensions::new(width, height).expect("valid dimensions");
        let y_len = (width as usize) * (height as usize);
        let uv_len = y_len / 2;
        let mut data = Vec::with_capacity(y_len + uv_len);
        data.resize(y_len, y);
        for _ in 0..(uv_len / 2) {
            data.push(u);
            data.push(v);
        }
        RawFrame::new(
            sequence,
            dims,
            PixelFormat::Nv12,
            FrameTimestamps {
                capture_start_us: sequence * 16_667,
                capture_done_us: sequence * 16_667 + 400,
            },
            data,
        )
        .expect("valid nv12 frame")
    }

    fn make_rgb24_frame(sequence: u64, width: u32, height: u32, r: u8, g: u8, b: u8) -> RawFrame {
        let dims = VideoDimensions::new(width, height).expect("valid dimensions");
        let pixel_count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(pixel_count * 3);
        for _ in 0..pixel_count {
            data.extend_from_slice(&[r, g, b]);
        }
        RawFrame::new(
            sequence,
            dims,
            PixelFormat::Rgb24,
            FrameTimestamps {
                capture_start_us: sequence * 16_667,
                capture_done_us: sequence * 16_667 + 450,
            },
            data,
        )
        .expect("valid rgb24 frame")
    }

    fn encoder_config(width: u32, height: u32, input_format: PixelFormat) -> EncoderConfig {
        EncoderConfig {
            dimensions: VideoDimensions::new(width, height).expect("valid dimensions"),
            fps: 60,
            bitrate_kbps: 2_500,
            keyframe_interval: 120,
            input_format,
            vaapi_device: None,
        }
    }

    #[test]
    fn native_encoder_is_send_and_rejects_invalid_config() {
        assert_send::<NativeVideoToolboxEncoder>();

        let bad_fps = EncoderConfig {
            fps: 0,
            ..encoder_config(320, 180, PixelFormat::Bgra8)
        };
        assert!(matches!(
            NativeVideoToolboxEncoder::new(bad_fps),
            Err(MediaError::InvalidConfig { .. })
        ));

        let odd_nv12 = EncoderConfig {
            dimensions: VideoDimensions::new(321, 180).expect("valid dims"),
            ..encoder_config(320, 180, PixelFormat::Nv12)
        };
        assert!(matches!(
            NativeVideoToolboxEncoder::new(odd_nv12),
            Err(MediaError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn native_encoder_encodes_bgra_nv12_and_rgb24_synchronously_one_in_one_out() {
        for format in [PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::Rgb24] {
            let mut encoder = NativeVideoToolboxEncoder::new(encoder_config(320, 180, format))
                .expect("create VideoToolbox encoder");
            assert_eq!(encoder.backend(), EncoderBackendKind::VideoToolbox);
            assert_eq!(encoder.codec(), Codec::H264);

            for seq in 0..5u64 {
                let frame = match format {
                    PixelFormat::Bgra8 => {
                        make_bgra_frame(seq, 320, 180, 40 + seq as u8 * 30, 120, 200)
                    }
                    PixelFormat::Nv12 => {
                        make_nv12_frame(seq, 320, 180, 60 + seq as u8 * 25, 100, 160)
                    }
                    PixelFormat::Rgb24 => {
                        make_rgb24_frame(seq, 320, 180, 200, 40 + seq as u8 * 30, 90)
                    }
                };
                let packets = encoder.encode(&frame).expect("encode frame");
                assert_eq!(
                    packets.len(),
                    1,
                    "format {format:?} seq {seq} must emit 1 packet synchronously"
                );
                let pkt = &packets[0];
                assert_eq!(pkt.sequence, seq);
                assert_eq!(pkt.codec, Codec::H264);
                assert_eq!(pkt.backend, EncoderBackendKind::VideoToolbox);
                assert!(!pkt.payload.is_empty());
                assert!(pkt.encode_done_us >= pkt.encode_start_us);
                if seq == 0 {
                    assert!(pkt.is_keyframe, "frame 0 must be a keyframe");
                    assert!(contains_keyframe(&pkt.payload));
                    assert!(contains_parameter_sets(&pkt.payload));
                }
            }

            let trailing = encoder.finish().expect("finish encoder");
            assert!(trailing.is_empty());
        }
    }

    #[test]
    fn native_encoder_request_keyframe_and_live_bitrate_update() {
        let mut encoder =
            NativeVideoToolboxEncoder::new(encoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create VideoToolbox encoder");

        // Frame 0: initial keyframe
        let p0 = encoder
            .encode(&make_bgra_frame(0, 320, 180, 10, 20, 30))
            .expect("encode frame 0");
        assert_eq!(p0.len(), 1);
        assert!(p0[0].is_keyframe);
        assert!(contains_parameter_sets(&p0[0].payload));

        // Frame 1: P-frame
        let p1 = encoder
            .encode(&make_bgra_frame(1, 320, 180, 15, 25, 35))
            .expect("encode frame 1");
        assert_eq!(p1.len(), 1);
        assert!(!p1[0].is_keyframe, "frame 1 with GOP=120 should be non-IDR");

        // Live bitrate update
        assert!(matches!(
            encoder.set_bitrate_kbps(0),
            Err(MediaError::InvalidConfig { .. })
        ));
        encoder
            .set_bitrate_kbps(4_000)
            .expect("update bitrate live");

        // Force IDR on frame 2
        encoder.request_keyframe().expect("request keyframe");
        let p2 = encoder
            .encode(&make_bgra_frame(2, 320, 180, 20, 30, 40))
            .expect("encode forced keyframe");
        assert_eq!(p2.len(), 1);
        assert!(p2[0].is_keyframe, "forced frame 2 must be an IDR keyframe");
        assert!(contains_keyframe(&p2[0].payload));
        assert!(contains_parameter_sets(&p2[0].payload));
    }

    #[test]
    fn native_encoder_validates_incoming_frame_format_and_dimensions() {
        let mut encoder =
            NativeVideoToolboxEncoder::new(encoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create encoder");

        let wrong_dims = make_bgra_frame(0, 160, 90, 0, 0, 0);
        assert!(matches!(
            encoder.encode(&wrong_dims),
            Err(MediaError::InvalidDimensions { .. })
        ));

        let wrong_fmt = make_nv12_frame(0, 320, 180, 128, 128, 128);
        assert!(matches!(
            encoder.encode(&wrong_fmt),
            Err(MediaError::InvalidConfig { .. })
        ));

        let mut bad_len = make_bgra_frame(0, 320, 180, 0, 0, 0);
        bad_len.data.pop();
        assert!(matches!(
            encoder.encode(&bad_len),
            Err(MediaError::FrameSizeMismatch { .. })
        ));
    }
}

#[cfg(target_os = "macos")]
mod macos_decoder_and_roundtrip_tests {
    use std::time::Instant;

    use quickmote_media::{
        Codec, DecoderBackendKind, DecoderConfig, DecoderSelectionPolicy, EncodedPacket,
        EncoderBackendKind, EncoderConfig, FrameTimestamps, MediaError, NativeVideoToolboxDecoder,
        NativeVideoToolboxEncoder, PixelFormat, RawFrame, VideoDecoder, VideoDimensions,
        VideoEncoder,
    };

    fn assert_send<T: Send>() {}

    fn make_bgra_frame(sequence: u64, width: u32, height: u32, r: u8, g: u8, b: u8) -> RawFrame {
        let dims = VideoDimensions::new(width, height).expect("valid dimensions");
        let pixel_count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            data.extend_from_slice(&[b, g, r, 0xFF]);
        }
        RawFrame::new(
            sequence,
            dims,
            PixelFormat::Bgra8,
            FrameTimestamps {
                capture_start_us: sequence * 16_667,
                capture_done_us: sequence * 16_667 + 300,
            },
            data,
        )
        .expect("valid bgra frame")
    }

    fn make_nv12_frame(sequence: u64, width: u32, height: u32, y: u8, u: u8, v: u8) -> RawFrame {
        let dims = VideoDimensions::new(width, height).expect("valid dimensions");
        let y_len = (width as usize) * (height as usize);
        let uv_len = y_len / 2;
        let mut data = Vec::with_capacity(y_len + uv_len);
        data.resize(y_len, y);
        for _ in 0..(uv_len / 2) {
            data.push(u);
            data.push(v);
        }
        RawFrame::new(
            sequence,
            dims,
            PixelFormat::Nv12,
            FrameTimestamps {
                capture_start_us: sequence * 16_667,
                capture_done_us: sequence * 16_667 + 300,
            },
            data,
        )
        .expect("valid nv12 frame")
    }

    fn encoder_config(width: u32, height: u32, input_format: PixelFormat) -> EncoderConfig {
        EncoderConfig {
            dimensions: VideoDimensions::new(width, height).expect("valid dimensions"),
            fps: 60,
            bitrate_kbps: 4_000,
            keyframe_interval: 120,
            input_format,
            vaapi_device: None,
        }
    }

    fn decoder_config(width: u32, height: u32, output_format: PixelFormat) -> DecoderConfig {
        DecoderConfig {
            dimensions: VideoDimensions::new(width, height).expect("valid dimensions"),
            output_format,
            policy: DecoderSelectionPolicy::AutoHardwareFirst,
        }
    }

    #[test]
    fn native_decoder_is_send_and_validates_config() {
        assert_send::<NativeVideoToolboxDecoder>();

        let decoder = NativeVideoToolboxDecoder::new(decoder_config(320, 180, PixelFormat::Bgra8))
            .expect("create VideoToolbox decoder");
        assert_eq!(decoder.backend(), DecoderBackendKind::VideoToolbox);
        assert!(decoder.is_hardware());

        let zero_dims = DecoderConfig {
            dimensions: VideoDimensions {
                width: 0,
                height: 180,
            },
            output_format: PixelFormat::Bgra8,
            policy: DecoderSelectionPolicy::AutoHardwareFirst,
        };
        assert!(matches!(
            NativeVideoToolboxDecoder::new(zero_dims),
            Err(MediaError::InvalidDimensions { .. })
        ));

        let odd_nv12 = DecoderConfig {
            dimensions: VideoDimensions::new(321, 180).expect("valid dims"),
            output_format: PixelFormat::Nv12,
            policy: DecoderSelectionPolicy::AutoHardwareFirst,
        };
        assert!(matches!(
            NativeVideoToolboxDecoder::new(odd_nv12),
            Err(MediaError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn native_decoder_rejects_unsupported_codec_and_invalid_payloads() {
        let mut decoder =
            NativeVideoToolboxDecoder::new(decoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create decoder");

        let av1_pkt = EncodedPacket {
            sequence: 0,
            codec: Codec::Av1,
            backend: EncoderBackendKind::VideoToolbox,
            is_keyframe: true,
            capture_start_us: 0,
            capture_done_us: 0,
            encode_start_us: 0,
            encode_done_us: 0,
            payload: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88],
        };
        assert!(matches!(
            decoder.decode(&av1_pkt),
            Err(MediaError::InvalidConfig { .. })
        ));

        let invalid_payload = EncodedPacket {
            codec: Codec::H264,
            payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
            ..av1_pkt
        };
        assert!(matches!(
            decoder.decode(&invalid_payload),
            Err(MediaError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn native_decoder_skips_non_idr_until_first_keyframe_with_param_sets() {
        let mut encoder =
            NativeVideoToolboxEncoder::new(encoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create encoder");
        let pkt0 = encoder
            .encode(&make_bgra_frame(0, 320, 180, 220, 30, 30))
            .expect("encode frame 0")
            .pop()
            .expect("packet 0");
        let pkt1 = encoder
            .encode(&make_bgra_frame(1, 320, 180, 30, 220, 30))
            .expect("encode frame 1")
            .pop()
            .expect("packet 1");
        assert!(pkt0.is_keyframe);
        assert!(!pkt1.is_keyframe);

        let mut decoder =
            NativeVideoToolboxDecoder::new(decoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create decoder");

        // Non-IDR packet arriving before first keyframe must be skipped cleanly.
        let skipped = decoder.decode(&pkt1).expect("skip non-IDR before keyframe");
        assert!(skipped.is_empty());

        // IDR keyframe with SPS/PPS initializes the session and decodes immediately.
        let decoded0 = decoder.decode(&pkt0).expect("decode IDR keyframe");
        assert_eq!(decoded0.len(), 1);
        assert_eq!(decoded0[0].sequence, 0);
        assert!(decoded0[0].is_keyframe);
        assert_eq!(decoded0[0].backend, DecoderBackendKind::VideoToolbox);
        assert!(decoded0[0].validate().is_ok());

        // Subsequent P-frame decodes immediately in the same call.
        let decoded1 = decoder.decode(&pkt1).expect("decode P-frame");
        assert_eq!(decoded1.len(), 1);
        assert_eq!(decoded1[0].sequence, 1);
        assert!(!decoded1[0].is_keyframe);
        assert!(decoded1[0].validate().is_ok());

        assert!(decoder.flush().expect("flush decoder").is_empty());
    }

    #[test]
    fn native_encode_decode_roundtrip_preserves_color_for_bgra_nv12_and_rgb24() {
        let width = 320u32;
        let height = 180u32;
        let center_idx = ((height as usize / 2) * (width as usize)) + (width as usize / 2);

        // 1. BGRA -> H.264 -> BGRA
        {
            let mut encoder =
                NativeVideoToolboxEncoder::new(encoder_config(width, height, PixelFormat::Bgra8))
                    .expect("create BGRA encoder");
            let mut decoder =
                NativeVideoToolboxDecoder::new(decoder_config(width, height, PixelFormat::Bgra8))
                    .expect("create BGRA decoder");

            let colors = [(230u8, 25u8, 25u8), (25, 220, 30), (30, 40, 230)];
            for (seq, (r, g, b)) in colors.into_iter().enumerate() {
                let raw = make_bgra_frame(seq as u64, width, height, r, g, b);
                let pkt = encoder
                    .encode(&raw)
                    .expect("encode bgra")
                    .pop()
                    .expect("1 packet");
                let frame = decoder
                    .decode(&pkt)
                    .expect("decode bgra")
                    .pop()
                    .expect("1 decoded frame");
                assert!(frame.validate().is_ok());
                assert_eq!(frame.pixel_format, PixelFormat::Bgra8);
                assert_eq!(frame.dimensions.width, width);
                assert_eq!(frame.dimensions.height, height);
                assert!(frame.decode_done_us >= frame.decode_start_us);

                let px = &frame.data[center_idx * 4..center_idx * 4 + 4];
                let (db, dg, dr) = (px[0], px[1], px[2]);
                assert!(
                    dr.abs_diff(r) < 35 && dg.abs_diff(g) < 35 && db.abs_diff(b) < 35,
                    "BGRA center pixel mismatch for seq {seq}: expected RGB=({r},{g},{b}), got RGB=({dr},{dg},{db})"
                );
            }
        }

        // 2. NV12 -> H.264 -> NV12
        {
            let mut encoder =
                NativeVideoToolboxEncoder::new(encoder_config(width, height, PixelFormat::Nv12))
                    .expect("create NV12 encoder");
            let mut decoder =
                NativeVideoToolboxDecoder::new(decoder_config(width, height, PixelFormat::Nv12))
                    .expect("create NV12 decoder");

            for (seq, luma) in [60u8, 130u8, 200u8].into_iter().enumerate() {
                let raw = make_nv12_frame(seq as u64, width, height, luma, 128, 128);
                let pkt = encoder
                    .encode(&raw)
                    .expect("encode nv12")
                    .pop()
                    .expect("1 packet");
                let frame = decoder
                    .decode(&pkt)
                    .expect("decode nv12")
                    .pop()
                    .expect("1 decoded frame");
                assert!(frame.validate().is_ok());
                assert_eq!(frame.pixel_format, PixelFormat::Nv12);

                let decoded_y = frame.data[center_idx];
                assert!(
                    decoded_y.abs_diff(luma) < 20,
                    "NV12 center luma mismatch for seq {seq}: expected {luma}, got {decoded_y}"
                );
            }
        }

        // 3. BGRA -> H.264 -> RGB24
        {
            let mut encoder =
                NativeVideoToolboxEncoder::new(encoder_config(width, height, PixelFormat::Bgra8))
                    .expect("create BGRA encoder");
            let mut decoder =
                NativeVideoToolboxDecoder::new(decoder_config(width, height, PixelFormat::Rgb24))
                    .expect("create RGB24 decoder");

            let raw = make_bgra_frame(0, width, height, 225, 30, 40);
            let pkt = encoder
                .encode(&raw)
                .expect("encode")
                .pop()
                .expect("1 packet");
            let frame = decoder
                .decode(&pkt)
                .expect("decode rgb24")
                .pop()
                .expect("1 decoded frame");
            assert!(frame.validate().is_ok());
            assert_eq!(frame.pixel_format, PixelFormat::Rgb24);

            let px = &frame.data[center_idx * 3..center_idx * 3 + 3];
            assert!(
                px[0].abs_diff(225) < 35 && px[1].abs_diff(30) < 35 && px[2].abs_diff(40) < 35,
                "RGB24 center pixel mismatch: got {:?}",
                px
            );
        }
    }

    #[test]
    fn native_decoder_handles_dynamic_resolution_change_mid_stream() {
        let mut decoder =
            NativeVideoToolboxDecoder::new(decoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create decoder");

        let mut enc_small =
            NativeVideoToolboxEncoder::new(encoder_config(320, 180, PixelFormat::Bgra8))
                .expect("create 320x180 encoder");
        let pkt_small = enc_small
            .encode(&make_bgra_frame(0, 320, 180, 100, 150, 200))
            .expect("encode small")
            .pop()
            .expect("packet");
        let dec_small = decoder
            .decode(&pkt_small)
            .expect("decode small")
            .pop()
            .expect("frame");
        assert_eq!(dec_small.dimensions.width, 320);
        assert_eq!(dec_small.dimensions.height, 180);
        assert!(dec_small.validate().is_ok());

        let mut enc_large =
            NativeVideoToolboxEncoder::new(encoder_config(640, 360, PixelFormat::Bgra8))
                .expect("create 640x360 encoder");
        let pkt_large0 = enc_large
            .encode(&make_bgra_frame(1, 640, 360, 200, 80, 40))
            .expect("encode large keyframe")
            .pop()
            .expect("packet");
        let pkt_large1 = enc_large
            .encode(&make_bgra_frame(2, 640, 360, 180, 90, 50))
            .expect("encode large p-frame")
            .pop()
            .expect("packet");

        let dec_large0 = decoder
            .decode(&pkt_large0)
            .expect("decode large keyframe after SPS/PPS change")
            .pop()
            .expect("frame");
        assert_eq!(dec_large0.dimensions.width, 640);
        assert_eq!(dec_large0.dimensions.height, 360);
        assert!(dec_large0.validate().is_ok());

        let dec_large1 = decoder
            .decode(&pkt_large1)
            .expect("decode large p-frame")
            .pop()
            .expect("frame");
        assert_eq!(dec_large1.dimensions.width, 640);
        assert_eq!(dec_large1.dimensions.height, 360);
        assert!(dec_large1.validate().is_ok());
    }

    #[test]
    fn native_videotoolbox_in_process_encode_decode_latency_benchmark() {
        let width = 1280u32;
        let height = 720u32;
        let mut encoder = NativeVideoToolboxEncoder::new(EncoderConfig {
            dimensions: VideoDimensions::new(width, height).expect("valid 720p"),
            fps: 60,
            bitrate_kbps: 6_000,
            keyframe_interval: 120,
            input_format: PixelFormat::Bgra8,
            vaapi_device: None,
        })
        .expect("create 720p VideoToolbox encoder");
        let mut decoder =
            NativeVideoToolboxDecoder::new(decoder_config(width, height, PixelFormat::Bgra8))
                .expect("create 720p VideoToolbox decoder");

        let frame_count = 30u64;
        let mut encode_us = Vec::with_capacity(frame_count as usize);
        let mut decode_us = Vec::with_capacity(frame_count as usize);
        let mut total_us = Vec::with_capacity(frame_count as usize);

        let mut base_frame = make_bgra_frame(0, width, height, 60, 120, 180);

        for seq in 0..frame_count {
            base_frame.sequence = seq;
            // Mutate a small band so every frame has fresh visual content.
            let offset = ((seq as usize % 30) * (width as usize) * 4) % base_frame.data.len();
            let band_end = (offset + 1024).min(base_frame.data.len());
            for b in &mut base_frame.data[offset..band_end] {
                *b = b.wrapping_add(17);
            }

            let t0 = Instant::now();
            let pkts = encoder.encode(&base_frame).expect("encode 720p frame");
            let t1 = Instant::now();
            assert_eq!(pkts.len(), 1);

            let decoded = decoder.decode(&pkts[0]).expect("decode 720p packet");
            let t2 = Instant::now();
            assert_eq!(decoded.len(), 1);
            assert!(decoded[0].validate().is_ok());

            encode_us.push(t1.duration_since(t0).as_micros() as u64);
            decode_us.push(t2.duration_since(t1).as_micros() as u64);
            total_us.push(t2.duration_since(t0).as_micros() as u64);
        }

        assert!(encoder.finish().expect("finish").is_empty());
        assert!(decoder.flush().expect("flush").is_empty());

        // Compute steady-state stats (excluding frame 0 warmup) and full stats.
        let mut sorted_total = total_us[1..].to_vec();
        sorted_total.sort_unstable();
        let p50_us = sorted_total[sorted_total.len() / 2];
        let p95_idx = ((sorted_total.len() as f64) * 0.95).ceil() as usize;
        let p95_us = sorted_total[p95_idx.min(sorted_total.len()).saturating_sub(1)];
        let avg_enc_us = encode_us[1..].iter().sum::<u64>() / (encode_us.len() as u64 - 1);
        let avg_dec_us = decode_us[1..].iter().sum::<u64>() / (decode_us.len() as u64 - 1);

        eprintln!(
            "VideoToolbox 720p in-process latency (30 frames, steady-state frames 1..29): \
             avg_encode={:.2}ms avg_decode={:.2}ms p50_total={:.2}ms p95_total={:.2}ms frame0_total={:.2}ms",
            avg_enc_us as f64 / 1_000.0,
            avg_dec_us as f64 / 1_000.0,
            p50_us as f64 / 1_000.0,
            p95_us as f64 / 1_000.0,
            total_us[0] as f64 / 1_000.0,
        );

        // Generous ceiling so even loaded CI/dev Macs pass reliably while catching regressions.
        assert!(
            p95_us < 50_000,
            "p95 combined in-process encode+decode latency ({p95_us} us) exceeded 50 ms budget"
        );
    }

    #[test]
    fn native_hevc_hardware_roundtrip_at_5120x1440_nv12() {
        use quickmote_media::{
            contains_hevc_keyframe, contains_hevc_parameter_sets, recommended_videotoolbox_codec,
        };

        let dims = VideoDimensions::new(5120, 1440).expect("5120x1440 dims");
        assert_eq!(recommended_videotoolbox_codec(dims), Codec::Hevc);
        assert_eq!(
            recommended_videotoolbox_codec(VideoDimensions::new(1920, 1080).unwrap()),
            Codec::H264
        );

        let enc_cfg = EncoderConfig {
            dimensions: dims,
            fps: 60,
            bitrate_kbps: 20_000,
            keyframe_interval: 60,
            input_format: PixelFormat::Nv12,
            vaapi_device: None,
        };
        let mut encoder = NativeVideoToolboxEncoder::new_auto(enc_cfg).expect("create HEVC enc");
        assert_eq!(encoder.codec(), Codec::Hevc);
        assert!(
            encoder.is_hardware_accelerated(),
            "HEVC at 5120x1440 should use Apple Silicon hardware media engine"
        );

        let mut decoder = NativeVideoToolboxDecoder::new(DecoderConfig {
            dimensions: dims,
            output_format: PixelFormat::Nv12,
            policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::VideoToolbox),
        })
        .expect("create HEVC dec");

        for seq in 0..4u64 {
            let frame = make_nv12_frame(seq, 5120, 1440, 80 + (seq as u8) * 20, 110, 150);
            let pkts = encoder.encode(&frame).expect("encode 5120x1440 HEVC");
            assert_eq!(pkts.len(), 1);
            assert_eq!(pkts[0].codec, Codec::Hevc);
            if seq == 0 {
                assert!(pkts[0].is_keyframe);
                assert!(contains_hevc_keyframe(&pkts[0].payload));
                assert!(contains_hevc_parameter_sets(&pkts[0].payload));
            }
            let decoded = decoder.decode(&pkts[0]).expect("decode 5120x1440 HEVC");
            assert_eq!(decoded.len(), 1);
            assert_eq!(decoded[0].dimensions, dims);
            assert_eq!(decoded[0].pixel_format, PixelFormat::Nv12);
            assert!(decoded[0].validate().is_ok());
        }
        assert!(decoder.is_hardware_accelerated());
    }
}

#[test]
fn hevc_annexb_hvcc_roundtrip_and_recommended_codec() {
    use quickmote_media::{
        hevc_annexb_to_hvcc, hvcc_to_annexb, recommended_videotoolbox_codec, Codec, VideoDimensions,
    };

    assert_eq!(
        recommended_videotoolbox_codec(VideoDimensions::new(4096, 2160).unwrap()),
        Codec::H264
    );
    assert_eq!(
        recommended_videotoolbox_codec(VideoDimensions::new(5120, 1440).unwrap()),
        Codec::Hevc
    );

    let vps = [0x40u8, 0x01, 0x0C, 0x01];
    let sps = [0x42u8, 0x01, 0x01, 0x60];
    let pps = [0x44u8, 0x01, 0xC1, 0x73];
    let idr = [0x26u8, 0x01, 0xAF, 0x08, 0x99];

    let mut annex_b = Vec::new();
    for nal in [&vps[..], &sps[..], &pps[..], &idr[..]] {
        annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        annex_b.extend_from_slice(nal);
    }

    let au = hevc_annexb_to_hvcc(&annex_b).expect("convert HEVC Annex-B to HVCC");
    assert_eq!(au.vps.as_deref(), Some(&vps[..]));
    assert_eq!(au.sps.as_deref(), Some(&sps[..]));
    assert_eq!(au.pps.as_deref(), Some(&pps[..]));
    assert!(au.is_keyframe);
    assert_eq!(au.hvcc_data.len(), 4 + idr.len());

    let rebuilt = hvcc_to_annexb(
        &au.hvcc_data,
        au.vps.as_deref(),
        au.sps.as_deref(),
        au.pps.as_deref(),
        true,
    )
    .expect("convert HVCC back to Annex-B");
    assert_eq!(rebuilt, annex_b);
}

#[test]
fn avcc_to_annexb_strips_h264_filler_nals_and_preserves_other_nals() {
    let sps = [0x67u8, 0x64, 0x00, 0x1F];
    let pps = [0x68u8, 0xEB, 0xE3, 0xCB];
    let filler = [0x0Cu8, 0xFF, 0xFF, 0xFF, 0x80]; // H.264 NAL type 12 (filler)
    let idr = [0x65u8, 0x88, 0x84, 0x21]; // H.264 NAL type 5 (IDR)
    let non_idr = [0x41u8, 0x9A, 0x24, 0x00]; // H.264 NAL type 1 (non-IDR)
                                              // 0x4D has HEVC type 38 bits ((0x4D >> 1) & 0x3F == 38), but H.264 type 13 (not filler).
    let sps_ext = [0x4Du8, 0x01, 0xAA, 0xBB];

    let mut avcc = Vec::new();
    for nal in [
        &filler[..],
        &idr[..],
        &filler[..],
        &sps_ext[..],
        &non_idr[..],
    ] {
        avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        avcc.extend_from_slice(nal);
    }

    let annex_b =
        avcc_to_annexb(&avcc, Some(&sps), Some(&pps), true).expect("convert AVCC with filler");

    let mut expected = Vec::new();
    for nal in [&sps[..], &pps[..], &idr[..], &sps_ext[..], &non_idr[..]] {
        expected.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        expected.extend_from_slice(nal);
    }
    assert_eq!(annex_b, expected);
}

#[test]
fn hvcc_to_annexb_strips_hevc_filler_nals_and_preserves_other_nals() {
    use quickmote_media::hvcc_to_annexb;

    let vps = [0x40u8, 0x01, 0x0C, 0x01]; // HEVC type 32
    let sps = [0x42u8, 0x01, 0x01, 0x60]; // HEVC type 33
    let pps = [0x44u8, 0x01, 0xC1, 0x73]; // HEVC type 34
    let filler_a = [0x4Cu8, 0x01, 0xFF, 0xFF, 0x80]; // HEVC type 38 (FD_NUT)
    let filler_b = [0x4Du8, 0x01, 0xFF, 0x80]; // HEVC type 38 (FD_NUT)
    let idr = [0x26u8, 0x01, 0xAF, 0x08]; // HEVC type 19 (IDR_W_RADL)
    let non_idr = [0x02u8, 0x01, 0xD0, 0x11]; // HEVC type 1 (TRAIL_R)
                                              // 0x0C has lower 5 bits == 12 (H.264 filler), but HEVC type 6 (RADL_N, not filler).
    let radl = [0x0Cu8, 0x01, 0xCC, 0xDD];

    let mut hvcc = Vec::new();
    for nal in [
        &filler_a[..],
        &idr[..],
        &filler_b[..],
        &radl[..],
        &non_idr[..],
    ] {
        hvcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        hvcc.extend_from_slice(nal);
    }

    let annex_b = hvcc_to_annexb(&hvcc, Some(&vps), Some(&sps), Some(&pps), true)
        .expect("convert HVCC with filler");

    let mut expected = Vec::new();
    for nal in [
        &vps[..],
        &sps[..],
        &pps[..],
        &idr[..],
        &radl[..],
        &non_idr[..],
    ] {
        expected.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        expected.extend_from_slice(nal);
    }
    assert_eq!(annex_b, expected);
}
