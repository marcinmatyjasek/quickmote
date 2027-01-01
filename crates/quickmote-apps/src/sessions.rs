//! Independent and shared-mirror graphical session orchestration, Ubuntu nested Wayland
//! launch planning, macOS 14.2+ capability boundaries, and mirror control arbitration.

use std::collections::BTreeMap;
use std::fmt;

use crate::contracts::{
    CapabilitySupport, HostCapabilityMatrix, LocalizedMessage, OsVersion, SessionOwnershipMode,
};

/// Errors produced by session orchestration and control arbitration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// Requested independent graphical session is unavailable on this host.
    IndependentSessionUnavailable(LocalizedMessage),
    /// Operation attempted an illegal silent fallback to Desktop or an unrelated session.
    SilentFallbackForbidden,
    /// Caller does not own the targeted session.
    UnauthorizedOwner {
        /// Session identifier.
        session_id: String,
    },
    /// Targeted session does not exist.
    SessionNotFound(String),
    /// Host OS version does not meet the runtime requirement for Seamless Apps hosting.
    UnsupportedOsVersion {
        /// Current host OS version.
        current: OsVersion,
        /// Minimum required OS version for Seamless Apps hosting.
        required: OsVersion,
        /// Bilingual explanation.
        message: LocalizedMessage,
    },
    /// Deliberate controller handoff was denied; original controller remains active.
    HandoffDenied {
        /// Session identifier.
        session_id: String,
        /// Active controller that was preserved.
        preserved_controller: String,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IndependentSessionUnavailable(msg) => write!(f, "{}", msg.en),
            Self::SilentFallbackForbidden => {
                write!(
                    f,
                    "silent fallback to desktop or an unrelated session is forbidden"
                )
            }
            Self::UnauthorizedOwner { session_id } => {
                write!(f, "caller does not own session `{session_id}`")
            }
            Self::SessionNotFound(id) => write!(f, "session `{id}` not found"),
            Self::UnsupportedOsVersion { message, .. } => write!(f, "{}", message.en),
            Self::HandoffDenied {
                session_id,
                preserved_controller,
            } => write!(
                f,
                "handoff denied for session `{session_id}`; controller `{preserved_controller}` preserved"
            ),
        }
    }
}

impl std::error::Error for SessionError {}

/// Active or retained Seamless Apps session managed by [`SessionProviderCore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSession {
    /// Unique session identifier.
    pub session_id: String,
    /// Authenticated owner bound to this session.
    pub owner_id: String,
    /// Viewer device that started the session.
    pub device_id: String,
    /// Active ownership isolation mode.
    pub ownership_mode: SessionOwnershipMode,
    /// Active controller device ID (for focus/input arbitration).
    pub active_controller_id: String,
    /// Pending controller handoff target awaiting explicit approval.
    pub pending_handoff_to: Option<String>,
    /// Whether the session is currently detached and retained in background.
    pub detached: bool,
    /// Active frame-rate cap (lowered automatically when detached).
    pub render_fps_cap: u32,
    /// Original active frame-rate cap restored upon reattach.
    pub active_fps_cap: u32,
    /// Monotonic timestamp (milliseconds) when the session was created.
    pub created_at_ms: u64,
    /// Optional monotonic expiration timestamp for detached retention.
    pub retained_until_ms: Option<u64>,
}

/// Core session provider enforcing ownership binding and prohibiting silent fallback.
#[derive(Debug, Clone)]
pub struct SessionProviderCore {
    capabilities: HostCapabilityMatrix,
    sessions: BTreeMap<String, ManagedSession>,
    next_id: u64,
}

