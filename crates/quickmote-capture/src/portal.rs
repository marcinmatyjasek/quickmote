//! Wayland `org.freedesktop.portal.ScreenCast` lifecycle, zero-picker `restore_token`
//! orchestration, and `gdbus` command/response helpers.

use crate::frame::CaptureError;
use crate::token_store::{validate_profile, RestoreTokenStore};

/// Persistence policy requested from `org.freedesktop.portal.ScreenCast.SelectSources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PersistMode {
    /// Do not persist permission across sessions (`0`).
    None = 0,
    /// Persist permission while the application is running (`1`).
    Application = 1,
    /// Persist permission until explicitly revoked by the user (`2`).
    UntilRevoked = 2,
}

impl PersistMode {
    /// Returns the D-Bus `uint32` wire value defined by `xdg-desktop-portal`.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Source type flags supported by `org.freedesktop.portal.ScreenCast.SelectSources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortalSourceType {
    /// Physical monitor output (`1`).
    Monitor = 1,
    /// Single application window (`2`).
    Window = 2,
    /// Virtual monitor output created by the compositor (`4`).
    Virtual = 4,
}

impl PortalSourceType {
    /// Returns the D-Bus `uint32` bitflag value defined by `xdg-desktop-portal`.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Cursor compositing mode requested from `org.freedesktop.portal.ScreenCast.SelectSources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortalCursorMode {
    /// Cursor is omitted from captured frames (`1`).
    Hidden = 1,
    /// Cursor is rendered directly into captured frames (`2`).
    Embedded = 2,
    /// Cursor position and shape are delivered as PipeWire metadata (`4`).
    Metadata = 4,
}

impl PortalCursorMode {
    /// Returns the D-Bus `uint32` wire value defined by `xdg-desktop-portal`.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Parameters for establishing a Wayland `ScreenCast` portal session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalSessionRequest {
    /// Logical token-store profile name for persisting `restore_token`.
    pub profile: String,
    /// Allowed portal source types (combined as a bitmask in `SelectSources`).
    pub source_types: Vec<PortalSourceType>,
    /// Requested cursor rendering mode.
    pub cursor_mode: PortalCursorMode,
    /// Requested permission persistence mode.
    pub persist_mode: PersistMode,
    /// Whether to fall back to an interactive display picker if a stored
    /// `restore_token` is rejected. Must be `false` for unattended reconnects.
    pub allow_interactive_fallback: bool,
}

/// Result returned by `org.freedesktop.portal.ScreenCast.Start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalStartResponse {
    /// PipeWire stream node identifier to feed into the capture pipeline.
    pub pipewire_node_id: u32,
    /// Stream width reported by the portal (pixels).
    pub width: u32,
    /// Stream height reported by the portal (pixels).
    pub height: u32,
    /// Optional new or rotated `restore_token` issued by the portal.
    pub restore_token: Option<String>,
    /// Whether the desktop portal showed an interactive display picker dialog.
    pub display_picker_shown: bool,
}

/// An established ScreenCast portal session ready for PipeWire capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstablishedPortalSession {
    /// Portal D-Bus session object path/handle.
    pub session_handle: String,
    /// PipeWire node identifier selected for capture.
    pub pipewire_node_id: u32,
    /// PipeWire remote file descriptor or handle identifier.
    pub pipewire_remote_id: u32,
    /// Negotiated stream width in pixels.
    pub width: u32,
    /// Negotiated stream height in pixels.
    pub height: u32,
    /// Whether this session was established using a persisted `restore_token`.
    pub used_restore_token: bool,
    /// Whether an interactive display picker was shown during session start.
    pub display_picker_shown: bool,
    /// Whether the portal issued a rotated token different from the stored one.
    pub rotated_token: bool,
}

/// Abstraction over the D-Bus `org.freedesktop.portal.ScreenCast` protocol steps.
pub trait PortalBackend {
    /// Calls `ScreenCast.CreateSession` and returns the new session object handle.
    fn create_session(&mut self) -> Result<String, CaptureError>;

    /// Calls `ScreenCast.SelectSources` with optional `restore_token`.
    fn select_sources(
        &mut self,
        session_handle: &str,
        req: &PortalSessionRequest,
        restore_token: Option<&str>,
    ) -> Result<(), CaptureError>;

