//! Per-topology monitor layout persistence, opt-in OS launcher shortcut publishing,
//! session-scoped URL routing, and redacted scoped notification routing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sha2::{Digest, Sha256};

use crate::contracts::{CapabilitySupport, HostCapabilityMatrix, SurfaceId, WindowBounds};

/// Description of a physical or virtual monitor including its usable work area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorRect {
    /// Stable monitor identifier.
    pub id: String,
    /// Full display horizontal origin.
    pub x: i32,
    /// Full display vertical origin.
    pub y: i32,
    /// Full display width in logical pixels.
    pub width: u32,
    /// Full display height in logical pixels.
    pub height: u32,
    /// Usable work-area horizontal origin (excluding dock/menubar/taskbar).
    pub work_x: i32,
    /// Usable work-area vertical origin.
    pub work_y: i32,
    /// Usable work-area width in logical pixels.
    pub work_width: u32,
    /// Usable work-area height in logical pixels.
    pub work_height: u32,
    /// Display scale factor percentage (e.g. `100`, `125`, `200`).
    pub scale_factor_pct: u32,
}

/// Snapshot of connected viewer monitors used to compute a deterministic topology signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorTopology {
    /// Connected monitors.
    pub monitors: Vec<MonitorRect>,
}

impl MonitorTopology {
    /// Computes a deterministic SHA-256 signature for this monitor arrangement.
    #[must_use]
    pub fn signature(&self) -> String {
        let mut sorted: Vec<&MonitorRect> = self.monitors.iter().collect();
        sorted.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.x.cmp(&b.x)));

        let mut hasher = Sha256::new();
        for m in sorted {
            hasher.update(
                format!(
                    "{}:{},{},{}x{}@{};",
                    m.id, m.x, m.y, m.width, m.height, m.scale_factor_pct
                )
                .as_bytes(),
            );
        }
        let digest = hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    /// Returns the monitor matching `id`, or falls back to the first connected monitor.
    #[must_use]
    pub fn find_or_primary(&self, id: &str) -> Option<&MonitorRect> {
        self.monitors
            .iter()
            .find(|m| m.id == id)
            .or_else(|| self.monitors.first())
    }
}

/// Normalized fractional tiling position on a monitor (`0..=1000` permille).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileFractions {
    /// Left fraction in permille (`0..=1000`).
    pub x_permille: u16,
    /// Top fraction in permille (`0..=1000`).
    pub y_permille: u16,
    /// Width fraction in permille (`1..=1000`).
    pub w_permille: u16,
    /// Height fraction in permille (`1..=1000`).
    pub h_permille: u16,
}

/// Window presentation state persisted independently from normal bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WindowPresentationState {
    /// Normal floating or tiled window.
    #[default]
    Normal,
    /// Minimized window.
    Minimized,
    /// Maximized window.
    Maximized,
    /// Fullscreen window.
    Fullscreen,
}

/// Saved layout record for a single window under a specific monitor topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedWindowLayout {
    /// Normal (unmaximized/unminimized) bounds preserved separately from presentation state.
    pub normal_bounds: WindowBounds,
    /// Preferred monitor identifier.
    pub monitor_id: String,
    /// Optional fractional tiling coordinates.
    pub tile_fractions: Option<TileFractions>,
    /// Last presentation state.
    pub presentation: WindowPresentationState,
}

/// Persists per-topology window layouts, remaps cleanly onto smaller displays (e.g. ultrawide
/// to laptop work area), and restores exact original bounds on return without drift.
#[derive(Debug, Clone, Default)]
pub struct MonitorLayoutStore {
    by_topology: BTreeMap<(String, String), SavedWindowLayout>,
    latest_by_window: BTreeMap<String, SavedWindowLayout>,
}

impl MonitorLayoutStore {
    /// Creates an empty [`MonitorLayoutStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Saves `layout` for `window_key` under `topology`.
    pub fn save(
        &mut self,
        topology: &MonitorTopology,
        window_key: impl Into<String>,
        layout: SavedWindowLayout,
    ) {
        let key = window_key.into();
        let sig = topology.signature();
        self.by_topology.insert((sig, key.clone()), layout.clone());
        self.latest_by_window.insert(key, layout);
    }

