//! Core media types, codec negotiation, H.264 encoding/decoding, and latency telemetry for Quickmote.

pub mod adaptive;
pub mod client_metrics;
pub mod decoder;
pub mod encoder;
pub mod h264;
pub mod metrics;
pub mod negotiate;
pub mod quality;
pub mod types;
pub mod videotoolbox;

pub use adaptive::{
    AdaptationMode, AdaptiveControllerConfig, AdaptiveQualityController, AdaptiveTarget,
    FrameRateAccounting, FrameRateAccountingSummary, NetworkFeedback,
};
pub use client_metrics::{
    ClientVideoMetricsCollector, ClientVideoMetricsSummary, FrameDropKind,
    DEFAULT_MAX_LATENCY_SAMPLES,
};
pub use decoder::{
    build_ffmpeg_decoder_args, parse_ffmpeg_hwaccels_output, probe_ffmpeg_hwaccels,
    select_decoder_backend, DecodedFrame, DecoderBackendKind, DecoderConfig,
    DecoderSelectionPolicy, FakeVideoDecoder, FfmpegH264Decoder, VideoDecoder,
};
pub use encoder::{
    build_ffmpeg_args, parse_ffmpeg_encoders_output, probe_ffmpeg_backend_usable,
    probe_ffmpeg_encoders, FakeVideoEncoder, FfmpegH264Encoder, VideoEncoder,
};
pub use h264::{
    contains_keyframe, contains_parameter_sets, parse_annex_b_nals, AnnexBAccessUnitSplitter,
    NalUnit, NalUnitType,
};
pub use metrics::{MetricsCollector, PercentileSummary, PipelineMetricsSummary};
pub use negotiate::{
    CodecNegotiator, EncoderSelectionPolicy, HostEncoderCapabilities, NegotiatedEncoder,
};
pub use quality::{
    compare_frame_quality, compute_psnr, compute_ssim, compute_text_sharpness,
    estimate_frame_motion, generate_text_sharpness_test_frame, FrameQualityReport,
    QualityComparabilityThresholds, TextSharpnessMetrics,
};
pub use types::{
    Codec, EncodedPacket, EncoderBackendKind, EncoderConfig, FrameTimestamps, MediaError,
    PixelFormat, RawFrame, VideoDimensions,
};
pub use videotoolbox::{
    annexb_to_avcc, avcc_to_annexb, is_native_videotoolbox_available, AvccAccessUnit,
};
#[cfg(target_os = "macos")]
pub use videotoolbox::{NativeVideoToolboxDecoder, NativeVideoToolboxEncoder};