    /// Calls `ScreenCast.Start` and returns the selected PipeWire stream metadata.
    fn start(&mut self, session_handle: &str) -> Result<PortalStartResponse, CaptureError>;

    /// Calls `ScreenCast.OpenPipeWireRemote` and returns the PipeWire remote handle/fd id.
    fn open_pipewire_remote(&mut self, session_handle: &str) -> Result<u32, CaptureError>;

    /// Calls `org.freedesktop.portal.Session.Close` to release portal resources.
    fn close_session(&mut self, session_handle: &str) -> Result<(), CaptureError>;
}

/// Orchestrates [`PortalBackend`] and [`RestoreTokenStore`] to implement
/// initial grants, zero-picker reconnects, token rotation, and safe cleanup.
#[derive(Debug)]
pub struct PortalSessionManager<B, S> {
    backend: B,
    token_store: S,
}

impl<B, S> PortalSessionManager<B, S>
where
    B: PortalBackend,
    S: RestoreTokenStore,
{
    /// Creates a new portal session manager wrapping `backend` and `token_store`.
    pub fn new(backend: B, token_store: S) -> Self {
        Self {
            backend,
            token_store,
        }
    }

    /// Returns a shared reference to the underlying [`PortalBackend`].
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying [`PortalBackend`].
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Returns a shared reference to the underlying [`RestoreTokenStore`].
    pub fn token_store(&self) -> &S {
        &self.token_store
    }

    /// Returns a mutable reference to the underlying [`RestoreTokenStore`].
    pub fn token_store_mut(&mut self) -> &mut S {
        &mut self.token_store
    }

    /// Establishes a ScreenCast session, reusing a stored `restore_token` when present.
    ///
    /// On [`CaptureError::RestoreTokenRejected`]:
    /// - Clears the stale token from the store and closes the failed session.
    /// - When `req.allow_interactive_fallback` is `false`, returns the error immediately
    ///   without blocking on a desktop prompt.
    /// - When `req.allow_interactive_fallback` is `true`, retries once interactively
    ///   without a token.
    ///
    /// Any other failure closes the portal session while preserving an existing stored token.
    pub fn establish(
        &mut self,
        req: &PortalSessionRequest,
    ) -> Result<EstablishedPortalSession, CaptureError> {
        validate_request(req)?;

        let stored_token = self.token_store.load(&req.profile)?;
        if let Some(existing_token) = stored_token {
            match self.attempt_once(req, Some(&existing_token)) {
                Ok((session_handle, start_resp, pipewire_remote_id)) => {
                    let mut rotated_token = false;
                    if let Some(new_token) = start_resp.restore_token.as_deref() {
                        if new_token != existing_token {
                            if let Err(err) = self.token_store.save(&req.profile, new_token) {
                                let _ = self.backend.close_session(&session_handle);
                                return Err(err);
                            }
                            rotated_token = true;
                        }
                    }
                    return Ok(EstablishedPortalSession {
                        session_handle,
                        pipewire_node_id: start_resp.pipewire_node_id,
                        pipewire_remote_id,
                        width: start_resp.width,
                        height: start_resp.height,
                        used_restore_token: true,
                        display_picker_shown: start_resp.display_picker_shown,
                        rotated_token,
                    });
                }
                Err(CaptureError::RestoreTokenRejected(reason)) => {
                    self.token_store.clear(&req.profile)?;
                    if !req.allow_interactive_fallback {
                        return Err(CaptureError::RestoreTokenRejected(reason));
                    }
                }
                Err(err) => return Err(err),
            }
        }

        let (session_handle, start_resp, pipewire_remote_id) = self.attempt_once(req, None)?;
        if let Some(new_token) = start_resp.restore_token.as_deref() {
            if let Err(err) = self.token_store.save(&req.profile, new_token) {
                let _ = self.backend.close_session(&session_handle);
                return Err(err);
            }
        }

        Ok(EstablishedPortalSession {
            session_handle,
            pipewire_node_id: start_resp.pipewire_node_id,
            pipewire_remote_id,
            width: start_resp.width,
            height: start_resp.height,
            used_restore_token: false,
            display_picker_shown: start_resp.display_picker_shown,
            rotated_token: false,
        })
    }

    /// Closes an established portal session handle.
    pub fn close(&mut self, session: &EstablishedPortalSession) -> Result<(), CaptureError> {
        self.backend.close_session(&session.session_handle)
    }

    fn attempt_once(
        &mut self,
        req: &PortalSessionRequest,
        restore_token: Option<&str>,
    ) -> Result<(String, PortalStartResponse, u32), CaptureError> {
        let session_handle = self.backend.create_session()?;

        if let Err(err) = self
            .backend
            .select_sources(&session_handle, req, restore_token)
        {
            let _ = self.backend.close_session(&session_handle);
            return Err(err);
        }

        let start_resp = match self.backend.start(&session_handle) {
            Ok(resp) => resp,
            Err(err) => {
                let _ = self.backend.close_session(&session_handle);
                return Err(err);
            }
        };

        let remote_id = match self.backend.open_pipewire_remote(&session_handle) {
            Ok(id) => id,
            Err(err) => {
                let _ = self.backend.close_session(&session_handle);
                return Err(err);
            }
        };

        Ok((session_handle, start_resp, remote_id))
    }
}