    /// Restores the exact saved layout for `topology` if present; otherwise remaps the latest
    /// known layout cleanly into `topology`'s work area without modifying the saved original.
    #[must_use]
    pub fn restore_for_topology(
        &self,
        topology: &MonitorTopology,
        window_key: &str,
    ) -> Option<SavedWindowLayout> {
        let sig = topology.signature();
        if let Some(exact) = self.by_topology.get(&(sig, window_key.to_string())) {
            return Some(exact.clone());
        }

        let fallback = self.latest_by_window.get(window_key)?;
        let target_monitor = topology.find_or_primary(&fallback.monitor_id)?;
        let remapped_bounds = clamp_bounds_to_work_area(fallback.normal_bounds, target_monitor);

        Some(SavedWindowLayout {
            normal_bounds: remapped_bounds,
            monitor_id: target_monitor.id.clone(),
            tile_fractions: fallback.tile_fractions,
            presentation: fallback.presentation,
        })
    }
}

fn clamp_bounds_to_work_area(bounds: WindowBounds, monitor: &MonitorRect) -> WindowBounds {
    let width = bounds.width.min(monitor.work_width).max(1);
    let height = bounds.height.min(monitor.work_height).max(1);
    let max_x = monitor
        .work_x
        .saturating_add(i32::try_from(monitor.work_width.saturating_sub(width)).unwrap_or(0));
    let max_y = monitor
        .work_y
        .saturating_add(i32::try_from(monitor.work_height.saturating_sub(height)).unwrap_or(0));
    let x = bounds.x.clamp(monitor.work_x, max_x);
    let y = bounds.y.clamp(monitor.work_y, max_y);
    WindowBounds {
        x,
        y,
        width,
        height,
    }
}

/// Indexing scope for OS launcher shortcut publishing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LauncherIndexingMode {
    /// Publish only favorited/pinned apps (default).
    #[default]
    Favorites,
    /// Publish all visible non-excluded apps.
    All,
    /// Publish only explicitly opted-in manual shortcuts.
    Manual,
}

/// Kind of target opened by an OS launcher shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LauncherTargetKind {
    /// Launch or attach to a remote application.
    App {
        /// Application identifier.
        app_id: String,
    },
    /// Open a specific project shortcut.
    Project {
        /// Application identifier.
        app_id: String,
        /// Project shortcut identifier.
        shortcut_id: String,
    },
    /// Open a remote terminal in a validated working directory.
    TerminalDir {
        /// Application identifier.
        app_id: String,
        /// Logical label for the directory shortcut.
        dir_label: String,
    },
    /// Launch an application with a named profile.
    Profile {
        /// Application identifier.
        app_id: String,
        /// Profile name.
        profile_name: String,
    },
    /// Attach directly to a live running window surface.
    ExactLiveTarget {
        /// Target surface identifier.
        surface_id: SurfaceId,
    },
}

/// Opt-in shortcut specification published to Linux `.desktop` files or macOS launcher manifests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherShortcutSpec {
    /// Unique shortcut identifier.
    pub shortcut_id: String,
    /// Host device identifier owning the remote target.
    pub host_device_id: String,
    /// User-visible shortcut display name.
    pub display_name: String,
    /// Target kind.
    pub target: LauncherTargetKind,
    /// Whether this entry is marked as a favorite.
    pub is_favorite: bool,
    /// Whether the user explicitly opted in to publishing this shortcut.
    pub opted_in: bool,
}

/// Error returned when publishing a launcher shortcut fails safety checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherPublishError {
    /// Shortcut was not opted in or is outside the active indexing mode.
    NotEligible,
    /// Shortcut contained secret-like tokens or credentials.
    SecretRejected,
}

impl fmt::Display for LauncherPublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEligible => write!(f, "shortcut is not eligible for launcher publishing"),
            Self::SecretRejected => {
                write!(f, "launcher shortcuts must never contain secrets or tokens")
            }
        }
    }
}