impl SessionProviderCore {
    /// Creates a new [`SessionProviderCore`] backed by the given [`HostCapabilityMatrix`].
    #[must_use]
    pub fn new(capabilities: HostCapabilityMatrix) -> Self {
        Self {
            capabilities,
            sessions: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Returns the host capability matrix associated with this provider.
    #[must_use]
    pub const fn capabilities(&self) -> &HostCapabilityMatrix {
        &self.capabilities
    }

    /// Starts a new session bound to `owner_id` and `device_id`.
    ///
    /// Never silently falls back to Desktop or an unrelated session: requesting
    /// [`SessionOwnershipMode::Independent`] on a host where independent sessions are
    /// [`CapabilitySupport::Limited`] always returns [`SessionError::IndependentSessionUnavailable`]
    /// with bilingual EN/PL messaging.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if the requested mode is unsupported or disallowed.
    pub fn start_session(
        &mut self,
        owner_id: impl Into<String>,
        device_id: impl Into<String>,
        requested_mode: SessionOwnershipMode,
        now_ms: u64,
    ) -> Result<ManagedSession, SessionError> {
        if !self.capabilities.apps_host_supported() {
            return Err(SessionError::UnsupportedOsVersion {
                current: self.capabilities.os_version,
                required: OsVersion::new(14, 2, 0),
                message: LocalizedMessage::new(
                    "Seamless Apps hosting is not supported on this host OS version.",
                    "Hostowanie Seamless Apps nie jest obsługiwane na tej wersji systemu operacyjnego.",
                ),
            });
        }

        match requested_mode {
            SessionOwnershipMode::Independent => {
                if let CapabilitySupport::Limited {
                    reason_en,
                    reason_pl,
                } = &self.capabilities.independent_sessions
                {
                    return Err(SessionError::IndependentSessionUnavailable(
                        LocalizedMessage::new(reason_en.clone(), reason_pl.clone()),
                    ));
                }
            }
            SessionOwnershipMode::SharedMirror => {
                if !self.capabilities.shared_seat_input.is_supported() {
                    return Err(SessionError::SilentFallbackForbidden);
                }
            }
            SessionOwnershipMode::Unsupported => {
                return Err(SessionError::SilentFallbackForbidden);
            }
        }

        let owner = owner_id.into();
        let device = device_id.into();
        let session_id = format!("sess-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);

        let session = ManagedSession {
            session_id: session_id.clone(),
            owner_id: owner,
            device_id: device.clone(),
            ownership_mode: requested_mode,
            active_controller_id: device,
            pending_handoff_to: None,
            detached: false,
            render_fps_cap: 60,
            active_fps_cap: 60,
            created_at_ms: now_ms,
            retained_until_ms: None,
        };
        self.sessions.insert(session_id, session.clone());
        Ok(session)
    }

    /// Attaches an owner to an existing session, rejecting access to any session owned by
    /// another user (never silently falling back to an unrelated session).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SessionNotFound`] or [`SessionError::UnauthorizedOwner`].
    pub fn attach_existing(
        &mut self,
        session_id: &str,
        owner_id: &str,
    ) -> Result<&ManagedSession, SessionError> {
        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        if session.owner_id != owner_id {
            return Err(SessionError::UnauthorizedOwner {
                session_id: session_id.to_string(),
            });
        }
        session.detached = false;
        session.retained_until_ms = None;
        session.render_fps_cap = session.active_fps_cap;
        Ok(session)
    }

    /// Terminates a session if owned by `owner_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SessionNotFound`] or [`SessionError::UnauthorizedOwner`].
    pub fn terminate_session(
        &mut self,
        session_id: &str,
        owner_id: &str,
    ) -> Result<(), SessionError> {
        let Some(existing) = self.sessions.get(session_id) else {
            return Err(SessionError::SessionNotFound(session_id.to_string()));
        };
        if existing.owner_id != owner_id {
            return Err(SessionError::UnauthorizedOwner {
                session_id: session_id.to_string(),
            });
        }
        self.sessions.remove(session_id);
        Ok(())
    }

    /// Returns a session by identifier.
    #[must_use]
    pub fn get(&self, session_id: &str) -> Option<&ManagedSession> {
        self.sessions.get(session_id)
    }

    /// Returns a mutable reference to a session by identifier.
    pub fn get_mut(&mut self, session_id: &str) -> Option<&mut ManagedSession> {
        self.sessions.get_mut(session_id)
    }

    /// Returns all active sessions owned by `owner_id`.
    #[must_use]
    pub fn list_for_owner(&self, owner_id: &str) -> Vec<&ManagedSession> {
        self.sessions
            .values()
            .filter(|s| s.owner_id == owner_id)
            .collect()
    }
}

/// Nested Wayland compositor backend used on Ubuntu hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NestedWaylandCompositor {
    /// Headless Weston compositor (`weston --backend=headless`).
    WestonHeadless,
    /// Single-application Cage kiosk compositor (`cage`).
    Cage,
}

/// Classification of single-instance applications needing mandatory isolation flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SingleInstanceAppKind {
    /// Visual Studio Code / Electron apps requiring `--user-data-dir`.
    VsCode,
    /// Chromium / Chrome browsers requiring `--user-data-dir`.
    Chromium,
    /// Mozilla Firefox requiring `--profile` and `--no-remote`.
    Firefox,
    /// GTK4 / GApplication apps isolated via dedicated `DBUS_SESSION_BUS_ADDRESS`.
    GtkApplication,
    /// Standard Wayland/X11 application without special single-instance IPC quirks.
    Generic,
}

/// Concrete launch plan for an isolated Ubuntu nested Wayland application session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedWaylandLaunchPlan {
    /// Compositor executable name (`weston` or `cage`).
    pub compositor_cmd: String,
    /// Arguments passed to the nested compositor.
    pub compositor_args: Vec<String>,
    /// Whether Xwayland support is enabled inside the nested compositor.
    pub xwayland_enabled: bool,
    /// Isolated `XDG_RUNTIME_DIR` scoped to this session.
    pub xdg_runtime_dir: String,
    /// Isolated `WAYLAND_DISPLAY` socket name (never the physical `wayland-0`).
    pub wayland_display: String,
    /// Whether the app launch is wrapped inside `dbus-run-session`.
    pub dbus_run_session: bool,
    /// Environment variables explicitly set for the isolated session.
    pub env_vars: BTreeMap<String, String>,
    /// Final wrapped command executable.
    pub launch_cmd: String,
    /// Final wrapped command arguments including single-instance isolation flags.
    pub launch_args: Vec<String>,
}

