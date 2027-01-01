//! Portable platform contracts, opaque identifiers, host capability matrices, and adapter traits.

use std::fmt;

/// Opaque identifier for a remote application window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(pub u64);

impl fmt::Display for SurfaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "surface:{}", self.0)
    }
}

/// Monotonic generation counter for a window identity across recreate or recycle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct WindowGeneration(pub u32);

impl WindowGeneration {
    /// Returns the next monotonic generation value.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for WindowGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wgen:{}", self.0)
    }
}

/// Monotonic epoch identifying a host-authoritative window geometry state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct GeometryEpoch(pub u32);

impl GeometryEpoch {
    /// Returns the next monotonic geometry epoch.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for GeometryEpoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "geo:{}", self.0)
    }
}

/// Monotonic focus generation counter used to prevent cross-window input TOCTOU leaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FocusGeneration(pub u64);

impl FocusGeneration {
    /// Returns the next monotonic focus generation.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for FocusGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fgen:{}", self.0)
    }
}

/// Bilingual English and Polish user-facing message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalizedMessage {
    /// English localization text.
    pub en: String,
    /// Polish localization text.
    pub pl: String,
}

impl LocalizedMessage {
    /// Creates a new bilingual English and Polish message.
    #[must_use]
    pub fn new(en: impl Into<String>, pl: impl Into<String>) -> Self {
        Self {
            en: en.into(),
            pl: pl.into(),
        }
    }
}

/// Support level for an individual host capability.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CapabilitySupport {
    /// Capability is natively supported on this host without additional setup.
    Supported,
    /// Capability requires an optional helper component or OS integration module.
    OptionalHelper {
        /// Human-readable name of the optional helper component.
        name: String,
    },
    /// Capability is unavailable or restricted on this host with bilingual explanations.
    Limited {
        /// English explanation of the platform limitation.
        reason_en: String,
        /// Polish explanation of the platform limitation.
        reason_pl: String,
    },
}

impl CapabilitySupport {
    /// Convenience constructor for [`CapabilitySupport::OptionalHelper`].
    #[must_use]
    pub fn optional_helper(name: impl Into<String>) -> Self {
        Self::OptionalHelper { name: name.into() }
    }

    /// Convenience constructor for [`CapabilitySupport::Limited`].
    #[must_use]
    pub fn limited(reason_en: impl Into<String>, reason_pl: impl Into<String>) -> Self {
        Self::Limited {
            reason_en: reason_en.into(),
            reason_pl: reason_pl.into(),
        }
    }

    /// Returns `true` when the capability is directly supported.
    #[must_use]
    pub const fn is_supported(&self) -> bool {
        matches!(self, Self::Supported)
    }

    /// Returns `true` when the capability is directly supported or enabled via an optional helper.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Supported | Self::OptionalHelper { .. })
    }

    /// Returns `true` when the capability is limited or unavailable.
    #[must_use]
    pub const fn is_limited(&self) -> bool {
        matches!(self, Self::Limited { .. })
    }
}

/// Ownership isolation mode for a hosted Seamless Apps graphical session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionOwnershipMode {
    /// Applications run inside an isolated graphical session separate from the physical desktop.
    Independent,
    /// Applications share the physical user desktop seat and rely on explicit focus arbitration.
    SharedMirror,
    /// Host cannot provide Seamless Apps session hosting.
    Unsupported,
}

/// Host operating system family targeted by the Seamless Apps contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOsFamily {
    /// Apple macOS host.
    MacOs,
    /// Linux host running GNOME/Wayland (with nested Wayland session support).
    LinuxWayland,
    /// Planned Windows host contract for future portability.
    WindowsPlanned,
}

/// Semantic operating system version triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OsVersion {
    /// Major OS version number.
    pub major: u32,
    /// Minor OS version number.
    pub minor: u32,
    /// Patch OS version number.
    pub patch: u32,
}

impl OsVersion {
    /// Creates an [`OsVersion`] with patch set to `0`.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Returns `true` if `self` is greater than or equal to `major.minor`.
    #[must_use]
    pub const fn at_least(self, major: u32, minor: u32) -> bool {
        self.major > major || (self.major == major && self.minor >= minor)
    }
}

