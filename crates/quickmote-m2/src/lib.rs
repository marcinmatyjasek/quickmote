//! Milestone M2 QUIC video host streamer, client receiver, frame sinks, and loopback benchmark.

pub mod cli;
pub mod error;
pub mod format;
pub mod runner;
pub mod sink;

pub use cli::{
    help_text, parse_args, version_text, CliAction, ClientCliConfig, DecoderChoice, EncoderChoice,
    HostCliConfig, HostSourceChoice, LoopbackBenchConfig, OutputFormat, PortalSourceChoice,
    RenderSinkChoice, ViewerLang, WaylandBackendChoice,
};
pub use error::M2Error;
pub use format::{
    render_host_report_json, render_host_report_text, render_m2_report_json, render_m2_report_text,
};
pub use runner::{
    build_decoder, build_encoder, current_platform_id, default_negotiation_offer,
    host_keyframe_interval, parse_tailscale_peer_direct, preferred_wayland_capture_format,
    resolve_network_path_label, run_client_cli, run_client_passthrough_stream, run_client_stream,
    run_host_cli, run_host_stream, run_loopback_bench, should_use_native_h264_passthrough,
    BuiltEncoder, HostRunReport, M2SessionReport, SCHEMA_VERSION,
};
pub use sink::{
    resolve_viewer_binary, FrameSink, HeadlessBenchSink, MacOsWindowSink, PipeViewerSink,
    ViewerTelemetry, PIPE_FRAME_SUBHEADER_BYTES, PIPE_H264_FLAG_KEYFRAME,
    PIPE_H264_SUBHEADER_BYTES, PIPE_MAGIC_END_OF_STREAM, PIPE_MAGIC_FRAME, PIPE_MAGIC_H264,
    PIPE_MAGIC_TELEMETRY, PIPE_MAX_FRAME_PAYLOAD_BYTES, PIPE_MAX_H264_PAYLOAD_BYTES,
    PIPE_MAX_JSON_PAYLOAD_BYTES,
};