fn validate_request(req: &PortalSessionRequest) -> Result<(), CaptureError> {
    validate_profile(&req.profile)?;
    if req.source_types.is_empty() {
        return Err(CaptureError::InvalidConfig(
            "portal session request must specify at least one source type".into(),
        ));
    }
    Ok(())
}

/// Parsed fields from a `gdbus` GVariant `ScreenCast.Start` response signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPortalStart {
    /// Selected PipeWire stream node identifier.
    pub pipewire_node_id: u32,
    /// Optional stream width reported in stream properties.
    pub width: Option<u32>,
    /// Optional stream height reported in stream properties.
    pub height: Option<u32>,
    /// Optional `restore_token` string emitted by the portal.
    pub restore_token: Option<String>,
}

/// Pure helper constructing `gdbus call` CLI argument lists for
/// `org.freedesktop.portal.ScreenCast` and parsing GVariant responses.
#[derive(Debug, Clone, Copy, Default)]
pub struct GdbusPortalArgsBuilder;

impl GdbusPortalArgsBuilder {
    const DEST: &'static str = "org.freedesktop.portal.Desktop";
    const OBJECT_PATH: &'static str = "/org/freedesktop/portal/desktop";

    fn base_args(method: &str) -> Vec<String> {
        vec![
            "call".into(),
            "--session".into(),
            "--dest".into(),
            Self::DEST.into(),
            "--object-path".into(),
            Self::OBJECT_PATH.into(),
            "--method".into(),
            method.into(),
        ]
    }

    /// Builds arguments for `org.freedesktop.portal.ScreenCast.CreateSession`.
    pub fn create_session_args(
        handle_token: &str,
        session_handle_token: &str,
    ) -> Result<Vec<String>, CaptureError> {
        validate_gvariant_token(handle_token, "handle_token")?;
        validate_gvariant_token(session_handle_token, "session_handle_token")?;

        let mut args = Self::base_args("org.freedesktop.portal.ScreenCast.CreateSession");
        args.push(format!(
            "{{'handle_token': <'{handle_token}'>, 'session_handle_token': <'{session_handle_token}'>}}"
        ));
        Ok(args)
    }

    /// Builds arguments for `org.freedesktop.portal.ScreenCast.SelectSources`.
    pub fn select_sources_args(
        session_handle: &str,
        handle_token: &str,
        req: &PortalSessionRequest,
        restore_token: Option<&str>,
    ) -> Result<Vec<String>, CaptureError> {
        validate_object_path(session_handle)?;
        validate_gvariant_token(handle_token, "handle_token")?;
        validate_request(req)?;

        let types_mask = req
            .source_types
            .iter()
            .fold(0u32, |acc, ty| acc | ty.as_u32());

        let mut entries = vec![
            format!("'handle_token': <'{handle_token}'>"),
            format!("'types': <uint32 {types_mask}>"),
            format!("'cursor_mode': <uint32 {}>", req.cursor_mode.as_u32()),
            format!("'persist_mode': <uint32 {}>", req.persist_mode.as_u32()),
        ];

        if let Some(token) = restore_token {
            validate_gvariant_string(token, "restore_token")?;
            entries.push(format!("'restore_token': <'{token}'>"));
        }

        let mut args = Self::base_args("org.freedesktop.portal.ScreenCast.SelectSources");
        args.push(session_handle.to_owned());
        args.push(format!("{{{}}}", entries.join(", ")));
        Ok(args)
    }

