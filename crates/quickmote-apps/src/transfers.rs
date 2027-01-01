//! Cross-platform path sanitization, bounded copy-only file transfers, single-file scoped
//! Remote Open With sessions with KeepBothRevisions conflict handling, and zero-default shared folders.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

/// Error returned when a file path fails [`PathSanitizer`] validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSanitizeError {
    /// Path is empty.
    EmptyPath,
    /// Path contains a NUL byte.
    NullByte,
    /// Path is absolute or contains a drive prefix.
    AbsolutePathRejected,
    /// Path attempts parent-directory traversal (`..`).
    TraversalRejected,
    /// Component contains a Windows-reserved device name, colon, or trailing dot/space.
    ReservedOrInvalidComponent(String),
    /// Resolved path escapes the confined root directory (e.g. via symlink).
    SymlinkEscape,
}

impl fmt::Display for PathSanitizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => write!(f, "path must not be empty"),
            Self::NullByte => write!(f, "path contains NUL byte"),
            Self::AbsolutePathRejected => write!(f, "absolute paths are rejected"),
            Self::TraversalRejected => write!(f, "parent directory traversal is rejected"),
            Self::ReservedOrInvalidComponent(c) => {
                write!(f, "invalid or Windows-reserved path component `{c}`")
            }
            Self::SymlinkEscape => write!(f, "path escapes confined root directory"),
        }
    }
}

impl std::error::Error for PathSanitizeError {}

/// Sanitizes relative transfer paths and enforces strict root confinement against
/// traversal, symlink escapes, null bytes, and Windows-reserved filenames.
#[derive(Debug, Clone, Copy, Default)]
pub struct PathSanitizer;

