use std::collections::VecDeque;

use quickmote_capture::{
    CaptureError, EstablishedPortalSession, InMemoryTokenStore, PersistMode, PortalBackend,
    PortalCursorMode, PortalSessionManager, PortalSessionRequest, PortalSourceType,
    PortalStartResponse, RestoreTokenStore,
};

#[derive(Default)]
struct ScriptedPortalBackend {
    next_session_idx: u32,
    select_outcomes: VecDeque<Result<(), CaptureError>>,
    start_outcomes: VecDeque<Result<PortalStartResponse, CaptureError>>,
    remote_outcomes: VecDeque<Result<u32, CaptureError>>,
    seen_restore_tokens: Vec<Option<String>>,
    created_sessions: Vec<String>,
    closed_sessions: Vec<String>,
}

impl PortalBackend for ScriptedPortalBackend {
    fn create_session(&mut self) -> Result<String, CaptureError> {
        self.next_session_idx += 1;
        let handle = format!(
            "/org/freedesktop/portal/desktop/session/s{}",
            self.next_session_idx
        );
        self.created_sessions.push(handle.clone());
        Ok(handle)
    }

    fn select_sources(
        &mut self,
        _session_handle: &str,
        _req: &PortalSessionRequest,
        restore_token: Option<&str>,
    ) -> Result<(), CaptureError> {
        self.seen_restore_tokens
            .push(restore_token.map(str::to_owned));
        self.select_outcomes.pop_front().unwrap_or(Ok(()))
    }

    fn start(&mut self, _session_handle: &str) -> Result<PortalStartResponse, CaptureError> {
        self.start_outcomes
            .pop_front()
            .unwrap_or(Ok(PortalStartResponse {
                pipewire_node_id: 42,
                width: 1920,
                height: 1080,
                restore_token: None,
                display_picker_shown: false,
            }))
    }

    fn open_pipewire_remote(&mut self, _session_handle: &str) -> Result<u32, CaptureError> {
        self.remote_outcomes.pop_front().unwrap_or(Ok(9))
    }

    fn close_session(&mut self, session_handle: &str) -> Result<(), CaptureError> {
        self.closed_sessions.push(session_handle.to_owned());
        Ok(())
    }
}

fn default_request(allow_interactive_fallback: bool) -> PortalSessionRequest {
    PortalSessionRequest {
        profile: "ubuntu-host".into(),
        source_types: vec![PortalSourceType::Monitor],
        cursor_mode: PortalCursorMode::Embedded,
        persist_mode: PersistMode::UntilRevoked,
        allow_interactive_fallback,
    }
}

#[test]
fn portal_enum_wire_values_match_xdg_screencast_spec() {
    assert_eq!(PersistMode::None.as_u32(), 0);
    assert_eq!(PersistMode::Application.as_u32(), 1);
    assert_eq!(PersistMode::UntilRevoked.as_u32(), 2);

    assert_eq!(PortalSourceType::Monitor.as_u32(), 1);
    assert_eq!(PortalSourceType::Window.as_u32(), 2);
    assert_eq!(PortalSourceType::Virtual.as_u32(), 4);

    assert_eq!(PortalCursorMode::Hidden.as_u32(), 1);
    assert_eq!(PortalCursorMode::Embedded.as_u32(), 2);
    assert_eq!(PortalCursorMode::Metadata.as_u32(), 4);
}

#[test]
fn first_connection_saves_token_and_reconnect_reuses_and_rotates_without_picker() {
    let mut backend = ScriptedPortalBackend::default();
    backend.start_outcomes.push_back(Ok(PortalStartResponse {
        pipewire_node_id: 71,
        width: 2560,
        height: 1440,
        restore_token: Some("tok-initial".into()),
        display_picker_shown: true,
    }));
    backend.remote_outcomes.push_back(Ok(11));

    // Reconnect succeeds with zero display picker and rotates token.
    backend.start_outcomes.push_back(Ok(PortalStartResponse {
        pipewire_node_id: 72,
        width: 2560,
        height: 1440,
        restore_token: Some("tok-rotated".into()),
        display_picker_shown: false,
    }));
    backend.remote_outcomes.push_back(Ok(12));

    let mut manager = PortalSessionManager::new(backend, InMemoryTokenStore::new());
    let req = default_request(false);

    let first: EstablishedPortalSession = manager.establish(&req).expect("first connect");
    assert_eq!(first.pipewire_node_id, 71);
    assert_eq!(first.pipewire_remote_id, 11);
    assert_eq!(first.width, 2560);
    assert_eq!(first.height, 1440);
    assert!(!first.used_restore_token);
    assert!(first.display_picker_shown);
    assert!(!first.rotated_token);
    assert_eq!(
        manager.token_store().load("ubuntu-host").expect("load"),
        Some("tok-initial".into())
    );

    manager.close(&first).expect("close first session");

    let second = manager.establish(&req).expect("zero-picker reconnect");
    assert_eq!(second.pipewire_node_id, 72);
    assert_eq!(second.pipewire_remote_id, 12);
    assert!(second.used_restore_token);
    assert!(!second.display_picker_shown);
    assert!(second.rotated_token);
    assert_eq!(
        manager.backend().seen_restore_tokens,
        vec![None, Some("tok-initial".into())]
    );
    assert_eq!(
        manager
            .token_store()
            .load("ubuntu-host")
            .expect("load rotated"),
        Some("tok-rotated".into())
    );
}