    /// Builds arguments for `org.freedesktop.portal.ScreenCast.Start`.
    pub fn start_args(
        session_handle: &str,
        handle_token: &str,
        parent_window: &str,
    ) -> Result<Vec<String>, CaptureError> {
        validate_object_path(session_handle)?;
        validate_gvariant_token(handle_token, "handle_token")?;
        validate_parent_window(parent_window)?;

        let mut args = Self::base_args("org.freedesktop.portal.ScreenCast.Start");
        args.push(session_handle.to_owned());
        args.push(parent_window.to_owned());
        args.push(format!("{{'handle_token': <'{handle_token}'>}}"));
        Ok(args)
    }

    /// Builds arguments for `org.freedesktop.portal.ScreenCast.OpenPipeWireRemote`.
    pub fn open_pipewire_remote_args(session_handle: &str) -> Result<Vec<String>, CaptureError> {
        validate_object_path(session_handle)?;

        let mut args = Self::base_args("org.freedesktop.portal.ScreenCast.OpenPipeWireRemote");
        args.push(session_handle.to_owned());
        args.push("{}".into());
        Ok(args)
    }

    /// Parses a single `(objectpath '/...',)` GVariant reply from `gdbus call`.
    pub fn parse_object_path_gvariant(output: &str) -> Result<String, CaptureError> {
        let marker = "objectpath '";
        let start = output
            .find(marker)
            .ok_or_else(|| CaptureError::Io("missing objectpath in gdbus output".into()))?
            + marker.len();
        let rest = &output[start..];
        let end = rest
            .find('\'')
            .ok_or_else(|| CaptureError::Io("unterminated objectpath in gdbus output".into()))?;
        let path = &rest[..end];
        validate_object_path(path)?;
        Ok(path.to_owned())
    }

    /// Parses an `org.freedesktop.portal.Request::Response` GVariant payload for `ScreenCast.Start`,
    /// extracting the PipeWire `node_id`, optional `(width, height)`, and optional `restore_token`.
    pub fn parse_start_response_gvariant(output: &str) -> Result<ParsedPortalStart, CaptureError> {
        let trimmed = output.trim();
        let inner = trimmed
            .strip_prefix('(')
            .ok_or_else(|| CaptureError::Io("malformed GVariant start response".into()))?;
        let (code_str, body) = inner
            .split_once(',')
            .ok_or_else(|| CaptureError::Io("missing response code in GVariant payload".into()))?;
        let response_code = parse_gvariant_u32(code_str)?;

        match response_code {
            0 => {}
            1 => {
                return Err(CaptureError::PermissionDenied(
                    "portal ScreenCast request was cancelled by user".into(),
                ));
            }
            other => {
                return Err(CaptureError::BackendUnavailable(format!(
                    "portal ScreenCast.Start failed with response code {other}"
                )));
            }
        }

        let pipewire_node_id = extract_stream_node_id(body)?;
        let (width, height) = extract_optional_stream_size(body);
        let restore_token = extract_optional_restore_token(body)?;

        Ok(ParsedPortalStart {
            pipewire_node_id,
            width,
            height,
            restore_token,
        })
    }
}

fn validate_object_path(path: &str) -> Result<(), CaptureError> {
    if !path.starts_with('/')
        || path.len() < 2
        || path.ends_with('/')
        || path.contains("//")
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_'))
    {
        return Err(CaptureError::InvalidConfig(format!(
            "invalid D-Bus object path '{path}'"
        )));
    }
    Ok(())
}

