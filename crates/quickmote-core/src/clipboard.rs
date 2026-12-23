//! Bidirectional UTF-8 text clipboard synchronization with loop prevention.

use sha2::{Digest, Sha256};

use crate::error::MvpError;

/// Maximum UTF-8 byte length permitted for a synchronized clipboard update (1 MiB).
pub const MAX_CLIPBOARD_SYNC_BYTES: usize = 1024 * 1024;

/// Platform seam for reading and writing UTF-8 text on the local OS clipboard.
pub trait ClipboardBackend {
    /// Reads the current UTF-8 text from the clipboard, returning `Ok(None)` if empty.
    fn read_text(&mut self) -> Result<Option<String>, MvpError>;

    /// Replaces the clipboard contents with `text`.
    fn write_text(&mut self, text: &str) -> Result<(), MvpError>;
}

/// Deterministic in-memory [`ClipboardBackend`] for testing bidirectional sync and loop guards.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FakeClipboardBackend {
    /// Current clipboard text stored in this fake backend.
    pub current_text: Option<String>,
    /// Total number of [`ClipboardBackend::write_text`] calls executed.
    pub write_count: usize,
    /// Total number of [`ClipboardBackend::read_text`] calls executed.
    pub read_count: usize,
}

impl FakeClipboardBackend {
    /// Creates a fake clipboard initialized with `initial` text.
    #[must_use]
    pub fn new(initial: Option<String>) -> Self {
        Self {
            current_text: initial,
            write_count: 0,
            read_count: 0,
        }
    }

    /// Simulates a local user or application copying new text outside the sync engine.
    pub fn set_external_text(&mut self, text: Option<String>) {
        self.current_text = text;
    }
}

impl ClipboardBackend for FakeClipboardBackend {
    fn read_text(&mut self) -> Result<Option<String>, MvpError> {
        self.read_count = self.read_count.saturating_add(1);
        Ok(self.current_text.clone())
    }

    fn write_text(&mut self, text: &str) -> Result<(), MvpError> {
        self.write_count = self.write_count.saturating_add(1);
        self.current_text = Some(text.to_string());
        Ok(())
    }
}

/// Operating-system clipboard backend using native command-line clipboard tools.
///
/// - macOS: `pbpaste` and `pbcopy`
/// - Linux: `wl-paste` / `wl-copy` with automatic fallback to `xclip`
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClipboardBackend;