#[test]
fn rejected_token_in_unattended_mode_clears_stale_token_and_does_not_retry() {
    let mut store = InMemoryTokenStore::new();
    store
        .save("ubuntu-host", "stale-tok")
        .expect("seed stale token");

    let mut backend = ScriptedPortalBackend::default();
    backend
        .start_outcomes
        .push_back(Err(CaptureError::RestoreTokenRejected(
            "token revoked by compositor".into(),
        )));

    let mut manager = PortalSessionManager::new(backend, store);
    let err = manager
        .establish(&default_request(false))
        .expect_err("unattended mode must fail cleanly");

    assert!(matches!(err, CaptureError::RestoreTokenRejected(_)));
    assert_eq!(manager.backend().created_sessions.len(), 1);
    assert_eq!(
        manager.backend().closed_sessions,
        manager.backend().created_sessions
    );
    assert_eq!(
        manager.token_store().load("ubuntu-host").expect("cleared"),
        None
    );
}

#[test]
fn rejected_token_with_interactive_fallback_closes_old_session_and_retries_once() {
    let mut store = InMemoryTokenStore::new();
    store
        .save("ubuntu-host", "expired-tok")
        .expect("seed expired token");

    let mut backend = ScriptedPortalBackend::default();
    backend
        .start_outcomes
        .push_back(Err(CaptureError::RestoreTokenRejected("expired".into())));
    backend.start_outcomes.push_back(Ok(PortalStartResponse {
        pipewire_node_id: 99,
        width: 1920,
        height: 1080,
        restore_token: Some("fresh-tok".into()),
        display_picker_shown: true,
    }));
    backend.remote_outcomes.push_back(Ok(15));

    let mut manager = PortalSessionManager::new(backend, store);
    let session = manager
        .establish(&default_request(true))
        .expect("interactive retry should succeed");

    assert_eq!(session.pipewire_node_id, 99);
    assert!(!session.used_restore_token);
    assert!(session.display_picker_shown);
    assert_eq!(manager.backend().created_sessions.len(), 2);
    assert_eq!(
        manager.backend().closed_sessions,
        vec![manager.backend().created_sessions[0].clone()]
    );
    assert_eq!(
        manager.backend().seen_restore_tokens,
        vec![Some("expired-tok".into()), None]
    );
    assert_eq!(
        manager
            .token_store()
            .load("ubuntu-host")
            .expect("fresh saved"),
        Some("fresh-tok".into())
    );
}

#[test]
fn session_state_errors_propagate_close_session_and_preserve_valid_token() {
    let error_cases = [
        CaptureError::SessionLocked("lock screen active".into()),
        CaptureError::NoActiveSession("gdm greeter".into()),
        CaptureError::PermissionDenied("user declined".into()),
        CaptureError::HeadlessNoVirtualOutput("no displays".into()),
    ];

    for expected in error_cases {
        let mut store = InMemoryTokenStore::new();
        store
            .save("ubuntu-host", "good-token")
            .expect("seed valid token");

        let mut backend = ScriptedPortalBackend::default();
        backend.start_outcomes.push_back(Err(expected.clone()));

        let mut manager = PortalSessionManager::new(backend, store);
        let actual = manager
            .establish(&default_request(true))
            .expect_err("error must propagate");

        assert_eq!(actual, expected);
        assert_eq!(
            manager.backend().closed_sessions,
            manager.backend().created_sessions,
            "created session must be closed on failure"
        );
        assert_eq!(
            manager
                .token_store()
                .load("ubuntu-host")
                .expect("token remains intact"),
            Some("good-token".into())
        );
    }
}