impl fmt::Display for OsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Complete capability matrix describing what a Seamless Apps host supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCapabilityMatrix {
    /// Operating system family of the host.
    pub os_family: HostOsFamily,
    /// Detected operating system version.
    pub os_version: OsVersion,
    /// Per-window video capture capability.
    pub window_capture: CapabilitySupport,
    /// Input injection into the shared physical desktop seat.
    pub shared_seat_input: CapabilitySupport,
    /// Input injection isolated from the physical desktop seat.
    pub isolated_seat_input: CapabilitySupport,
    /// Per-monitor fractional display scaling support.
    pub per_monitor_fractional_scale: CapabilitySupport,
    /// Cross-platform normalized file transfer path handling.
    pub normalized_transfer_path: CapabilitySupport,
    /// Enumeration of already-running user windows.
    pub existing_window_enumerate: CapabilitySupport,
    /// Moving an existing window to an independent session or target position.
    pub existing_window_move: CapabilitySupport,
    /// Resizing an existing window programmatically.
    pub existing_window_resize: CapabilitySupport,
    /// Hosting independent user graphical sessions without disturbing the physical monitor.
    pub independent_sessions: CapabilitySupport,
    /// Session-scoped isolated clipboard separate from the physical seat clipboard.
    pub isolated_clipboard: CapabilitySupport,
    /// Distinct per-window Dock or taskbar identity on the viewer/host.
    pub per_window_dock_identity: CapabilitySupport,
    /// Per-application audio capture support.
    pub app_audio_capture: CapabilitySupport,
    /// Virtual microphone forwarding into remote apps.
    pub virtual_mic: CapabilitySupport,
    /// Virtual camera forwarding into remote apps.
    pub virtual_camera: CapabilitySupport,
    /// Virtual gamepad / controller injection.
    pub virtual_gamepad: CapabilitySupport,
    /// Scoped USB device forwarding.
    pub usb_forwarding: CapabilitySupport,
    /// Scoped remote notification forwarding.
    pub remote_notifications: CapabilitySupport,
    /// Unprivileged remote unlock of a locked host desktop.
    pub remote_unlock: CapabilitySupport,
    /// Scoped shared folder mount support.
    pub shared_folder_mount: CapabilitySupport,
}

impl HostCapabilityMatrix {
    /// Constructs the capability matrix for an Ubuntu GNOME Wayland host.
    #[must_use]
    pub fn ubuntu_gnome_wayland() -> Self {
        Self {
            os_family: HostOsFamily::LinuxWayland,
            os_version: OsVersion::new(24, 4, 0),
            window_capture: CapabilitySupport::Supported,
            shared_seat_input: CapabilitySupport::Supported,
            isolated_seat_input: CapabilitySupport::Supported,
            per_monitor_fractional_scale: CapabilitySupport::Supported,
            normalized_transfer_path: CapabilitySupport::Supported,
            existing_window_enumerate: CapabilitySupport::Supported,
            existing_window_move: CapabilitySupport::limited(
                "Existing Wayland windows cannot be migrated across compositors without restart; mirror attachment is used instead.",
                "Istniejących okien Wayland nie można przenieść między kompozytorami bez ponownego uruchomienia; używane jest podpięcie w trybie lustra.",
            ),
            existing_window_resize: CapabilitySupport::Supported,
            independent_sessions: CapabilitySupport::Supported,
            isolated_clipboard: CapabilitySupport::Supported,
            per_window_dock_identity: CapabilitySupport::Supported,
            app_audio_capture: CapabilitySupport::Supported,
            virtual_mic: CapabilitySupport::optional_helper("pipewire-virtual-source"),
            virtual_camera: CapabilitySupport::optional_helper("v4l2loopback"),
            virtual_gamepad: CapabilitySupport::optional_helper("uinput"),
            usb_forwarding: CapabilitySupport::limited(
                "USB forwarding requires privileged usbip kernel modules and is disabled by default.",
                "Przekierowanie USB wymaga uprzywilejowanych modułów jądra usbip i jest domyślnie wyłączone.",
            ),
            remote_notifications: CapabilitySupport::Supported,
            remote_unlock: CapabilitySupport::limited(
                "GNOME Wayland lock screen cannot be unlocked by an unprivileged user service.",
                "Ekranu blokady GNOME Wayland nie można odblokować z nieuprzywilejowanej usługi użytkownika.",
            ),
            shared_folder_mount: CapabilitySupport::optional_helper("fuse-scoped-mount"),
        }
    }