impl SystemClipboardBackend {
    /// Creates a new [`SystemClipboardBackend`].
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_clipboard_read(program: &str, args: &[&str]) -> Result<Option<String>, MvpError> {
    use std::process::Command;

    let output = Command::new(program).args(args).output().map_err(|err| {
        MvpError::Clipboard(format!(
            "failed to invoke clipboard reader '{program}': {err}"
        ))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MvpError::Clipboard(format!(
            "clipboard reader '{program}' exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }
    let text = String::from_utf8(output.stdout).map_err(|err| {
        MvpError::Clipboard(format!(
            "clipboard reader '{program}' returned non-UTF-8 data: {err}"
        ))
    })?;
    if text.is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_clipboard_write(program: &str, args: &[&str], text: &str) -> Result<(), MvpError> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            MvpError::Clipboard(format!(
                "failed to invoke clipboard writer '{program}': {err}"
            ))
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|err| {
            MvpError::Clipboard(format!(
                "failed writing UTF-8 text to clipboard writer '{program}': {err}"
            ))
        })?;
    }

    let output = child.wait_with_output().map_err(|err| {
        MvpError::Clipboard(format!(
            "failed waiting for clipboard writer '{program}': {err}"
        ))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MvpError::Clipboard(format!(
            "clipboard writer '{program}' exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }
    Ok(())
}

impl ClipboardBackend for SystemClipboardBackend {
    fn read_text(&mut self) -> Result<Option<String>, MvpError> {
        #[cfg(target_os = "macos")]
        {
            run_clipboard_read("pbpaste", &[])
        }
        #[cfg(target_os = "linux")]
        {
            match run_clipboard_read("wl-paste", &["--no-newline"]) {
                Ok(text) => Ok(text),
                Err(wl_err) => run_clipboard_read("xclip", &["-o", "-selection", "clipboard"])
                    .map_err(|xclip_err| {
                        MvpError::Clipboard(format!(
                            "system clipboard unavailable (wl-paste: {wl_err}; xclip: {xclip_err})"
                        ))
                    }),
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(MvpError::Clipboard(
                "system clipboard backend is unsupported on this platform".to_string(),
            ))
        }
    }

    fn write_text(&mut self, text: &str) -> Result<(), MvpError> {
        #[cfg(target_os = "macos")]
        {
            run_clipboard_write("pbcopy", &[], text)
        }
        #[cfg(target_os = "linux")]
        {
            let Err(wl_err) = run_clipboard_write("wl-copy", &[], text) else {
                return Ok(());
            };
            run_clipboard_write("xclip", &["-i", "-selection", "clipboard"], text).map_err(
                |xclip_err| {
                    MvpError::Clipboard(format!(
                        "system clipboard unavailable (wl-copy: {wl_err}; xclip: {xclip_err})"
                    ))
                },
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = text;
            Err(MvpError::Clipboard(
                "system clipboard backend is unsupported on this platform".to_string(),
            ))
        }
    }
}

/// Outbound clipboard update emitted when local clipboard text changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundClipboardUpdate {
    /// Monotonically increasing local clipboard sequence number.
    pub seq: u64,
    /// Origin identifier of the peer that produced this update.
    pub origin_id: u64,
    /// UTF-8 clipboard text payload.
    pub text: String,
}

/// Bidirectional UTF-8 text clipboard synchronizer with content-hash and origin loop prevention.
#[derive(Debug)]
pub struct ClipboardSyncEngine<B: ClipboardBackend> {
    backend: B,
    local_origin_id: u64,
    enabled: bool,
    next_seq: u64,
    last_known_hash: Option<[u8; 32]>,
    last_remote_seq: Option<u64>,
}

impl<B: ClipboardBackend> ClipboardSyncEngine<B> {
    /// Creates a new clipboard synchronization engine for the given `local_origin_id`.
    #[must_use]
    pub fn new(backend: B, local_origin_id: u64, enabled: bool) -> Self {
        Self {
            backend,
            local_origin_id,
            enabled,
            next_seq: 0,
            last_known_hash: None,
            last_remote_seq: None,
        }
    }

    /// Returns a shared reference to the underlying clipboard backend.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying clipboard backend.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Returns the local origin identifier attached to outbound updates.
    #[must_use]
    pub fn local_origin_id(&self) -> u64 {
        self.local_origin_id
    }

    /// Returns whether clipboard synchronization is currently enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns the sequence number of the most recently applied remote update, if any.
    #[must_use]
    pub fn last_remote_seq(&self) -> Option<u64> {
        self.last_remote_seq
    }

    /// Enables or disables clipboard synchronization live (for example when revoking permissions).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Polls the local clipboard and emits an [`OutboundClipboardUpdate`] when text changes.
    ///
    /// Returns `Ok(None)` when disabled, empty, unchanged, or matching the hash of a remote update
    /// previously applied to this clipboard (preventing echo loops). Returns
    /// `Err(MvpError::Clipboard)` if the clipboard text exceeds [`MAX_CLIPBOARD_SYNC_BYTES`].
    pub fn poll_local_change(&mut self) -> Result<Option<OutboundClipboardUpdate>, MvpError> {
        if !self.enabled {
            return Ok(None);
        }

        let Some(text) = self.backend.read_text()? else {
            return Ok(None);
        };
        if text.is_empty() {
            return Ok(None);
        }
        validate_payload_size(&text)?;

        let hash = content_hash(&text);
        if self.last_known_hash == Some(hash) {
            return Ok(None);
        }

        self.next_seq = self.next_seq.saturating_add(1);
        self.last_known_hash = Some(hash);
        Ok(Some(OutboundClipboardUpdate {
            seq: self.next_seq,
            origin_id: self.local_origin_id,
            text,
        }))
    }

    /// Applies a remote UTF-8 clipboard update locally.
    ///
    /// Returns `Ok(false)` when disabled, when `origin_id` matches this engine's `local_origin_id`
    /// (self-echo guard), or when the content hash already matches the local clipboard. Returns
    /// `Err(MvpError::Clipboard)` if `text` exceeds [`MAX_CLIPBOARD_SYNC_BYTES`].
    pub fn apply_remote_update(
        &mut self,
        seq: u64,
        origin_id: u64,
        text: &str,
    ) -> Result<bool, MvpError> {
        if !self.enabled {
            return Ok(false);
        }
        if origin_id == self.local_origin_id {
            return Ok(false);
        }
        validate_payload_size(text)?;

        let hash = content_hash(text);
        if self.last_known_hash == Some(hash) {
            return Ok(false);
        }

        if let Ok(Some(existing)) = self.backend.read_text() {
            if content_hash(&existing) == hash {
                self.last_known_hash = Some(hash);
                self.last_remote_seq = Some(seq);
                return Ok(false);
            }
        }

        self.backend.write_text(text)?;
        self.last_known_hash = Some(hash);
        self.last_remote_seq = Some(seq);
        Ok(true)
    }
}

fn validate_payload_size(text: &str) -> Result<(), MvpError> {
    if text.len() > MAX_CLIPBOARD_SYNC_BYTES {
        return Err(MvpError::Clipboard(format!(
            "clipboard payload of {} bytes exceeds limit of {} bytes",
            text.len(),
            MAX_CLIPBOARD_SYNC_BYTES
        )));
    }
    Ok(())
}

fn content_hash(text: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}