impl std::error::Error for LauncherPublishError {}

/// Publishes opt-in OS launcher shortcuts with zero secrets and full revocation cleanup.
#[derive(Debug, Clone)]
pub struct LauncherPublisher {
    indexing_mode: LauncherIndexingMode,
    published: BTreeMap<String, LauncherShortcutSpec>,
}

impl Default for LauncherPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherPublisher {
    /// Creates a new [`LauncherPublisher`] defaulting to [`LauncherIndexingMode::Favorites`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            indexing_mode: LauncherIndexingMode::Favorites,
            published: BTreeMap::new(),
        }
    }

    /// Returns the active [`LauncherIndexingMode`].
    #[must_use]
    pub const fn indexing_mode(&self) -> LauncherIndexingMode {
        self.indexing_mode
    }

    /// Sets the active [`LauncherIndexingMode`].
    pub fn set_indexing_mode(&mut self, mode: LauncherIndexingMode) {
        self.indexing_mode = mode;
    }

    /// Publishes an opt-in shortcut after verifying indexing eligibility and zero-secret rules.
    ///
    /// # Errors
    ///
    /// Returns [`LauncherPublishError`] if not eligible or if secrets are detected.
    pub fn publish(&mut self, spec: LauncherShortcutSpec) -> Result<(), LauncherPublishError> {
        if !spec.opted_in {
            return Err(LauncherPublishError::NotEligible);
        }
        if self.indexing_mode == LauncherIndexingMode::Favorites && !spec.is_favorite {
            return Err(LauncherPublishError::NotEligible);
        }
        if contains_secret_pattern(&spec.display_name)
            || contains_secret_pattern(&spec.shortcut_id)
            || contains_secret_pattern(&spec.host_device_id)
        {
            return Err(LauncherPublishError::SecretRejected);
        }
        if let LauncherTargetKind::Profile { profile_name, .. } = &spec.target {
            if contains_secret_pattern(profile_name) {
                return Err(LauncherPublishError::SecretRejected);
            }
        }
        self.published.insert(spec.shortcut_id.clone(), spec);
        Ok(())
    }

    /// Generates a valid Linux `.desktop` entry for a published shortcut (never embedding secrets).
    #[must_use]
    pub fn render_linux_desktop_entry(&self, shortcut_id: &str) -> Option<String> {
        let spec = self.published.get(shortcut_id)?;
        let target_arg = format_target_arg(&spec.target);
        Some(format!(
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nExec=quickmote launch --host {} {}\nTerminal=false\nX-Quickmote-Managed=true\nX-Quickmote-Shortcut-Id={}\n",
            sanitize_desktop_value(&spec.display_name),
            sanitize_desktop_value(&spec.host_device_id),
            target_arg,
            sanitize_desktop_value(&spec.shortcut_id),
        ))
    }

    /// Generates a macOS launcher manifest JSON object for a published shortcut.
    #[must_use]
    pub fn render_macos_manifest(&self, shortcut_id: &str) -> Option<String> {
        let spec = self.published.get(shortcut_id)?;
        let target_arg = format_target_arg(&spec.target);
        Some(format!(
            "{{\"shortcut_id\":\"{}\",\"host_device_id\":\"{}\",\"display_name\":\"{}\",\"launch_args\":\"{}\",\"managed_by\":\"quickmote\"}}",
            escape_json(&spec.shortcut_id),
            escape_json(&spec.host_device_id),
            escape_json(&spec.display_name),
            escape_json(&target_arg),
        ))
    }

    /// Removes a single published shortcut.
    pub fn remove_shortcut(&mut self, shortcut_id: &str) -> bool {
        self.published.remove(shortcut_id).is_some()
    }

    /// Removes every published shortcut associated with `host_device_id` on trust revocation.
    pub fn cleanup_host(&mut self, host_device_id: &str) -> usize {
        let before = self.published.len();
        self.published
            .retain(|_, spec| spec.host_device_id != host_device_id);
        before - self.published.len()
    }

    /// Lists all currently published shortcuts.
    #[must_use]
    pub fn list_published(&self) -> Vec<&LauncherShortcutSpec> {
        self.published.values().collect()
    }
}