    /// Constructs the capability matrix for a macOS host at `major.minor`.
    ///
    /// Seamless Apps hosting is runtime-gated on macOS 14.2+ (ScreenCaptureKit per-window
    /// capture and process audio taps), while Desktop hosting remains supported on macOS 13.0+.
    #[must_use]
    pub fn macos(major: u32, minor: u32) -> Self {
        let version = OsVersion::new(major, minor, 0);
        let apps_supported = version.at_least(14, 2);

        let window_capture = if apps_supported {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::limited(
                "Seamless Apps window capture requires macOS 14.2 or newer (Desktop hosting remains available on macOS 13.0+).",
                "Przechwytywanie okien Seamless Apps wymaga systemu macOS 14.2 lub nowszego (pulpit zdalny działa od macOS 13.0+).",
            )
        };

        let app_audio_capture = if apps_supported {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::limited(
                "Per-app audio capture requires macOS 14.2 or newer.",
                "Przechwytywanie dźwięku pojedynczych aplikacji wymaga systemu macOS 14.2 lub nowszego.",
            )
        };

        let existing_window_enumerate = if apps_supported {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::limited(
                "Seamless Apps window enumeration requires macOS 14.2 or newer.",
                "Wykrywanie okien Seamless Apps wymaga systemu macOS 14.2 lub nowszego.",
            )
        };

        let existing_window_resize = if apps_supported {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::limited(
                "Seamless Apps window resizing requires macOS 14.2 or newer.",
                "Zmiana rozmiaru okien Seamless Apps wymaga systemu macOS 14.2 lub nowszego.",
            )
        };

        Self {
            os_family: HostOsFamily::MacOs,
            os_version: version,
            window_capture,
            shared_seat_input: CapabilitySupport::Supported,
            isolated_seat_input: CapabilitySupport::limited(
                "macOS exposes a single shared Aqua input seat for the signed-in user.",
                "System macOS udostępnia jedną współdzieloną sesję wejścia Aqua dla zalogowanego użytkownika.",
            ),
            per_monitor_fractional_scale: CapabilitySupport::Supported,
            normalized_transfer_path: CapabilitySupport::Supported,
            existing_window_enumerate,
            existing_window_move: CapabilitySupport::limited(
                "macOS does not support moving existing windows into an isolated background Aqua session; mirror mode is used instead.",
                "macOS nie obsługuje przenoszenia istniejących okien do odizolowanej sesji Aqua; używany jest tryb lustra.",
            ),
            existing_window_resize,
            independent_sessions: CapabilitySupport::limited(
                "macOS has no public API for independent same-user Aqua graphical sessions.",
                "System macOS nie udostępnia publicznego API dla niezależnych sesji graficznych Aqua tego samego użytkownika.",
            ),
            isolated_clipboard: CapabilitySupport::limited(
                "macOS pasteboard is shared across the active Aqua login session.",
                "Schowek systemu macOS jest współdzielony w ramach aktywnej sesji Aqua.",
            ),
            per_window_dock_identity: CapabilitySupport::Supported,
            app_audio_capture,
            virtual_mic: CapabilitySupport::optional_helper("coreaudio-virtual-driver"),
            virtual_camera: CapabilitySupport::optional_helper("cmio-camera-extension"),
            virtual_gamepad: CapabilitySupport::limited(
                "macOS does not provide an unprivileged virtual HID gamepad driver without DriverKit approval.",
                "System macOS nie udostępnia nieuprzywilejowanego sterownika wirtualnego kontrolera bez rozszerzenia DriverKit.",
            ),
            usb_forwarding: CapabilitySupport::limited(
                "USB forwarding on macOS requires a notarized DriverKit extension and is unsupported.",
                "Przekierowanie USB w systemie macOS wymaga rozszerzenia DriverKit i nie jest obsługiwane.",
            ),
            remote_notifications: CapabilitySupport::limited(
                "macOS does not expose a public API to intercept third-party Notification Center alerts.",
                "System macOS nie udostępnia publicznego API do przechwytywania powiadomień innych aplikacji.",
            ),
            remote_unlock: CapabilitySupport::limited(
                "macOS loginwindow cannot be unlocked programmatically by an unprivileged app.",
                "Ekranu logowania macOS loginwindow nie można odblokować programowo z poziomu nieuprzywilejowanej aplikacji.",
            ),
            shared_folder_mount: CapabilitySupport::optional_helper("fileprovider-scoped-share"),
        }
    }