impl PathSanitizer {
    /// Validates and normalizes a relative path string into a safe [`PathBuf`].
    ///
    /// # Errors
    ///
    /// Returns [`PathSanitizeError`] on traversal, null bytes, absolute paths, colons,
    /// trailing dots/spaces, or Windows-reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
    /// `COM1`..`COM9`, `LPT1`..`LPT9`).
    pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, PathSanitizeError> {
        if raw.is_empty() {
            return Err(PathSanitizeError::EmptyPath);
        }
        if raw.contains('\0') {
            return Err(PathSanitizeError::NullByte);
        }
        if raw.starts_with('/') || raw.starts_with('\\') {
            return Err(PathSanitizeError::AbsolutePathRejected);
        }

        let normalized = raw.replace('\\', "/");
        let mut out = PathBuf::new();

        for part in normalized.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                return Err(PathSanitizeError::TraversalRejected);
            }
            if part.contains(':') || part.ends_with('.') || part.ends_with(' ') {
                return Err(PathSanitizeError::ReservedOrInvalidComponent(
                    part.to_string(),
                ));
            }
            if is_windows_reserved_name(part) {
                return Err(PathSanitizeError::ReservedOrInvalidComponent(
                    part.to_string(),
                ));
            }
            out.push(part);
        }

        if out.as_os_str().is_empty() {
            return Err(PathSanitizeError::EmptyPath);
        }
        Ok(out)
    }

    /// Verifies that `candidate` resides strictly inside `confined_root` after resolving
    /// filesystem symlinks (including rejecting dangling symlinks pointing outside `confined_root`).
    ///
    /// # Errors
    ///
    /// Returns [`PathSanitizeError::SymlinkEscape`] if the resolved path or any symlink component
    /// leaves `confined_root` or is dangling.
    pub fn verify_confined_within(
        confined_root: &Path,
        candidate: &Path,
    ) -> Result<PathBuf, PathSanitizeError> {
        let canonical_root = confined_root
            .canonicalize()
            .map_err(|_| PathSanitizeError::SymlinkEscape)?;

        // Walk each prefix component using `symlink_metadata` (which does NOT follow symlinks)
        // so dangling symlinks inside the share root can never bypass confinement.
        let mut cursor = PathBuf::new();
        for comp in candidate.components() {
            match comp {
                Component::ParentDir => return Err(PathSanitizeError::TraversalRejected),
                other => cursor.push(other),
            }
            if let Ok(meta) = std::fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    let resolved = cursor
                        .canonicalize()
                        .map_err(|_| PathSanitizeError::SymlinkEscape)?;
                    // Allow OS ancestor symlinks (e.g. macOS `/var` -> `/private/var`) that
                    // are prefixes of `canonical_root`, while rejecting any symlink leaving root.
                    if !resolved.starts_with(&canonical_root)
                        && !canonical_root.starts_with(&resolved)
                    {
                        return Err(PathSanitizeError::SymlinkEscape);
                    }
                }
            }
        }

        if candidate.exists() {
            let canonical_target = candidate
                .canonicalize()
                .map_err(|_| PathSanitizeError::SymlinkEscape)?;
            if !canonical_target.starts_with(&canonical_root) {
                return Err(PathSanitizeError::SymlinkEscape);
            }
            return Ok(canonical_target);
        }

        // For not-yet-created files, verify the nearest existing ancestor is inside canonical_root.
        let mut ancestor = candidate.to_path_buf();
        let mut tail_components = Vec::new();
        while !ancestor.exists() {
            if std::fs::symlink_metadata(&ancestor).is_ok() {
                // Path exists as a dangling symlink — never permit writing through it.
                return Err(PathSanitizeError::SymlinkEscape);
            }
            let Some(name) = ancestor.file_name().map(std::ffi::OsStr::to_os_string) else {
                return Err(PathSanitizeError::SymlinkEscape);
            };
            tail_components.push(name);
            if !ancestor.pop() {
                return Err(PathSanitizeError::SymlinkEscape);
            }
        }

        let canonical_ancestor = ancestor
            .canonicalize()
            .map_err(|_| PathSanitizeError::SymlinkEscape)?;
        if !canonical_ancestor.starts_with(&canonical_root) {
            return Err(PathSanitizeError::SymlinkEscape);
        }

        let mut rebuilt = canonical_ancestor;
        for comp in tail_components.into_iter().rev() {
            let s = comp.to_string_lossy();
            if s == ".."
                || Path::new(&*s)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(PathSanitizeError::TraversalRejected);
            }
            rebuilt.push(comp);
        }
        Ok(rebuilt)
    }
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Direction of a bounded copy-only file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferDirection {
    /// Viewer to remote host.
    Upload,
    /// Remote host to viewer.
    Download,
}

/// Authorization grant permitting file transfers for an owner and host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferGrant {
    /// Owner identifier.
    pub owner_id: String,
    /// Host device identifier.
    pub host_device_id: String,
    /// Whether uploads are allowed.
    pub allow_upload: bool,
    /// Whether downloads are allowed.
    pub allow_download: bool,
    /// Maximum allowed total bytes per transfer.
    pub max_bytes: u64,
    /// Whether the grant has been revoked.
    pub revoked: bool,
}

/// Lifecycle state of an active or finished transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferState {
    /// Bytes are currently being staged safely in a temporary path.
    Staging,
    /// Transfer passed pre-commit grant check and committed cleanly.
    Committed,
    /// Transfer was cancelled and all partial staged files were cleaned up.
    CancelledCleaned,
}

/// Active transfer record managed by [`TransferManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecord {
    /// Unique transfer identifier.
    pub transfer_id: String,
    /// Owner identifier.
    pub owner_id: String,
    /// Host device identifier.
    pub host_device_id: String,
    /// Transfer direction.
    pub direction: TransferDirection,
    /// Sanitized relative destination path.
    pub relative_path: PathBuf,
    /// Temporary staging file path.
    pub staging_path: PathBuf,
    /// Declared total byte size.
    pub declared_bytes: u64,
    /// Bytes staged so far.
    pub staged_bytes: u64,
    /// Current transfer state.
    pub state: TransferState,
}

