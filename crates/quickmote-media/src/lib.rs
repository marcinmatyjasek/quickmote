//! Core media types, codec negotiation, H.264 encoding, and latency telemetry for Quickmote.

pub mod encoder;
pub mod h264;
pub mod metrics;
pub mod negotiate;
pub mod types;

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
pub use types::{
    Codec, EncodedPacket, EncoderBackendKind, EncoderConfig, FrameTimestamps, MediaError,
    PixelFormat, RawFrame, VideoDimensions,
};