    /// Constructs the planned Windows paper contract matrix for portability checks.
    #[must_use]
    pub fn windows_planned() -> Self {
        Self {
            os_family: HostOsFamily::WindowsPlanned,
            os_version: OsVersion::new(10, 0, 22621),
            window_capture: CapabilitySupport::limited(
                "Windows Seamless Apps host adapter is planned and not yet implemented.",
                "Adapter hosta Windows Seamless Apps jest planowany i nie został jeszcze zaimplementowany.",
            ),
            shared_seat_input: CapabilitySupport::limited(
                "Windows input adapter is planned.",
                "Adapter wejścia Windows jest planowany.",
            ),
            isolated_seat_input: CapabilitySupport::limited(
                "Windows isolated session input is planned.",
                "Izolowane wejście sesji Windows jest planowane.",
            ),
            per_monitor_fractional_scale: CapabilitySupport::Supported,
            normalized_transfer_path: CapabilitySupport::Supported,
            existing_window_enumerate: CapabilitySupport::limited(
                "Windows window enumeration adapter is planned.",
                "Adapter wykrywania okien Windows jest planowany.",
            ),
            existing_window_move: CapabilitySupport::limited(
                "Windows window migration adapter is planned.",
                "Adapter przenoszenia okien Windows jest planowany.",
            ),
            existing_window_resize: CapabilitySupport::limited(
                "Windows window resize adapter is planned.",
                "Adapter zmiany rozmiaru okien Windows jest planowany.",
            ),
            independent_sessions: CapabilitySupport::limited(
                "Windows independent session hosting is planned.",
                "Niezależne sesje Windows są planowane.",
            ),
            isolated_clipboard: CapabilitySupport::limited(
                "Windows isolated clipboard is planned.",
                "Izolowany schowek Windows jest planowany.",
            ),
            per_window_dock_identity: CapabilitySupport::Supported,
            app_audio_capture: CapabilitySupport::limited(
                "Windows per-process audio loopback adapter is planned.",
                "Przechwytywanie dźwięku procesu Windows jest planowane.",
            ),
            virtual_mic: CapabilitySupport::limited(
                "Windows virtual microphone adapter is planned.",
                "Wirtualny mikrofon Windows jest planowany.",
            ),
            virtual_camera: CapabilitySupport::limited(
                "Windows virtual camera adapter is planned.",
                "Wirtualna kamera Windows jest planowana.",
            ),
            virtual_gamepad: CapabilitySupport::limited(
                "Windows virtual gamepad adapter is planned.",
                "Wirtualny kontroler Windows jest planowany.",
            ),
            usb_forwarding: CapabilitySupport::limited(
                "Windows USB forwarding is planned.",
                "Przekierowanie USB Windows jest planowane.",
            ),
            remote_notifications: CapabilitySupport::limited(
                "Windows notification forwarding is planned.",
                "Przekierowanie powiadomień Windows jest planowane.",
            ),
            remote_unlock: CapabilitySupport::limited(
                "Windows lock screen unlock is not supported by unprivileged user services.",
                "Odblokowanie ekranu blokady Windows nie jest obsługiwane przez nieuprzywilejowane usługi użytkownika.",
            ),
            shared_folder_mount: CapabilitySupport::limited(
                "Windows shared folder mount is planned.",
                "Montowanie współdzielonych folderów Windows jest planowane.",
            ),
        }
    }

    /// Returns `true` when Seamless Apps hosting is supported on this host.
    #[must_use]
    pub const fn apps_host_supported(&self) -> bool {
        match self.os_family {
            HostOsFamily::LinuxWayland => self.window_capture.is_supported(),
            HostOsFamily::MacOs => {
                self.os_version.at_least(14, 2) && self.window_capture.is_supported()
            }
            HostOsFamily::WindowsPlanned => false,
        }
    }

    /// Returns `true` when Desktop hosting is supported on this host.
    #[must_use]
    pub const fn desktop_host_supported(&self) -> bool {
        match self.os_family {
            HostOsFamily::LinuxWayland => true,
            HostOsFamily::MacOs => self.os_version.at_least(13, 0),
            HostOsFamily::WindowsPlanned => false,
        }
    }

    /// Returns the strongest [`SessionOwnershipMode`] supported by this host.
    #[must_use]
    pub const fn default_session_ownership(&self) -> SessionOwnershipMode {
        if !self.apps_host_supported() {
            return SessionOwnershipMode::Unsupported;
        }
        if self.independent_sessions.is_supported() {
            SessionOwnershipMode::Independent
        } else if self.shared_seat_input.is_supported() {
            SessionOwnershipMode::SharedMirror
        } else {
            SessionOwnershipMode::Unsupported
        }
    }
}

/// Rectangular window bounds in logical screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowBounds {
    /// Horizontal origin in logical pixels.
    pub x: i32,
    /// Vertical origin in logical pixels.
    pub y: i32,
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
}