/// Errors produced by [`TransferManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferError {
    /// Path failed sanitization.
    InvalidPath(PathSanitizeError),
    /// Grant is missing, revoked, or denies the requested direction.
    GrantDenied,
    /// Transfer exceeds configured byte limits.
    LimitExceeded {
        /// Requested bytes.
        requested: u64,
        /// Maximum allowed bytes.
        limit: u64,
    },
    /// Transfer identifier was not found.
    NotFound(String),
    /// Transfer is not in a mutable staging state.
    InvalidState,
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(e) => write!(f, "invalid transfer path: {e}"),
            Self::GrantDenied => write!(f, "file transfer grant denied or revoked"),
            Self::LimitExceeded { requested, limit } => {
                write!(f, "transfer size {requested} exceeds limit {limit}")
            }
            Self::NotFound(id) => write!(f, "transfer `{id}` not found"),
            Self::InvalidState => write!(f, "transfer is not in staging state"),
        }
    }
}

impl std::error::Error for TransferError {}

/// Copy-only bounded file transfer manager enforcing pre-transfer and pre-commit grant
/// checks, safe staging, cancel cleanup, and adaptive bulk throttling.
#[derive(Debug, Clone)]
pub struct TransferManager {
    staging_root: PathBuf,
    max_file_bytes: u64,
    grants: BTreeMap<(String, String), TransferGrant>,
    transfers: BTreeMap<String, TransferRecord>,
    staged_artifacts: BTreeMap<String, Vec<u8>>,
    next_id: u64,
}

