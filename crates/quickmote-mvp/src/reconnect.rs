//! Client automatic reconnection controller (2-minute window with immediate cancel).

use std::time::Duration;

/// Default maximum reconnection window after a network interruption (2 minutes).
pub const DEFAULT_RECONNECT_WINDOW: Duration = Duration::from_secs(120);

/// Policy controlling automatic client reconnection attempts after a disconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Maximum time the client keeps trying to reconnect before giving up.
    pub max_window: Duration,
    /// Backoff delay after the first failed attempt.
    pub initial_backoff: Duration,
    /// Upper bound on exponential backoff delay between attempts.
    pub max_backoff: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_window: DEFAULT_RECONNECT_WINDOW,
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(5),
        }
    }
}

/// Current state of the client reconnection state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectState {
    /// Session is connected and no reconnection is in progress.
    Connected,
    /// Actively retrying within the allowed reconnection window.
    Reconnecting {
        /// Monotonic timestamp (ms) when the disconnect was first detected.
        started_at_ms: u64,
        /// Number of failed reconnection attempts recorded so far.
        attempts: u32,
        /// Monotonic timestamp (ms) at which the next attempt may run.
        next_attempt_at_ms: u64,
    },
    /// Reconnection was explicitly cancelled by the user.
    Cancelled,
    /// Reconnection stopped because the allowed window elapsed.
    TimedOut {
        /// Total elapsed time (ms) since disconnect when timing out.
        elapsed_ms: u64,
        /// Number of failed attempts made before timing out.
        attempts: u32,
    },
}

/// Action returned by [`ReconnectController`] for the caller's event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectDecision {
    /// Wait before attempting again (or remain idle while connected).
    Wait {
        /// Milliseconds to wait before the next attempt.
        delay_ms: u64,
        /// Milliseconds remaining in the reconnection window.
        remaining_ms: u64,
    },
    /// Issue a reconnection attempt immediately.
    AttemptNow {
        /// 1-based attempt number for this reconnection attempt.
        attempt: u32,
        /// Milliseconds remaining in the reconnection window.
        remaining_ms: u64,
    },
    /// Stop retrying because the reconnection window expired.
    GiveUpTimeout {
        /// Total elapsed time (ms) since disconnect.
        elapsed_ms: u64,
        /// Total failed attempts recorded.
        attempts: u32,
    },
    /// Stop retrying because the user cancelled reconnection.
    StoppedCancelled,
}

/// Deterministic, monotonic-clock state machine managing client auto-reconnection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectController {
    policy: ReconnectPolicy,
    state: ReconnectState,
}

impl ReconnectController {
    /// Creates a new controller starting in [`ReconnectState::Connected`].
    #[must_use]
    pub fn new(policy: ReconnectPolicy) -> Self {
        Self {
            policy,
            state: ReconnectState::Connected,
        }
    }

    /// Returns the active [`ReconnectPolicy`].
    #[must_use]
    pub fn policy(&self) -> &ReconnectPolicy {
        &self.policy
    }

    /// Returns the current [`ReconnectState`].
    #[must_use]
    pub fn state(&self) -> &ReconnectState {
        &self.state
    }

    /// Transitions into [`ReconnectState::Reconnecting`] using `now_ms` as the window start.
    ///
    /// If already reconnecting, preserves the original `started_at_ms` deadline so duplicate
    /// disconnect notifications cannot extend the maximum window.
    pub fn on_disconnect(&mut self, now_ms: u64) {
        if matches!(self.state, ReconnectState::Reconnecting { .. }) {
            return;
        }
        self.state = ReconnectState::Reconnecting {
            started_at_ms: now_ms,
            attempts: 0,
            next_attempt_at_ms: now_ms,
        };
    }

