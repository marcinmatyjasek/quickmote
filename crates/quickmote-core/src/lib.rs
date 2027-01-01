//! Quickmote core library: persistent/portable device identity,
//! single-use pairing codes, trust store and per-device permissions, Tailscale peer
//! discovery, client auto-reconnection, host state snapshot/restoration, bidirectional
//! text clipboard synchronization, and performance/resource evaluation.

pub mod access_policy;
pub mod clipboard;
pub mod discovery;
pub mod error;
pub mod host_state;
pub mod identity;
pub mod pairing;
pub mod reconnect;
pub mod resources;
pub mod trust;

pub use access_policy::{
    AccessCapabilities, AccessCapability, AuthorizedSessionV2, DeviceCollectionKind, DeviceGroup,
    DisconnectOutcome, FileAccessPolicyStore, GrantDuration, InMemoryAccessPolicyStore,
    PeerAccessPolicy, PermissionPreset, PersonRecord, RequestedSessionKind, Role,
    SharedFolderGrant, ACCESS_POLICY_SCHEMA_VERSION,
};
pub use clipboard::{
    ClipboardBackend, ClipboardSyncEngine, FakeClipboardBackend, OutboundClipboardUpdate,
    SystemClipboardBackend, MAX_CLIPBOARD_SYNC_BYTES,
};
pub use discovery::{parse_tailscale_status_json, CatalogEntry, DeviceCatalog, TailscalePeer};
pub use error::MvpError;
pub use host_state::{
    DisplayLayoutSnapshot, DisplayMode, FakeHostLockMonitor, FakeHostStateBackend,
    HostLifecycleManager, HostLockMonitor, HostRestoreSettings, HostSessionLockState,
    HostStateBackend, PreSessionState, RestoreOutcome, RestoreTrigger, SafeRelockGuard,
    DEFAULT_RESTORE_GRACE_WINDOW,
};
pub use identity::{
    default_config_dir, load_existing_identity, load_or_create_identity, resolve_config_dir,
    DeviceFingerprint, DeviceIdentity, StorageMode,
};
pub use pairing::{
    derive_confirmation_code, format_qr_payload, parse_qr_payload, PairingChallenge, PairingCode,
    PairingManager, QrPairingPayload, DEFAULT_PAIRING_TTL_SECS,
};
pub use reconnect::{
    ReconnectController, ReconnectDecision, ReconnectPolicy, ReconnectState,
    DEFAULT_RECONNECT_WINDOW,
};
pub use resources::{
    evaluate_performance_targets, evaluate_resource_targets, measure_current_process_rss_mb,
    measure_file_size_mb, parse_proc_status_rss_mb, parse_ps_rss_kib_to_mb, MvpPerformanceTargets,
    MvpResourceTargets, ObservedPerformance, ObservedResources, TargetCheckStatus,
    TargetEvaluation,
};
pub use trust::{
    AuthorizedPeer, DevicePermissions, FileTrustStore, InMemoryTrustStore, PairedDevice, TrustStore,
};