/// Record returned by an [`AppDiscoveryAdapter`] during host application scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAppRecord {
    /// Stable platform application identifier (bundle ID or desktop entry ID).
    pub app_id: String,
    /// Display name of the application.
    pub name: String,
    /// Host device identifier where the application resides.
    pub host_device_id: String,
    /// Canonical launch command or executable path.
    pub launch_command: String,
    /// Deterministic SHA-256 hex digest of icon metadata or payload.
    pub icon_hash: String,
    /// Host operating system family.
    pub os_kind: HostOsFamily,
}

/// Request specification for starting a graphical session through [`SessionProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartSpec {
    /// Owner identifier bound to the session.
    pub owner_id: String,
    /// Viewer device identifier initiating the session.
    pub device_id: String,
    /// Desired session ownership mode.
    pub requested_mode: SessionOwnershipMode,
    /// Optional application identifier to launch inside the session.
    pub initial_app_id: Option<String>,
}

/// Summary descriptor for a running graphical session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDescriptor {
    /// Unique identifier for the session.
    pub session_id: String,
    /// Owner identifier bound to this session.
    pub owner_id: String,
    /// Active ownership isolation mode.
    pub ownership_mode: SessionOwnershipMode,
}

/// Lightweight metadata describing a live host window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWindowInfo {
    /// Opaque window surface identifier.
    pub surface_id: SurfaceId,
    /// Monotonic generation of this window instance.
    pub generation: WindowGeneration,
    /// Application identifier owning the window.
    pub app_id: String,
    /// Window title string.
    pub title: String,
    /// Host process identifier.
    pub process_id: u32,
    /// Current logical window bounds.
    pub bounds: WindowBounds,
}

/// Errors returned by portable platform adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    /// The platform does not support the requested operation.
    Unsupported(LocalizedMessage),
    /// The requested surface or session could not be found.
    NotFound(String),
    /// The caller lacks permission to perform the operation.
    PermissionDenied(String),
    /// Underlying platform execution failed.
    PlatformFailure(String),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "unsupported: {}", msg.en),
            Self::NotFound(item) => write!(f, "not found: {item}"),
            Self::PermissionDenied(reason) => write!(f, "permission denied: {reason}"),
            Self::PlatformFailure(reason) => write!(f, "platform failure: {reason}"),
        }
    }
}

impl std::error::Error for AdapterError {}

/// Portable contract for discovering launchable applications on a host.
pub trait AppDiscoveryAdapter {
    /// Discovers launchable applications installed on `host_device_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if discovery is unsupported or cannot read host metadata.
    fn discover_apps(&self, host_device_id: &str)
        -> Result<Vec<DiscoveredAppRecord>, AdapterError>;
}

/// Portable contract for starting, stopping, and listing hosted graphical sessions.
pub trait SessionProvider {
    /// Returns the ownership isolation mode implemented by this provider.
    fn ownership_mode(&self) -> SessionOwnershipMode;

    /// Starts a new graphical session according to `spec`.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if the requested ownership mode is unavailable or fails to start.
    fn start_session(&mut self, spec: &SessionStartSpec)
        -> Result<SessionDescriptor, AdapterError>;

    /// Stops and cleans up the session identified by `session_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if the session does not exist or cannot be stopped.
    fn stop_session(&mut self, session_id: &str) -> Result<(), AdapterError>;

    /// Lists all active sessions currently managed by this provider.
    fn list_sessions(&self) -> Vec<SessionDescriptor>;
}

/// Portable contract for enumerating and controlling remote application windows.
pub trait WindowControlAdapter {
    /// Enumerates live windows visible to the adapter.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if enumeration is unsupported or denied.
    fn enumerate_windows(&self) -> Result<Vec<LiveWindowInfo>, AdapterError>;

    /// Moves the specified window to `(x, y)` in logical coordinates.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if moving windows is unsupported or the surface does not exist.
    fn move_window(&mut self, surface_id: SurfaceId, x: i32, y: i32) -> Result<(), AdapterError>;

    /// Resizes the specified window to `(width, height)` in logical pixels.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if resizing is unsupported or the surface does not exist.
    fn resize_window(
        &mut self,
        surface_id: SurfaceId,
        width: u32,
        height: u32,
    ) -> Result<(), AdapterError>;

    /// Focuses the specified window.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if focusing fails or the surface does not exist.
    fn focus_window(&mut self, surface_id: SurfaceId) -> Result<(), AdapterError>;

    /// Requests a targeted close for the specified window only.
    ///
    /// # Errors
    ///
    /// Returns [`AdapterError`] if targeted close is unsupported or the surface does not exist.
    fn close_window(&mut self, surface_id: SurfaceId) -> Result<(), AdapterError>;
}