    /// Evaluates the next reconnection decision at monotonic timestamp `now_ms`.
    pub fn poll(&mut self, now_ms: u64) -> ReconnectDecision {
        match self.state {
            ReconnectState::Connected => ReconnectDecision::Wait {
                delay_ms: 0,
                remaining_ms: 0,
            },
            ReconnectState::Cancelled => ReconnectDecision::StoppedCancelled,
            ReconnectState::TimedOut {
                elapsed_ms,
                attempts,
            } => ReconnectDecision::GiveUpTimeout {
                elapsed_ms,
                attempts,
            },
            ReconnectState::Reconnecting {
                started_at_ms,
                attempts,
                next_attempt_at_ms,
            } => {
                let window_ms = duration_to_ms(self.policy.max_window);
                let elapsed_ms = now_ms.saturating_sub(started_at_ms);
                if elapsed_ms >= window_ms {
                    self.state = ReconnectState::TimedOut {
                        elapsed_ms,
                        attempts,
                    };
                    return ReconnectDecision::GiveUpTimeout {
                        elapsed_ms,
                        attempts,
                    };
                }

                let remaining_ms = window_ms - elapsed_ms;
                if now_ms >= next_attempt_at_ms {
                    ReconnectDecision::AttemptNow {
                        attempt: attempts.saturating_add(1),
                        remaining_ms,
                    }
                } else {
                    ReconnectDecision::Wait {
                        delay_ms: next_attempt_at_ms - now_ms,
                        remaining_ms,
                    }
                }
            }
        }
    }

    /// Records a failed reconnection attempt at `now_ms` and schedules the next backoff.
    pub fn record_attempt_failed(&mut self, now_ms: u64) -> ReconnectDecision {
        match self.state {
            ReconnectState::Connected => ReconnectDecision::Wait {
                delay_ms: 0,
                remaining_ms: 0,
            },
            ReconnectState::Cancelled => ReconnectDecision::StoppedCancelled,
            ReconnectState::TimedOut {
                elapsed_ms,
                attempts,
            } => ReconnectDecision::GiveUpTimeout {
                elapsed_ms,
                attempts,
            },
            ReconnectState::Reconnecting {
                started_at_ms,
                attempts,
                ..
            } => {
                let new_attempts = attempts.saturating_add(1);
                let window_ms = duration_to_ms(self.policy.max_window);
                let elapsed_ms = now_ms.saturating_sub(started_at_ms);
                if elapsed_ms >= window_ms {
                    self.state = ReconnectState::TimedOut {
                        elapsed_ms,
                        attempts: new_attempts,
                    };
                    return ReconnectDecision::GiveUpTimeout {
                        elapsed_ms,
                        attempts: new_attempts,
                    };
                }

                let remaining_ms = window_ms - elapsed_ms;
                let backoff_ms = self.backoff_for_failure(new_attempts);
                let deadline_ms = started_at_ms.saturating_add(window_ms);
                let next_attempt_at_ms = now_ms.saturating_add(backoff_ms).min(deadline_ms);
                let delay_ms = next_attempt_at_ms.saturating_sub(now_ms);

                self.state = ReconnectState::Reconnecting {
                    started_at_ms,
                    attempts: new_attempts,
                    next_attempt_at_ms,
                };

                ReconnectDecision::Wait {
                    delay_ms,
                    remaining_ms,
                }
            }
        }
    }

    /// Marks the session as reconnected, resetting attempt counters and deadline state.
    pub fn on_reconnected(&mut self) {
        self.state = ReconnectState::Connected;
    }

    /// Immediately cancels reconnection; all subsequent polls return [`ReconnectDecision::StoppedCancelled`].
    pub fn cancel(&mut self) {
        self.state = ReconnectState::Cancelled;
    }

    fn backoff_for_failure(&self, failed_attempts: u32) -> u64 {
        let initial_ms = duration_to_ms(self.policy.initial_backoff);
        let max_ms = duration_to_ms(self.policy.max_backoff);
        let shift = failed_attempts.saturating_sub(1).min(63);
        let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        initial_ms.saturating_mul(factor).min(max_ms)
    }
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