impl TransferManager {
    /// Creates a new [`TransferManager`] with `staging_root` and a hard byte cap `max_file_bytes`.
    #[must_use]
    pub fn new(staging_root: PathBuf, max_file_bytes: u64) -> Self {
        Self {
            staging_root,
            max_file_bytes,
            grants: BTreeMap::new(),
            transfers: BTreeMap::new(),
            staged_artifacts: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Registers or updates a [`TransferGrant`].
    pub fn upsert_grant(&mut self, grant: TransferGrant) {
        self.grants.insert(
            (grant.owner_id.clone(), grant.host_device_id.clone()),
            grant,
        );
    }

    /// Revokes the transfer grant for `(owner_id, host_device_id)`.
    pub fn revoke_grant(&mut self, owner_id: &str, host_device_id: &str) {
        if let Some(grant) = self
            .grants
            .get_mut(&(owner_id.to_string(), host_device_id.to_string()))
        {
            grant.revoked = true;
        }
    }

    /// Starts a copy-only bounded transfer after sanitizing `relative_path` and checking grants.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError`] if the path is unsafe, grant is denied, or size exceeds limits.
    pub fn start_transfer(
        &mut self,
        owner_id: &str,
        host_device_id: &str,
        direction: TransferDirection,
        relative_path: &str,
        declared_bytes: u64,
    ) -> Result<TransferRecord, TransferError> {
        let sanitized = PathSanitizer::sanitize_relative_path(relative_path)
            .map_err(TransferError::InvalidPath)?;
        self.check_grant(owner_id, host_device_id, direction, declared_bytes)?;

        let transfer_id = format!("xfer-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let staging_path = self.staging_root.join(format!("{transfer_id}.part"));

        let record = TransferRecord {
            transfer_id: transfer_id.clone(),
            owner_id: owner_id.to_string(),
            host_device_id: host_device_id.to_string(),
            direction,
            relative_path: sanitized,
            staging_path,
            declared_bytes,
            staged_bytes: 0,
            state: TransferState::Staging,
        };
        self.transfers.insert(transfer_id.clone(), record.clone());
        self.staged_artifacts.insert(transfer_id, Vec::new());
        Ok(record)
    }

    /// Appends a chunk to a staged transfer, enforcing declared and global byte bounds.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError`] if unknown, not staging, or bytes exceed declared/max bounds.
    pub fn write_chunk(&mut self, transfer_id: &str, chunk: &[u8]) -> Result<u64, TransferError> {
        let record = self
            .transfers
            .get_mut(transfer_id)
            .ok_or_else(|| TransferError::NotFound(transfer_id.to_string()))?;
        if record.state != TransferState::Staging {
            return Err(TransferError::InvalidState);
        }
        let next_total = record.staged_bytes.saturating_add(chunk.len() as u64);
        let limit = record.declared_bytes.min(self.max_file_bytes);
        if next_total > limit {
            return Err(TransferError::LimitExceeded {
                requested: next_total,
                limit,
            });
        }
        record.staged_bytes = next_total;
        if let Some(buf) = self.staged_artifacts.get_mut(transfer_id) {
            buf.extend_from_slice(chunk);
        }
        Ok(record.staged_bytes)
    }

    /// Re-verifies the transfer grant at commit time and commits the staged transfer.
    ///
    /// If the grant was revoked mid-transfer, partial staged bytes are cleaned up immediately.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError`] if grant was revoked or transfer cannot be committed.
    pub fn commit_transfer(&mut self, transfer_id: &str) -> Result<Vec<u8>, TransferError> {
        let (owner_id, host_device_id, direction, staged_bytes, state) = {
            let record = self
                .transfers
                .get(transfer_id)
                .ok_or_else(|| TransferError::NotFound(transfer_id.to_string()))?;
            (
                record.owner_id.clone(),
                record.host_device_id.clone(),
                record.direction,
                record.staged_bytes,
                record.state,
            )
        };
        if state != TransferState::Staging {
            return Err(TransferError::InvalidState);
        }

        if let Err(err) = self.check_grant(&owner_id, &host_device_id, direction, staged_bytes) {
            let _ = self.cancel_transfer(transfer_id);
            return Err(err);
        }

        if let Some(record) = self.transfers.get_mut(transfer_id) {
            record.state = TransferState::Committed;
        }
        Ok(self
            .staged_artifacts
            .remove(transfer_id)
            .unwrap_or_default())
    }

    /// Cancels an active transfer and purges all partial staged bytes immediately.
    ///
    /// # Errors
    ///
    /// Returns [`TransferError::NotFound`] if the transfer does not exist.
    pub fn cancel_transfer(&mut self, transfer_id: &str) -> Result<(), TransferError> {
        let record = self
            .transfers
            .get_mut(transfer_id)
            .ok_or_else(|| TransferError::NotFound(transfer_id.to_string()))?;
        record.state = TransferState::CancelledCleaned;
        record.staged_bytes = 0;
        self.staged_artifacts.remove(transfer_id);
        Ok(())
    }

    /// Returns `true` if partial staged data still exists for `transfer_id`.
    #[must_use]
    pub fn has_staged_data(&self, transfer_id: &str) -> bool {
        self.staged_artifacts.contains_key(transfer_id)
    }

    /// Computes adaptive bulk transfer throughput budget, aggressively yielding when
    /// interactive input bursts occur or send-buffer headroom drops.
    #[must_use]
    pub fn compute_adaptive_bulk_bps(
        base_bps: u64,
        interactive_input_burst: bool,
        send_buffer_headroom_pct: u8,
    ) -> u64 {
        let mut factor_pct: u64 = 100;
        if interactive_input_burst {
            factor_pct = factor_pct.min(15);
        }
        if send_buffer_headroom_pct < 20 {
            factor_pct = factor_pct.min(5);
        } else if send_buffer_headroom_pct < 50 {
            factor_pct = factor_pct.min(40);
        }
        base_bps.saturating_mul(factor_pct) / 100
    }

    fn check_grant(
        &self,
        owner_id: &str,
        host_device_id: &str,
        direction: TransferDirection,
        bytes: u64,
    ) -> Result<(), TransferError> {
        let Some(grant) = self
            .grants
            .get(&(owner_id.to_string(), host_device_id.to_string()))
        else {
            return Err(TransferError::GrantDenied);
        };
        if grant.revoked {
            return Err(TransferError::GrantDenied);
        }
        let dir_ok = match direction {
            TransferDirection::Upload => grant.allow_upload,
            TransferDirection::Download => grant.allow_download,
        };
        if !dir_ok {
            return Err(TransferError::GrantDenied);
        }
        let limit = grant.max_bytes.min(self.max_file_bytes);
        if bytes > limit {
            return Err(TransferError::LimitExceeded {
                requested: bytes,
                limit,
            });
        }
        Ok(())
    }
}

/// Mode controlling whether Remote Open With writes back to the original file or a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenWithMode {
    /// Synchronize edits back to the original file with conflict protection.
    EditOriginal,
    /// Edit a detached copy without overwriting the original remote file.
    EditCopy,
}

/// Strategy used when both local and remote revisions changed concurrently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ConflictResolutionPolicy {
    /// Default safe strategy: preserve BOTH local and remote bytes byte-for-byte.
    #[default]
    KeepBothRevisions,
    /// Overwrite remote file with local bytes (explicit opt-in only).
    OverwriteRemote,
    /// Keep remote file and discard local edits (explicit opt-in only).
    KeepRemote,
}

/// Result of attempting to commit edits from a [`RemoteOpenWithSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenWithCommitOutcome {
    /// Clean non-conflicting sync completed; remote revision advanced.
    Synced {
        /// New confirmed remote revision number.
        new_revision: u64,
    },
    /// Lost ACK was safely recovered idempotently without replaying duplicate writes.
    RecoveredLostAck {
        /// Confirmed remote revision number matching the idempotent upload hash.
        confirmed_revision: u64,
    },
    /// Conflict detected and resolved by preserving both byte streams intact; unsynced work
    /// is never falsely marked as saved to the original.
    ConflictKeptBoth {
        /// Preserved remote revision bytes (byte-for-byte intact).
        remote_bytes: Vec<u8>,
        /// Preserved local revision bytes saved as conflict copy (byte-for-byte intact).
        conflict_copy_bytes: Vec<u8>,
        /// Suggested conflict copy filename.
        conflict_copy_name: String,
    },
    /// Saved as an independent copy (`OpenWithMode::EditCopy`).
    SavedAsCopy {
        /// Bytes written to the copy target.
        copy_bytes: Vec<u8>,
    },
}