/// Builds isolated nested Wayland session plans on Ubuntu GNOME Wayland hosts so
/// remote applications never leak windows onto the physical monitor.
#[derive(Debug, Clone)]
pub struct UbuntuNestedWaylandAdapter {
    compositor: NestedWaylandCompositor,
    runtime_base_dir: String,
    profile_base_dir: String,
}

impl UbuntuNestedWaylandAdapter {
    /// Creates an adapter targeting `compositor` with isolated runtime and profile directories.
    #[must_use]
    pub fn new(
        compositor: NestedWaylandCompositor,
        runtime_base_dir: impl Into<String>,
        profile_base_dir: impl Into<String>,
    ) -> Self {
        Self {
            compositor,
            runtime_base_dir: runtime_base_dir.into(),
            profile_base_dir: profile_base_dir.into(),
        }
    }

    /// Classifies an application binary or app ID into its [`SingleInstanceAppKind`].
    #[must_use]
    pub fn classify_app(app_id: &str, executable: &str) -> SingleInstanceAppKind {
        let id = app_id.to_ascii_lowercase();
        let exe = executable.to_ascii_lowercase();
        if id.contains("vscode") || id.contains("code") || exe.ends_with("/code") || exe == "code" {
            SingleInstanceAppKind::VsCode
        } else if id.contains("chromium")
            || id.contains("chrome")
            || exe.contains("chromium")
            || exe.contains("chrome")
        {
            SingleInstanceAppKind::Chromium
        } else if id.contains("firefox") || exe.contains("firefox") {
            SingleInstanceAppKind::Firefox
        } else if id.starts_with("org.gnome.") || id.contains("gtk") {
            SingleInstanceAppKind::GtkApplication
        } else {
            SingleInstanceAppKind::Generic
        }
    }