fn validate_parent_window(parent_window: &str) -> Result<(), CaptureError> {
    if parent_window.is_empty() {
        return Ok(());
    }
    if parent_window.starts_with('-')
        || !parent_window
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
    {
        return Err(CaptureError::InvalidConfig(
            "parent_window must be empty or a valid XDG window handle without leading '-' or whitespace"
                .into(),
        ));
    }
    Ok(())
}

fn validate_gvariant_token(token: &str, field: &str) -> Result<(), CaptureError> {
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(CaptureError::InvalidConfig(format!(
            "invalid GVariant {field} '{token}': must be non-empty ASCII alphanumeric/underscore"
        )));
    }
    Ok(())
}

fn validate_gvariant_string(value: &str, field: &str) -> Result<(), CaptureError> {
    if value.trim().is_empty()
        || value
            .bytes()
            .any(|b| matches!(b, b'\'' | b'\\' | b'\n' | b'\r' | b'\0'))
    {
        return Err(CaptureError::InvalidConfig(format!(
            "invalid GVariant string for {field}"
        )));
    }
    Ok(())
}

fn parse_gvariant_u32(raw: &str) -> Result<u32, CaptureError> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix("uint32")
        .map(str::trim)
        .unwrap_or(trimmed);
    digits
        .parse::<u32>()
        .map_err(|_| CaptureError::Io(format!("invalid GVariant uint32 '{trimmed}'")))
}

fn extract_stream_node_id(body: &str) -> Result<u32, CaptureError> {
    let streams_idx = body
        .find("'streams'")
        .ok_or_else(|| CaptureError::Io("missing 'streams' entry in Start response".into()))?;
    let after_streams = &body[streams_idx..];
    let tuple_start = after_streams
        .find("[(")
        .ok_or_else(|| CaptureError::Io("missing stream tuple in Start response".into()))?
        + 2;
    let tuple_rest = &after_streams[tuple_start..];
    let (node_part, _) = tuple_rest
        .split_once(',')
        .ok_or_else(|| CaptureError::Io("malformed stream tuple in Start response".into()))?;
    parse_gvariant_u32(node_part)
}

fn parse_gvariant_positive_dim(raw: &str) -> Result<u32, CaptureError> {
    let trimmed = raw.trim();
    let num_str = trimmed
        .strip_prefix("uint32")
        .or_else(|| trimmed.strip_prefix("int32"))
        .map(str::trim)
        .unwrap_or(trimmed);
    let val = num_str
        .parse::<i64>()
        .map_err(|_| CaptureError::Io(format!("invalid GVariant dimension '{trimmed}'")))?;
    if val <= 0 || val > i64::from(u32::MAX) {
        return Err(CaptureError::Io(format!(
            "non-positive or out-of-range GVariant dimension '{trimmed}'"
        )));
    }
    Ok(val as u32)
}

fn extract_optional_stream_size(body: &str) -> (Option<u32>, Option<u32>) {
    let Some(size_idx) = body.find("'size'") else {
        return (None, None);
    };
    let after_size = &body[size_idx..];
    let Some(open) = after_size.find('(') else {
        return (None, None);
    };
    let rest = &after_size[open + 1..];
    let Some(close) = rest.find(')') else {
        return (None, None);
    };
    let pair = &rest[..close];
    let Some((w_str, h_str)) = pair.split_once(',') else {
        return (None, None);
    };
    match (
        parse_gvariant_positive_dim(w_str),
        parse_gvariant_positive_dim(h_str),
    ) {
        (Ok(w), Ok(h)) => (Some(w), Some(h)),
        _ => (None, None),
    }
}

fn extract_optional_restore_token(body: &str) -> Result<Option<String>, CaptureError> {
    let Some(tok_idx) = body.find("'restore_token'") else {
        return Ok(None);
    };
    let after_key = &body[tok_idx + "'restore_token'".len()..];
    let open_quote = after_key.find('\'').ok_or_else(|| {
        CaptureError::Io("malformed restore_token value in Start response".into())
    })?;
    let rest = &after_key[open_quote + 1..];
    let close_quote = rest.find('\'').ok_or_else(|| {
        CaptureError::Io("unterminated restore_token string in Start response".into())
    })?;
    let token = &rest[..close_quote];
    if token.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(token.to_owned()))
}