/// Single-file scoped Remote Open With session tracking revisions, atomic rename-replace
/// saves, lost-ACK idempotency, and safe `KeepBothRevisions` conflict preservation.
#[derive(Debug, Clone)]
pub struct RemoteOpenWithSession {
    staged_file_path: PathBuf,
    original_filename: String,
    mode: OpenWithMode,
    conflict_policy: ConflictResolutionPolicy,
    base_revision: u64,
    local_bytes: Vec<u8>,
    local_inode: u64,
    local_dirty: bool,
    marked_saved: bool,
    pending_upload_hash: Option<String>,
    last_acked_upload_hash: Option<String>,
    last_acked_revision: Option<u64>,
}

impl RemoteOpenWithSession {
    /// Creates a new single-file scoped [`RemoteOpenWithSession`].
    #[must_use]
    pub fn new(
        staged_file_path: PathBuf,
        original_filename: impl Into<String>,
        mode: OpenWithMode,
        base_revision: u64,
        initial_bytes: Vec<u8>,
        initial_inode: u64,
    ) -> Self {
        Self {
            staged_file_path,
            original_filename: original_filename.into(),
            mode,
            conflict_policy: ConflictResolutionPolicy::KeepBothRevisions,
            base_revision,
            local_bytes: initial_bytes,
            local_inode: initial_inode,
            local_dirty: false,
            marked_saved: true,
            pending_upload_hash: None,
            last_acked_upload_hash: None,
            last_acked_revision: None,
        }
    }