fn contains_secret_pattern(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let ts_key = format!("{}-", "tskey");
    let gh_pat = format!("{}_", "ghp");
    lower.contains(&ts_key)
        || lower.contains(&gh_pat)
        || lower.contains("bearer ")
        || lower.contains("token=")
        || lower.contains("password=")
        || lower.contains("secret=")
        || lower.contains("api_key=")
}

fn sanitize_desktop_value(value: &str) -> String {
    value.replace(['\n', '\r', ';', '`', '$'], "")
}

fn escape_json(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn format_target_arg(target: &LauncherTargetKind) -> String {
    match target {
        LauncherTargetKind::App { app_id } => format!("--app {}", sanitize_desktop_value(app_id)),
        LauncherTargetKind::Project {
            app_id,
            shortcut_id,
        } => format!(
            "--app {} --project-shortcut {}",
            sanitize_desktop_value(app_id),
            sanitize_desktop_value(shortcut_id)
        ),
        LauncherTargetKind::TerminalDir { app_id, dir_label } => format!(
            "--app {} --terminal-dir {}",
            sanitize_desktop_value(app_id),
            sanitize_desktop_value(dir_label)
        ),
        LauncherTargetKind::Profile {
            app_id,
            profile_name,
        } => format!(
            "--app {} --profile {}",
            sanitize_desktop_value(app_id),
            sanitize_desktop_value(profile_name)
        ),
        LauncherTargetKind::ExactLiveTarget { surface_id } => {
            format!("--surface {}", surface_id.0)
        }
    }
}

/// Destination policy for opening URLs clicked inside a remote application.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UrlRoutingTarget {
    /// Open inside the originating remote application host's browser (default).
    OriginatingHostBrowser,
    /// Open in the local viewer's browser.
    LocalViewerBrowser,
    /// Open on a specifically named paired host.
    SpecificHost(String),
}

/// Error returned when a URL cannot be routed safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlRouteError {
    /// Scheme is unauthorized (e.g. `file://`, `javascript:`, or non-allowlisted custom scheme).
    UnauthorizedScheme(String),
    /// Routing loop was detected across hops.
    RoutingLoopDetected,
    /// URL could not be parsed cleanly.
    InvalidUrl,
}

/// Session-scoped URL router preserving `localhost` context, detecting routing loops,
/// blocking unauthorized handlers, and never altering the host's global default browser.
#[derive(Debug, Clone)]
pub struct SessionUrlRouter {
    allowed_schemes: BTreeSet<String>,
    app_overrides: BTreeMap<String, UrlRoutingTarget>,
    host_overrides: BTreeMap<String, UrlRoutingTarget>,
    domain_overrides: BTreeMap<String, UrlRoutingTarget>,
    active_hops: BTreeSet<(String, String)>,
}

impl Default for SessionUrlRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionUrlRouter {
    /// Creates a new [`SessionUrlRouter`] permitting `https`, `http`, and `mailto` by default.
    #[must_use]
    pub fn new() -> Self {
        let mut allowed_schemes = BTreeSet::new();
        allowed_schemes.insert("https".to_string());
        allowed_schemes.insert("http".to_string());
        allowed_schemes.insert("mailto".to_string());
        Self {
            allowed_schemes,
            app_overrides: BTreeMap::new(),
            host_overrides: BTreeMap::new(),
            domain_overrides: BTreeMap::new(),
            active_hops: BTreeSet::new(),
        }
    }

    /// Explicitly confirms this router never alters the host OS global default browser.
    #[must_use]
    pub const fn alters_global_default_browser(&self) -> bool {
        false
    }

    /// Sets a routing override for a specific originating application ID.
    pub fn set_app_override(&mut self, app_id: impl Into<String>, target: UrlRoutingTarget) {
        self.app_overrides.insert(app_id.into(), target);
    }

    /// Sets a routing override for a specific originating host device ID.
    pub fn set_host_override(
        &mut self,
        host_device_id: impl Into<String>,
        target: UrlRoutingTarget,
    ) {
        self.host_overrides.insert(host_device_id.into(), target);
    }