    /// Builds a complete isolated [`NestedWaylandLaunchPlan`] for `session_id` and `app_executable`.
    #[must_use]
    pub fn build_launch_plan(
        &self,
        session_id: &str,
        app_id: &str,
        app_executable: &str,
        extra_args: &[String],
    ) -> NestedWaylandLaunchPlan {
        let safe_session = sanitize_session_token(session_id);
        let xdg_runtime_dir = format!(
            "{}/quickmote-wayland-{safe_session}",
            self.runtime_base_dir.trim_end_matches('/')
        );
        let profile_dir = format!(
            "{}/quickmote-profile-{safe_session}",
            self.profile_base_dir.trim_end_matches('/')
        );
        let wayland_display = format!("qm-wayland-{safe_session}");

        let (compositor_cmd, compositor_args) = match self.compositor {
            NestedWaylandCompositor::WestonHeadless => (
                "weston".to_string(),
                vec![
                    "--backend=headless".to_string(),
                    "--xwayland".to_string(),
                    format!("--socket={wayland_display}"),
                ],
            ),
            NestedWaylandCompositor::Cage => {
                ("cage".to_string(), vec!["-d".to_string(), "--".to_string()])
            }
        };

        let mut env_vars = BTreeMap::new();
        env_vars.insert("XDG_RUNTIME_DIR".to_string(), xdg_runtime_dir.clone());
        env_vars.insert("WAYLAND_DISPLAY".to_string(), wayland_display.clone());
        env_vars.insert(
            "XDG_CONFIG_HOME".to_string(),
            format!("{profile_dir}/config"),
        );
        env_vars.insert(
            "DBUS_SESSION_BUS_ADDRESS".to_string(),
            format!("unix:path={xdg_runtime_dir}/bus"),
        );
        // Ensure GTK/Qt/Electron apps prefer the nested Wayland display.
        env_vars.insert("GDK_BACKEND".to_string(), "wayland,x11".to_string());
        env_vars.insert("QT_QPA_PLATFORM".to_string(), "wayland;xcb".to_string());

        let app_kind = Self::classify_app(app_id, app_executable);
        let mut launch_args = vec!["--".to_string(), app_executable.to_string()];

        match app_kind {
            SingleInstanceAppKind::VsCode | SingleInstanceAppKind::Chromium => {
                launch_args.push(format!("--user-data-dir={profile_dir}/user-data"));
            }
            SingleInstanceAppKind::Firefox => {
                launch_args.push("--profile".to_string());
                launch_args.push(format!("{profile_dir}/firefox-profile"));
                launch_args.push("--no-remote".to_string());
            }
            SingleInstanceAppKind::GtkApplication => {
                env_vars.insert("GAPPLICATION_ISOLATED".to_string(), "1".to_string());
            }
            SingleInstanceAppKind::Generic => {}
        }

        launch_args.extend(extra_args.iter().cloned());

        NestedWaylandLaunchPlan {
            compositor_cmd,
            compositor_args,
            xwayland_enabled: true,
            xdg_runtime_dir,
            wayland_display,
            dbus_run_session: true,
            env_vars,
            launch_cmd: "dbus-run-session".to_string(),
            launch_args,
        }
    }
}

fn sanitize_session_token(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if filtered.is_empty() {
        "default".to_string()
    } else {
        filtered
    }
}

/// Routing result produced by [`MacOsSessionAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsSessionRouting {
    /// Ownership mode selected for the session.
    pub ownership_mode: SessionOwnershipMode,
    /// Whether explicit focus arbitration is required on the shared Aqua seat.
    pub requires_focus_arbitration: bool,
    /// Capability status reported for independent graphical sessions (always `Limited`).
    pub independent_support: CapabilitySupport,
}

/// macOS Seamless Apps session boundary adapter.
///
/// Enforces macOS 14.2+ runtime gating for Seamless Apps (keeping Desktop functional on 13.0+),
/// reports independent sessions as [`CapabilitySupport::Limited`], and never fakes isolation
/// with `CGVirtualDisplay`.
#[derive(Debug, Clone)]
pub struct MacOsSessionAdapter {
    capabilities: HostCapabilityMatrix,
}

impl MacOsSessionAdapter {
    /// Creates a macOS session adapter for the given OS version (`major.minor`).
    #[must_use]
    pub fn new(major: u32, minor: u32) -> Self {
        Self {
            capabilities: HostCapabilityMatrix::macos(major, minor),
        }
    }

    /// Returns the computed [`HostCapabilityMatrix`].
    #[must_use]
    pub const fn capabilities(&self) -> &HostCapabilityMatrix {
        &self.capabilities
    }

    /// Explicitly confirms that `CGVirtualDisplay` is NEVER used as fake session isolation.
    #[must_use]
    pub const fn uses_cg_virtual_display_as_isolation(&self) -> bool {
        false
    }

    /// Returns `true` when Desktop hosting is available (macOS 13.0+).
    #[must_use]
    pub const fn desktop_supported(&self) -> bool {
        self.capabilities.desktop_host_supported()
    }

    /// Returns `true` when Seamless Apps hosting is available (macOS 14.2+).
    #[must_use]
    pub const fn apps_supported(&self) -> bool {
        self.capabilities.apps_host_supported()
    }

