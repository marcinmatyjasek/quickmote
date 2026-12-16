//! Desktop capture sources, Wayland ScreenCast portal `restore_token` lifecycle,
//! and Ubuntu M1 session-state modeling for Quickmote.

pub mod frame;
pub mod linux;
pub mod matrix;
pub mod portal;
pub mod synthetic;
pub mod token_store;
pub mod wayland_live;

pub use frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource,
};
pub use linux::{
    build_pipewire_gstreamer_plan, build_x11grab_ffmpeg_plan, select_linux_capture_strategy,
    CaptureCommandPlan, LinuxSessionContext,
};
pub use matrix::{ExperimentStatus, M1ExperimentMatrix, M1ScenarioId, M1ScenarioResult};
pub use portal::{
    EstablishedPortalSession, GdbusPortalArgsBuilder, ParsedPortalStart, PersistMode,
    PortalBackend, PortalCursorMode, PortalSessionManager, PortalSessionRequest, PortalSourceType,
    PortalStartResponse,
};
pub use synthetic::{SyntheticFrameSource, SyntheticSourceConfig};
pub use token_store::{FileTokenStore, InMemoryTokenStore, RestoreTokenRecord, RestoreTokenStore};
pub use wayland_live::{
    build_wayland_gstreamer_caps, default_restore_token_dir, has_persisted_restore_token,
    mutter_cursor_mode, parse_wayland_bridge_control_line, WaylandBackendPreference,
    WaylandBridgeReady, WaylandPortalCaptureConfig, WaylandPortalFrameSource,
    DEFAULT_PORTAL_PROFILE, TOKEN_DIR_ENV,
};