    /// Sets a routing override for a specific domain name (lowercase).
    pub fn set_domain_override(&mut self, domain: impl Into<String>, target: UrlRoutingTarget) {
        self.domain_overrides
            .insert(domain.into().to_ascii_lowercase(), target);
    }

    /// Clears active loop-detection hops after a navigation settles.
    pub fn clear_hops(&mut self) {
        self.active_hops.clear();
    }

    /// Routes `url` clicked inside `app_id` on `originating_host_id`.
    ///
    /// # Errors
    ///
    /// Returns [`UrlRouteError`] on unauthorized schemes, malformed URLs, or detected loops.
    pub fn route(
        &mut self,
        url: &str,
        originating_host_id: &str,
        app_id: &str,
    ) -> Result<UrlRoutingTarget, UrlRouteError> {
        let Some((scheme, rest)) = url.split_once(':') else {
            return Err(UrlRouteError::InvalidUrl);
        };
        let scheme_lower = scheme.to_ascii_lowercase();
        if !self.allowed_schemes.contains(&scheme_lower) {
            return Err(UrlRouteError::UnauthorizedScheme(scheme_lower));
        }

        let host = extract_url_host(&scheme_lower, rest);

        // Preserve localhost / loopback context strictly on the originating host.
        let target = if host.as_deref().is_some_and(is_loopback_host) {
            UrlRoutingTarget::OriginatingHostBrowser
        } else if let Some(domain_target) = host
            .as_deref()
            .and_then(|h| self.domain_overrides.get(&h.to_ascii_lowercase()))
        {
            domain_target.clone()
        } else if let Some(app_target) = self.app_overrides.get(app_id) {
            app_target.clone()
        } else if let Some(host_target) = self.host_overrides.get(originating_host_id) {
            host_target.clone()
        } else {
            UrlRoutingTarget::OriginatingHostBrowser
        };

        let hop_key = (url.to_string(), format!("{target:?}"));
        if !self.active_hops.insert(hop_key) {
            return Err(UrlRouteError::RoutingLoopDetected);
        }

        Ok(target)
    }
}

fn extract_url_host(scheme: &str, rest: &str) -> Option<String> {
    if scheme == "mailto" {
        return None;
    }
    let after_slashes = rest.strip_prefix("//")?;
    let authority = after_slashes.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        Some(host_port[1..end].to_string())
    } else {
        Some(host_port.split(':').next()?.to_string())
    }
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower == "127.0.0.1" || lower == "::1" || lower.ends_with(".localhost")
}

/// Incoming remote notification payload prior to policy evaluation and redaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingNotification {
    /// Host device identifier.
    pub host_device_id: String,
    /// Owning application identifier.
    pub app_id: String,
    /// Target surface to activate if the user clicks the notification.
    pub target_surface_id: SurfaceId,
    /// Deduplication key assigned by the source notification daemon.
    pub dedup_key: String,
    /// Notification title (redacted on lock screen; never persisted in history).
    pub title: String,
    /// Notification body text (redacted on lock screen; never persisted in history).
    pub body: String,
    /// Monotonic arrival timestamp in milliseconds.
    pub timestamp_ms: u64,
}

/// Delivered notification presentation sent to the viewer UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredNotification {
    /// Target window surface to activate on click.
    pub target_surface_id: SurfaceId,
    /// Display title (generic placeholder when redacted).
    pub display_title: String,
    /// Optional display body (`None` when redacted).
    pub display_body: Option<String>,
    /// Whether sensitive text was redacted due to lock screen.
    pub redacted: bool,
}

/// Result of routing a remote notification through [`ScopedNotificationRouter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationDecision {
    /// Delivered to the viewer (possibly redacted).
    Delivered(DeliveredNotification),
    /// Suppressed as a duplicate within the deduplication window.
    SuppressedDuplicate,
    /// Suppressed because Focus / Do Not Disturb mode is active.
    SuppressedDnd,
    /// Denied because the host platform reports notifications as `Limited`.
    UnsupportedHost(CapabilitySupport),
}