    /// Routes a Seamless Apps session request safely on macOS.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::UnsupportedOsVersion`] on macOS `< 14.2`, or
    /// [`SessionError::IndependentSessionUnavailable`] if `require_independent` is `true`
    /// (preventing silent downgrade to shared mirror).
    pub fn route_session(
        &self,
        require_independent: bool,
    ) -> Result<MacOsSessionRouting, SessionError> {
        if !self.apps_supported() {
            return Err(SessionError::UnsupportedOsVersion {
                current: self.capabilities.os_version,
                required: OsVersion::new(14, 2, 0),
                message: LocalizedMessage::new(
                    "macOS Seamless Apps host requires macOS 14.2 or newer; Desktop mode remains supported on macOS 13.0+.",
                    "Host Seamless Apps na macOS wymaga wersji 14.2 lub nowszej; tryb pulpitu działa od macOS 13.0+.",
                ),
            });
        }

        if require_independent {
            if let CapabilitySupport::Limited {
                reason_en,
                reason_pl,
            } = &self.capabilities.independent_sessions
            {
                return Err(SessionError::IndependentSessionUnavailable(
                    LocalizedMessage::new(reason_en.clone(), reason_pl.clone()),
                ));
            }
        }

        Ok(MacOsSessionRouting {
            ownership_mode: SessionOwnershipMode::SharedMirror,
            requires_focus_arbitration: true,
            independent_support: self.capabilities.independent_sessions.clone(),
        })
    }
}

/// Strategy available for attaching to an already-running window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExistingWindowAttachMode {
    /// Window can be moved cleanly into an independent session.
    Move,
    /// Window is mirrored in place with explicit focus/control arbitration.
    Mirror,
    /// Existing window attachment is unsupported on this host.
    Unsupported,
}

/// Arbitrates existing-window attachment, deliberate controller handoffs, and detached
/// session retention with background FPS throttling caps.
#[derive(Debug, Clone, Default)]
pub struct MirrorControlArbiter {
    /// Maximum background FPS cap allowed for detached retained sessions.
    max_detached_fps_cap: u32,
}

impl MirrorControlArbiter {
    /// Creates a new [`MirrorControlArbiter`] with a default detached cap of 5 FPS.
    #[must_use]
    pub const fn new(max_detached_fps_cap: u32) -> Self {
        let cap = if max_detached_fps_cap == 0 {
            1
        } else {
            max_detached_fps_cap
        };
        Self {
            max_detached_fps_cap: cap,
        }
    }

    /// Determines how an already-running window can be attached on the given host.
    #[must_use]
    pub fn evaluate_existing_window_attach(
        &self,
        matrix: &HostCapabilityMatrix,
    ) -> ExistingWindowAttachMode {
        if !matrix.apps_host_supported() {
            return ExistingWindowAttachMode::Unsupported;
        }
        if matrix.existing_window_move.is_supported() {
            ExistingWindowAttachMode::Move
        } else if matrix.window_capture.is_supported() {
            ExistingWindowAttachMode::Mirror
        } else {
            ExistingWindowAttachMode::Unsupported
        }
    }

    /// Initiates a deliberate controller handoff request without transferring control yet.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SessionNotFound`] if the session does not exist.
    pub fn request_handoff(
        &self,
        provider: &mut SessionProviderCore,
        session_id: &str,
        target_controller_id: impl Into<String>,
    ) -> Result<(), SessionError> {
        let session = provider
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        session.pending_handoff_to = Some(target_controller_id.into());
        Ok(())
    }

    /// Resolves a pending controller handoff.
    ///
    /// When `approved` is `false`, the original controller is strictly preserved and
    /// [`SessionError::HandoffDenied`] is returned.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SessionNotFound`] or [`SessionError::HandoffDenied`].
    pub fn resolve_handoff(
        &self,
        provider: &mut SessionProviderCore,
        session_id: &str,
        approved: bool,
    ) -> Result<String, SessionError> {
        let session = provider
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        let Some(target) = session.pending_handoff_to.take() else {
            return Ok(session.active_controller_id.clone());
        };
        if approved {
            session.active_controller_id = target.clone();
            Ok(target)
        } else {
            Err(SessionError::HandoffDenied {
                session_id: session_id.to_string(),
                preserved_controller: session.active_controller_id.clone(),
            })
        }
    }

    /// Detaches a session while retaining it until `now_ms + retention_ms`, throttling
    /// background rendering to `requested_bg_fps.clamp(1, self.max_detached_fps_cap)`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SessionNotFound`] if the session does not exist.
    pub fn detach_with_retention(
        &self,
        provider: &mut SessionProviderCore,
        session_id: &str,
        now_ms: u64,
        retention_ms: u64,
        requested_bg_fps: u32,
    ) -> Result<u32, SessionError> {
        let session = provider
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        let clamped_fps = requested_bg_fps.clamp(1, self.max_detached_fps_cap);
        session.detached = true;
        session.render_fps_cap = clamped_fps;
        session.retained_until_ms = Some(now_ms.saturating_add(retention_ms));
        Ok(clamped_fps)
    }
}
