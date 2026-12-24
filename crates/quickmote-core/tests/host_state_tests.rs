use std::time::Duration;

use quickmote_core::error::MvpError;
use quickmote_core::host_state::{
    DisplayLayoutSnapshot, DisplayMode, FakeHostStateBackend, HostLifecycleManager,
    HostRestoreSettings, PreSessionState, RestoreOutcome, RestoreTrigger,
    DEFAULT_RESTORE_GRACE_WINDOW,
};

fn sample_original_layout() -> DisplayLayoutSnapshot {
    DisplayLayoutSnapshot {
        displays: vec![
            DisplayMode {
                display_id: "DP-1".to_string(),
                width: 5120,
                height: 1440,
                scale_percent: 100,
                refresh_hz: 120,
                primary: true,
            },
            DisplayMode {
                display_id: "HDMI-1".to_string(),
                width: 1920,
                height: 1080,
                scale_percent: 100,
                refresh_hz: 60,
                primary: false,
            },
        ],
    }
}

fn sample_session_layout() -> DisplayLayoutSnapshot {
    DisplayLayoutSnapshot {
        displays: vec![DisplayMode {
            display_id: "DP-1".to_string(),
            width: 2560,
            height: 1440,
            scale_percent: 100,
            refresh_hz: 60,
            primary: true,
        }],
    }
}

fn pre_session(was_locked: bool) -> PreSessionState {
    PreSessionState {
        was_locked,
        display_layout: sample_original_layout(),
        preserve_open_apps: true,
        keep_user_signed_in: true,
    }
}

#[test]
fn defaults_match_requirements() {
    assert_eq!(DEFAULT_RESTORE_GRACE_WINDOW, Duration::from_secs(120));
    let settings = HostRestoreSettings::default();
    assert!(settings.restore_display_layout);
    assert!(settings.relock_if_previously_locked);
}

#[test]
fn client_cancel_immediately_restores_layout_and_relocks_if_previously_locked() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );

    mgr.on_session_start("macbook-pro", Some(&sample_session_layout()))
        .expect("session start should succeed");
    assert_eq!(mgr.backend().applied_layouts.len(), 1);
    assert!(mgr.backend().restored_layouts.is_empty());
    assert_eq!(mgr.backend().lock_calls, 0);

    let outcome = mgr
        .on_client_cancelled()
        .expect("cancel should succeed")
        .expect("active session should produce RestoreOutcome");

    assert_eq!(
        outcome,
        RestoreOutcome {
            trigger: RestoreTrigger::ClientCancelled,
            restored_layout: true,
            relocked_screen: true,
            preserved_apps: true,
            kept_user_signed_in: true,
        }
    );
    assert_eq!(
        mgr.backend().restored_layouts,
        vec![sample_original_layout()]
    );
    assert_eq!(mgr.backend().lock_calls, 1);
    assert!(!mgr.backend().apps_terminated);
    assert!(!mgr.backend().signed_out);

    // Cancelling again when idle is a no-op
    assert_eq!(mgr.on_client_cancelled().expect("idle cancel"), None);
}

#[test]
fn unlocked_host_is_not_relocked_on_restore_and_settings_are_respected() {
    // 1. Previously unlocked host -> layout restored, NOT locked
    let backend = FakeHostStateBackend::new(pre_session(false));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("macbook-pro", Some(&sample_session_layout()))
        .unwrap();
    let outcome = mgr.on_client_cancelled().unwrap().unwrap();
    assert!(outcome.restored_layout);
    assert!(!outcome.relocked_screen);
    assert_eq!(mgr.backend().lock_calls, 0);

    // 2. Settings disabled -> neither layout restored nor screen relocked even if previously locked
    let backend2 = FakeHostStateBackend::new(pre_session(true));
    let mut mgr2 = HostLifecycleManager::new(
        backend2,
        HostRestoreSettings {
            restore_display_layout: false,
            relock_if_previously_locked: false,
        },
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr2.on_session_start("macbook-pro", Some(&sample_session_layout()))
        .unwrap();
    let outcome2 = mgr2.on_client_cancelled().unwrap().unwrap();
    assert!(!outcome2.restored_layout);
    assert!(!outcome2.relocked_screen);
    assert!(outcome2.preserved_apps);
    assert!(outcome2.kept_user_signed_in);
    assert!(mgr2.backend().restored_layouts.is_empty());
    assert_eq!(mgr2.backend().lock_calls, 0);
}

#[test]
fn disconnect_waits_two_minutes_then_restores_without_client_cancel() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("macbook-pro", Some(&sample_session_layout()))
        .unwrap();

    mgr.on_client_disconnected(10_000);
    // Still inside 2-minute grace window: do NOT restore yet
    assert_eq!(mgr.poll_timeout(10_000).unwrap(), None);
    assert_eq!(mgr.poll_timeout(129_999).unwrap(), None);
    assert!(mgr.backend().restored_layouts.is_empty());
    assert_eq!(mgr.backend().lock_calls, 0);

    // Exactly at 2 minutes (120_000ms): restores state even without cancel message
    let outcome = mgr
        .poll_timeout(130_000)
        .unwrap()
        .expect("timeout should trigger restoration");
    assert_eq!(outcome.trigger, RestoreTrigger::DisconnectTimeout);
    assert!(outcome.restored_layout);
    assert!(outcome.relocked_screen);
    assert!(outcome.preserved_apps);
    assert!(outcome.kept_user_signed_in);
    assert_eq!(
        mgr.backend().restored_layouts,
        vec![sample_original_layout()]
    );
    assert_eq!(mgr.backend().lock_calls, 1);
    assert!(!mgr.backend().apps_terminated);
    assert!(!mgr.backend().signed_out);
}

