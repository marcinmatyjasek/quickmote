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
    build_decoder, build_encoder, current_platform_id, default_negotiation_offer, run_client_cli,
    run_client_stream, run_host_cli, run_host_stream, run_loopback_bench, BuiltEncoder,
    HostRunReport, M2SessionReport, SCHEMA_VERSION,
};
pub use sink::{
    resolve_viewer_binary, FrameSink, HeadlessBenchSink, MacOsWindowSink, PipeViewerSink,
    ViewerTelemetry, PIPE_FRAME_SUBHEADER_BYTES, PIPE_MAGIC_END_OF_STREAM, PIPE_MAGIC_FRAME,
    PIPE_MAGIC_TELEMETRY, PIPE_MAX_FRAME_PAYLOAD_BYTES, PIPE_MAX_JSON_PAYLOAD_BYTES,
};
