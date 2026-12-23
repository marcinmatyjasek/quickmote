use std::time::Duration;

use quickmote_core::reconnect::{
    ReconnectController, ReconnectDecision, ReconnectPolicy, ReconnectState,
    DEFAULT_RECONNECT_WINDOW,
};

#[test]
fn default_policy_uses_two_minute_window_and_bounded_backoff() {
    assert_eq!(DEFAULT_RECONNECT_WINDOW, Duration::from_secs(120));

    let policy = ReconnectPolicy::default();
    assert_eq!(policy.max_window, Duration::from_secs(120));
    assert_eq!(policy.initial_backoff, Duration::from_millis(250));
    assert_eq!(policy.max_backoff, Duration::from_secs(5));
}

#[test]
fn disconnect_attempts_immediately_then_backs_off_exponentially_up_to_cap() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    assert_eq!(ctrl.state(), &ReconnectState::Connected);

    ctrl.on_disconnect(1_000);
    assert_eq!(
        ctrl.poll(1_000),
        ReconnectDecision::AttemptNow {
            attempt: 1,
            remaining_ms: 120_000,
        }
    );

    // First failure -> 250ms backoff
    let d1 = ctrl.record_attempt_failed(1_000);
    assert_eq!(
        d1,
        ReconnectDecision::Wait {
            delay_ms: 250,
            remaining_ms: 120_000,
        }
    );
    assert_eq!(
        ctrl.poll(1_100),
        ReconnectDecision::Wait {
            delay_ms: 150,
            remaining_ms: 119_900,
        }
    );
    assert_eq!(
        ctrl.poll(1_250),
        ReconnectDecision::AttemptNow {
            attempt: 2,
            remaining_ms: 119_750,
        }
    );

    // Second failure -> 500ms backoff
    assert_eq!(
        ctrl.record_attempt_failed(1_250),
        ReconnectDecision::Wait {
            delay_ms: 500,
            remaining_ms: 119_750,
        }
    );

    // Keep failing until backoff hits the 5000ms cap: 250, 500, 1000, 2000, 4000, 5000, 5000
    let expected_delays = [1_000, 2_000, 4_000, 5_000, 5_000];
    let mut now = 1_750;
    for expected in expected_delays {
        let decision = ctrl.record_attempt_failed(now);
        assert_eq!(
            decision,
            ReconnectDecision::Wait {
                delay_ms: expected,
                remaining_ms: 121_000 - now,
            }
        );
        now += expected;
    }
}

#[test]
fn reconnect_stops_at_two_minute_timeout_and_never_schedules_past_window() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    ctrl.on_disconnect(10_000);

    // Simulate failures up to 118 seconds elapsed (2 seconds remaining < 5s max backoff)
    let mut now = 10_000;
    for _ in 0..6 {
        let _ = ctrl.record_attempt_failed(now);
        now += 5_000;
    }

    // Now jump to 118_000ms elapsed (2_000ms left in window)
    let near_end = 10_000 + 118_000;
    let decision = ctrl.record_attempt_failed(near_end);
    assert_eq!(
        decision,
        ReconnectDecision::Wait {
            delay_ms: 2_000,
            remaining_ms: 2_000,
        }
    );
    if let ReconnectState::Reconnecting {
        next_attempt_at_ms, ..
    } = *ctrl.state()
    {
        assert!(next_attempt_at_ms <= 10_000 + 120_000);
    } else {
        panic!("expected Reconnecting state before timeout");
    }

    // Exactly at 120s elapsed, poll transitions to TimedOut and gives up
    let timeout_decision = ctrl.poll(10_000 + 120_000);
    assert_eq!(
        timeout_decision,
        ReconnectDecision::GiveUpTimeout {
            elapsed_ms: 120_000,
            attempts: 7,
        }
    );
    assert_eq!(
        ctrl.state(),
        &ReconnectState::TimedOut {
            elapsed_ms: 120_000,
            attempts: 7,
        }
    );
    // Subsequent polls stay timed out
    assert_eq!(
        ctrl.poll(10_000 + 130_000),
        ReconnectDecision::GiveUpTimeout {
            elapsed_ms: 120_000,
            attempts: 7,
        }
    );
}

#[test]
fn cancel_immediately_stops_retries() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    ctrl.on_disconnect(500);
    let _ = ctrl.record_attempt_failed(500);

    ctrl.cancel();
    assert_eq!(ctrl.state(), &ReconnectState::Cancelled);
    assert_eq!(ctrl.poll(500), ReconnectDecision::StoppedCancelled);
    assert_eq!(ctrl.poll(5_000), ReconnectDecision::StoppedCancelled);
    assert_eq!(
        ctrl.record_attempt_failed(5_000),
        ReconnectDecision::StoppedCancelled
    );
}

#[test]
fn successful_reconnection_resets_window_and_attempts() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    ctrl.on_disconnect(1_000);
    let _ = ctrl.record_attempt_failed(1_000);
    let _ = ctrl.record_attempt_failed(1_250);

    ctrl.on_reconnected();
    assert_eq!(ctrl.state(), &ReconnectState::Connected);

    // A later disconnect starts fresh from attempt 1 with full 120s window
    ctrl.on_disconnect(50_000);
    assert_eq!(
        ctrl.poll(50_000),
        ReconnectDecision::AttemptNow {
            attempt: 1,
            remaining_ms: 120_000,
        }
    );
    assert_eq!(
        ctrl.record_attempt_failed(50_000),
        ReconnectDecision::Wait {
            delay_ms: 250,
            remaining_ms: 120_000,
        }
    );
}

#[test]
fn duplicate_disconnect_while_reconnecting_preserves_original_deadline() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    ctrl.on_disconnect(1_000);
    let _ = ctrl.record_attempt_failed(1_000);

    // Another disconnect signal 60s later must NOT extend the original 2-minute window
    ctrl.on_disconnect(61_000);
    assert_eq!(
        ctrl.poll(121_000),
        ReconnectDecision::GiveUpTimeout {
            elapsed_ms: 120_000,
            attempts: 1,
        }
    );
}

#[test]
fn failure_recorded_at_deadline_immediately_times_out() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy::default());
    ctrl.on_disconnect(2_000);

    let decision = ctrl.record_attempt_failed(122_000);
    assert_eq!(
        decision,
        ReconnectDecision::GiveUpTimeout {
            elapsed_ms: 120_000,
            attempts: 1,
        }
    );
    assert_eq!(
        ctrl.state(),
        &ReconnectState::TimedOut {
            elapsed_ms: 120_000,
            attempts: 1,
        }
    );
}

#[test]
fn new_disconnect_after_cancel_or_timeout_starts_fresh_window() {
    let mut ctrl = ReconnectController::new(ReconnectPolicy {
        max_window: Duration::from_secs(10),
        initial_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_secs(1),
    });
    ctrl.on_disconnect(0);
    ctrl.cancel();
    assert_eq!(ctrl.poll(1_000), ReconnectDecision::StoppedCancelled);

    ctrl.on_disconnect(5_000);
    assert_eq!(
        ctrl.poll(5_000),
        ReconnectDecision::AttemptNow {
            attempt: 1,
            remaining_ms: 10_000,
        }
    );
}