    /// Returns the configured [`ConflictResolutionPolicy`] (defaults to `KeepBothRevisions`).
    #[must_use]
    pub const fn conflict_policy(&self) -> ConflictResolutionPolicy {
        self.conflict_policy
    }

    /// Returns `true` only when `candidate_path` matches the single scoped staged file
    /// (strictly denying sibling paths in the same directory).
    #[must_use]
    pub fn is_path_allowed(&self, candidate_path: &Path) -> bool {
        candidate_path == self.staged_file_path
    }

    /// Returns `true` when unsynced local edits are pending.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.local_dirty
    }

    /// Returns `true` ONLY when all edits have been safely synced and acknowledged.
    #[must_use]
    pub const fn is_marked_saved(&self) -> bool {
        self.marked_saved
    }

    /// Records a local modification or atomic rename-replace (detecting inode change).
    pub fn observe_local_save(&mut self, new_bytes: Vec<u8>, observed_inode: u64) -> bool {
        let atomic_rename_replaced = observed_inode != self.local_inode;
        self.local_inode = observed_inode;
        self.local_bytes = new_bytes;
        self.local_dirty = true;
        self.marked_saved = false;
        self.pending_upload_hash = Some(sha256_hex(&self.local_bytes));
        atomic_rename_replaced
    }

    /// Simulates a lost ACK where the remote already applied `pending_upload_hash` at
    /// `remote_revision`, allowing idempotent recovery without replaying writes.
    pub fn commit_to_remote(
        &mut self,
        current_remote_revision: u64,
        current_remote_bytes: &[u8],
        remote_last_upload_hash: Option<&str>,
    ) -> OpenWithCommitOutcome {
        let upload_hash = self
            .pending_upload_hash
            .clone()
            .unwrap_or_else(|| sha256_hex(&self.local_bytes));

        if self.mode == OpenWithMode::EditCopy {
            self.local_dirty = false;
            self.marked_saved = true;
            self.pending_upload_hash = None;
            return OpenWithCommitOutcome::SavedAsCopy {
                copy_bytes: self.local_bytes.clone(),
            };
        }

        // Lost-ACK recovery: remote already committed our exact payload hash.
        if remote_last_upload_hash == Some(upload_hash.as_str())
            || self.last_acked_upload_hash.as_deref() == Some(upload_hash.as_str())
        {
            let confirmed = self.last_acked_revision.unwrap_or(current_remote_revision);
            self.base_revision = confirmed;
            self.local_dirty = false;
            self.marked_saved = true;
            self.last_acked_upload_hash = Some(upload_hash);
            self.last_acked_revision = Some(confirmed);
            self.pending_upload_hash = None;
            return OpenWithCommitOutcome::RecoveredLostAck {
                confirmed_revision: confirmed,
            };
        }

        // Concurrent remote modification detected.
        if current_remote_revision != self.base_revision {
            match self.conflict_policy {
                ConflictResolutionPolicy::KeepBothRevisions => {
                    // Never mark unsynced original as cleanly saved!
                    self.marked_saved = false;
                    return OpenWithCommitOutcome::ConflictKeptBoth {
                        remote_bytes: current_remote_bytes.to_vec(),
                        conflict_copy_bytes: self.local_bytes.clone(),
                        conflict_copy_name: format!(
                            "{}.conflict-rev{}",
                            self.original_filename, current_remote_revision
                        ),
                    };
                }
                ConflictResolutionPolicy::OverwriteRemote => {}
                ConflictResolutionPolicy::KeepRemote => {
                    self.local_bytes = current_remote_bytes.to_vec();
                    self.base_revision = current_remote_revision;
                    self.local_dirty = false;
                    self.marked_saved = true;
                    return OpenWithCommitOutcome::Synced {
                        new_revision: current_remote_revision,
                    };
                }
            }
        }

        let new_revision = current_remote_revision.saturating_add(1);
        self.base_revision = new_revision;
        self.local_dirty = false;
        self.marked_saved = true;
        self.last_acked_upload_hash = Some(upload_hash);
        self.last_acked_revision = Some(new_revision);
        self.pending_upload_hash = None;
        OpenWithCommitOutcome::Synced { new_revision }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Access mode for an explicitly configured shared folder root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedFolderAccess {
    /// Read-only access.
    ReadOnly,
    /// Read-write access.
    ReadWrite,
}

/// Scoped shared folder definition owned by a specific user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolderShare {
    /// Unique share identifier.
    pub share_id: String,
    /// Owner authorized to access this share.
    pub owner_id: String,
    /// Confined root directory path on disk.
    pub root_path: PathBuf,
    /// Access level (read-only or read-write).
    pub access: SharedFolderAccess,
    /// Whether this share has been revoked.
    pub revoked: bool,
}