#[test]
fn same_client_reconnecting_within_grace_window_resumes_without_restoring() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("macbook-pro", Some(&sample_session_layout()))
        .unwrap();

    mgr.on_client_disconnected(1_000);
    assert!(mgr.on_client_reconnected("macbook-pro", 60_000).unwrap());

    // Grace timer cleared; passing 120s later must NOT restore state
    assert_eq!(mgr.poll_timeout(200_000).unwrap(), None);
    assert!(mgr.backend().restored_layouts.is_empty());
    assert_eq!(mgr.backend().lock_calls, 0);
    assert!(!mgr.backend().apps_terminated);
    assert!(!mgr.backend().signed_out);
}

#[test]
fn single_client_exclusivity_and_explicit_control_transfer() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("client-a", Some(&sample_session_layout()))
        .unwrap();

    // Second client attempting to start without transfer is rejected with HostBusy
    let err = mgr
        .on_session_start("client-b", None)
        .expect_err("second client must be rejected while client-a holds session");
    assert!(matches!(err, MvpError::HostBusy(_)));

    // Unconfirmed control transfer is rejected
    let err = mgr
        .request_control_transfer("client-b", false)
        .expect_err("unconfirmed transfer must fail");
    assert!(matches!(err, MvpError::HostBusy(_)));
    assert_eq!(mgr.active_client(), Some("client-a"));

    // Confirmed transfer hands control to client-b without prematurely restoring host state
    mgr.request_control_transfer("client-b", true)
        .expect("confirmed transfer must succeed");
    assert_eq!(mgr.active_client(), Some("client-b"));
    assert!(mgr.backend().restored_layouts.is_empty());
    assert_eq!(mgr.backend().lock_calls, 0);

    // When client-b cancels, original pre-session state captured at session start is restored
    let outcome = mgr.on_client_cancelled().unwrap().unwrap();
    assert!(outcome.restored_layout);
    assert!(outcome.relocked_screen);
    assert_eq!(
        mgr.backend().restored_layouts,
        vec![sample_original_layout()]
    );
}

#[test]
fn reconnect_after_grace_window_expired_is_rejected_and_timeout_still_restores() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("client-a", None).unwrap();
    mgr.on_client_disconnected(5_000);

    // Client attempts reconnect after 120s grace elapsed
    let resumed = mgr.on_client_reconnected("client-a", 125_000).unwrap();
    assert!(!resumed);

    // Timeout poll still restores pre-session state cleanly
    let outcome = mgr.poll_timeout(125_000).unwrap().unwrap();
    assert_eq!(outcome.trigger, RestoreTrigger::DisconnectTimeout);
    assert_eq!(mgr.backend().lock_calls, 1);
}

#[test]
fn host_shutdown_restores_active_session_state() {
    let backend = FakeHostStateBackend::new(pre_session(true));
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("client-a", Some(&sample_session_layout()))
        .unwrap();

    let outcome = mgr.on_host_shutdown().unwrap().unwrap();
    assert_eq!(outcome.trigger, RestoreTrigger::HostShutdown);
    assert!(outcome.restored_layout);
    assert!(outcome.relocked_screen);
    assert_eq!(mgr.active_client(), None);
}

struct FailingLayoutRestoreBackend {
    pre_session: PreSessionState,
    lock_calls: usize,
}

impl quickmote_core::host_state::HostStateBackend for FailingLayoutRestoreBackend {
    fn capture_pre_session_state(&self) -> Result<PreSessionState, MvpError> {
        Ok(self.pre_session.clone())
    }

    fn apply_session_display_layout(
        &mut self,
        _layout: &DisplayLayoutSnapshot,
    ) -> Result<(), MvpError> {
        Ok(())
    }

    fn restore_display_layout(&mut self, _layout: &DisplayLayoutSnapshot) -> Result<(), MvpError> {
        Err(MvpError::HostState(
            "external display disconnected".to_string(),
        ))
    }

    fn lock_screen(&mut self) -> Result<(), MvpError> {
        self.lock_calls += 1;
        Ok(())
    }
}

#[test]
fn display_restore_failure_still_relocks_previously_locked_host() {
    let backend = FailingLayoutRestoreBackend {
        pre_session: pre_session(true),
        lock_calls: 0,
    };
    let mut mgr = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    mgr.on_session_start("client-a", Some(&sample_session_layout()))
        .unwrap();

    let err = mgr
        .on_client_cancelled()
        .expect_err("display restore failure should be surfaced");
    assert!(matches!(err, MvpError::HostState(_)));
    assert_eq!(
        mgr.backend().lock_calls,
        1,
        "previously locked workstation must still be relocked even if display restore fails"
    );
    assert_eq!(mgr.active_client(), None);
}