/// Metadata-only notification history entry storing ZERO notification body text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationHistoryMetadata {
    /// Host device identifier.
    pub host_device_id: String,
    /// Owning application identifier.
    pub app_id: String,
    /// Target window surface identifier.
    pub target_surface_id: SurfaceId,
    /// Monotonic timestamp in milliseconds.
    pub timestamp_ms: u64,
}

/// Routes scoped remote notifications with deduplication, DND suppression, lock-screen
/// redaction, safe single-window activation, and zero-body history storage.
#[derive(Debug, Clone)]
pub struct ScopedNotificationRouter {
    capability: CapabilitySupport,
    dedup_window_ms: u64,
    dnd_enabled: bool,
    screen_locked: bool,
    recent_keys: BTreeMap<(String, String, String), u64>,
    history: Vec<NotificationHistoryMetadata>,
}

impl ScopedNotificationRouter {
    /// Creates a new [`ScopedNotificationRouter`] initialized from host capabilities.
    #[must_use]
    pub fn new(matrix: &HostCapabilityMatrix, dedup_window_ms: u64) -> Self {
        Self {
            capability: matrix.remote_notifications.clone(),
            dedup_window_ms,
            dnd_enabled: false,
            screen_locked: false,
            recent_keys: BTreeMap::new(),
            history: Vec::new(),
        }
    }

    /// Returns the host's notification forwarding capability (`Limited` on macOS).
    #[must_use]
    pub const fn capability(&self) -> &CapabilitySupport {
        &self.capability
    }

    /// Enables or disables Focus / Do Not Disturb suppression.
    pub fn set_dnd(&mut self, enabled: bool) {
        self.dnd_enabled = enabled;
    }

    /// Updates lock-screen state; when locked, title and body are strictly redacted.
    pub fn set_screen_locked(&mut self, locked: bool) {
        self.screen_locked = locked;
    }

    /// Routes an [`IncomingNotification`] according to capability, deduplication, DND,
    /// and lock-screen redaction policies.
    pub fn route(&mut self, notif: &IncomingNotification) -> NotificationDecision {
        if self.capability.is_limited() {
            return NotificationDecision::UnsupportedHost(self.capability.clone());
        }

        let key = (
            notif.host_device_id.clone(),
            notif.app_id.clone(),
            notif.dedup_key.clone(),
        );
        if let Some(&prev_ts) = self.recent_keys.get(&key) {
            if notif.timestamp_ms.saturating_sub(prev_ts) <= self.dedup_window_ms {
                return NotificationDecision::SuppressedDuplicate;
            }
        }
        self.recent_keys.insert(key, notif.timestamp_ms);

        if self.dnd_enabled {
            return NotificationDecision::SuppressedDnd;
        }

        // Persist metadata ONLY — zero title or body text ever stored in history.
        self.history.push(NotificationHistoryMetadata {
            host_device_id: notif.host_device_id.clone(),
            app_id: notif.app_id.clone(),
            target_surface_id: notif.target_surface_id,
            timestamp_ms: notif.timestamp_ms,
        });

        if self.screen_locked {
            NotificationDecision::Delivered(DeliveredNotification {
                target_surface_id: notif.target_surface_id,
                display_title: "Remote notification".to_string(),
                display_body: None,
                redacted: true,
            })
        } else {
            NotificationDecision::Delivered(DeliveredNotification {
                target_surface_id: notif.target_surface_id,
                display_title: notif.title.clone(),
                display_body: Some(notif.body.clone()),
                redacted: false,
            })
        }
    }

    /// Returns the single target [`SurfaceId`] to activate when clicking a history entry,
    /// never exposing unrelated windows.
    #[must_use]
    pub fn activation_target(&self, index: usize) -> Option<SurfaceId> {
        self.history.get(index).map(|m| m.target_surface_id)
    }

    /// Returns metadata-only notification history.
    #[must_use]
    pub fn history(&self) -> &[NotificationHistoryMetadata] {
        &self.history
    }
}