/// Errors produced by [`SharedFolderManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedFolderError {
    /// Share does not exist or was revoked.
    ShareUnavailable,
    /// Caller is not the authorized owner of this share.
    UnauthorizedOwner,
    /// Write requested on a read-only share.
    ReadOnlyDenied,
    /// Path failed sanitization or escaped the shared root via symlink.
    InvalidOrEscapedPath(PathSanitizeError),
}

/// Manages explicitly opt-in shared folders with zero default shares, per-owner RO/RW roots,
/// symlink confinement checks, and live revocation invalidation.
#[derive(Debug, Clone, Default)]
pub struct SharedFolderManager {
    shares: BTreeMap<String, SharedFolderShare>,
}

impl SharedFolderManager {
    /// Creates a new [`SharedFolderManager`] with ZERO default shares.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a scoped shared folder root for `owner_id`.
    pub fn add_share(&mut self, share: SharedFolderShare) {
        self.shares.insert(share.share_id.clone(), share);
    }

    /// Lists all active (non-revoked) shares.
    #[must_use]
    pub fn list_active_shares(&self) -> Vec<&SharedFolderShare> {
        self.shares.values().filter(|s| !s.revoked).collect()
    }

    /// Immediately revokes a single share, invalidating all subsequent access.
    pub fn revoke_share(&mut self, share_id: &str) -> bool {
        if let Some(share) = self.shares.get_mut(share_id) {
            share.revoked = true;
            true
        } else {
            false
        }
    }

    /// Immediately revokes and removes all shares belonging to `owner_id`.
    pub fn revoke_owner(&mut self, owner_id: &str) -> usize {
        let mut count = 0;
        for share in self.shares.values_mut() {
            if share.owner_id == owner_id && !share.revoked {
                share.revoked = true;
                count += 1;
            }
        }
        count
    }

    /// Resolves and authorizes `relative_path` inside `share_id`, enforcing owner binding,
    /// RO/RW permissions, live revocation checks, and symlink confinement.
    ///
    /// # Errors
    ///
    /// Returns [`SharedFolderError`] if revoked, unauthorized, read-only, or escaped.
    pub fn resolve_access(
        &self,
        share_id: &str,
        owner_id: &str,
        relative_path: &str,
        write: bool,
    ) -> Result<PathBuf, SharedFolderError> {
        let Some(share) = self.shares.get(share_id) else {
            return Err(SharedFolderError::ShareUnavailable);
        };
        if share.revoked {
            return Err(SharedFolderError::ShareUnavailable);
        }
        if share.owner_id != owner_id {
            return Err(SharedFolderError::UnauthorizedOwner);
        }
        if write && share.access == SharedFolderAccess::ReadOnly {
            return Err(SharedFolderError::ReadOnlyDenied);
        }
        let rel = PathSanitizer::sanitize_relative_path(relative_path)
            .map_err(SharedFolderError::InvalidOrEscapedPath)?;
        let candidate = share.root_path.join(rel);
        PathSanitizer::verify_confined_within(&share.root_path, &candidate)
            .map_err(SharedFolderError::InvalidOrEscapedPath)
    }
}
