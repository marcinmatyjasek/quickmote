//! Window lifecycle state machine, targeted single-window close invariants, modal attachment
//! tracking, and reconnect brightness dimming/restoration controller.

use std::collections::BTreeMap;
use std::fmt;

use crate::contracts::{SurfaceId, WindowGeneration};

/// High-level lifecycle actions applicable to a Seamless Apps window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowAction {
    /// Make the window visible on the viewer.
    Show,
    /// Focus the window (or its active modal child).
    Focus,
    /// Minimize the window locally on the viewer without closing the remote app.
    MinimizeLocally,
    /// Restore a locally minimized or detached window.
    Restore,
    /// Detach the viewer surface while keeping the remote application running.
    Detach,
    /// Request targeted close of this specific window only.
    CloseTargeted,
}

/// Observable lifecycle state of a tracked remote window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowLifecyclePhase {
    /// Window is visible on the viewer.
    Visible,
    /// Window is visible and currently holds focus.
    Focused,
    /// Window is minimized locally on the viewer.
    MinimizedLocally,
    /// Viewer detached while the remote process stays alive.
    Detached,
    /// Targeted window was closed cleanly.
    Closed,
}

/// User decision when closing a window with unsaved document changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsavedChangesDecision {
    /// Prompt the user before closing.
    Prompt,
    /// User cancelled closing the window.
    Cancel,
    /// User confirmed discarding or saving changes and proceeding with close.
    ConfirmProceed,
}

/// Result of attempting a targeted close on a single window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetedCloseOutcome {
    /// Only the targeted window was closed; sibling windows remain untouched.
    ClosedOnlyTarget {
        /// Surface that was closed.
        surface_id: SurfaceId,
        /// Count of sibling windows belonging to the same process that remained open.
        preserved_siblings: usize,
    },
    /// Window has unsaved changes and requires user confirmation before closing.
    NeedsUnsavedPrompt {
        /// Surface awaiting confirmation.
        surface_id: SurfaceId,
    },
    /// User cancelled closing the window with unsaved changes.
    CancelledByUser {
        /// Surface kept open.
        surface_id: SurfaceId,
    },
    /// Host lacks targeted-close support for this window; safely fell back to detach.
    FallbackDetached {
        /// Surface that was detached instead of terminating the process.
        surface_id: SurfaceId,
    },
}

/// Tracked state for a single remote application window surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSurfaceState {
    /// Opaque window surface identifier.
    pub surface_id: SurfaceId,
    /// Window generation counter.
    pub generation: WindowGeneration,
    /// Owning host process identifier (may be shared across sibling windows).
    pub process_id: u32,
    /// Current lifecycle phase.
    pub phase: WindowLifecyclePhase,
    /// Whether the remote document currently has unsaved edits.
    pub has_unsaved_changes: bool,
    /// Whether the host supports closing this individual window without killing the process.
    pub targeted_close_supported: bool,
    /// Optional parent window if this surface is a child or modal dialog.
    pub parent_surface_id: Option<SurfaceId>,
    /// Ordered list of active child/modal surfaces attached to this window.
    pub modal_children: Vec<SurfaceId>,
}

/// Errors produced by [`WindowLifecycleManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    /// Specified window surface is not registered.
    UnknownSurface(SurfaceId),
    /// Specified window surface is already closed.
    AlreadyClosed(SurfaceId),
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSurface(id) => write!(f, "unknown window surface {id}"),
            Self::AlreadyClosed(id) => write!(f, "window surface {id} is already closed"),
        }
    }
}

impl std::error::Error for LifecycleError {}

/// Manages window lifecycle transitions, modal attachment chains, and targeted-close invariants.
#[derive(Debug, Clone, Default)]
pub struct WindowLifecycleManager {
    surfaces: BTreeMap<SurfaceId, WindowSurfaceState>,
}

impl WindowLifecycleManager {
    /// Creates an empty [`WindowLifecycleManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a tracked window surface.
    pub fn register(&mut self, state: WindowSurfaceState) {
        let id = state.surface_id;
        let parent = state.parent_surface_id;
        self.surfaces.insert(id, state);
        if let Some(parent_id) = parent {
            if let Some(parent_state) = self.surfaces.get_mut(&parent_id) {
                if !parent_state.modal_children.contains(&id) {
                    parent_state.modal_children.push(id);
                }
            }
        }
    }

    /// Returns the state of a tracked window surface.
    #[must_use]
    pub fn get(&self, surface_id: SurfaceId) -> Option<&WindowSurfaceState> {
        self.surfaces.get(&surface_id)
    }

    /// Attaches `child_id` as a modal child of `parent_id`.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleError::UnknownSurface`] if either surface does not exist.
    pub fn attach_modal(
        &mut self,
        parent_id: SurfaceId,
        child_id: SurfaceId,
    ) -> Result<(), LifecycleError> {
        if !self.surfaces.contains_key(&parent_id) {
            return Err(LifecycleError::UnknownSurface(parent_id));
        }
        let child = self
            .surfaces
            .get_mut(&child_id)
            .ok_or(LifecycleError::UnknownSurface(child_id))?;
        child.parent_surface_id = Some(parent_id);
        let parent = self
            .surfaces
            .get_mut(&parent_id)
            .ok_or(LifecycleError::UnknownSurface(parent_id))?;
        if !parent.modal_children.contains(&child_id) {
            parent.modal_children.push(child_id);
        }
        Ok(())
    }

    /// Returns the effective focus target for `surface_id`, redirecting to the top active
    /// modal child when one is attached.
    #[must_use]
    pub fn effective_focus_target(&self, surface_id: SurfaceId) -> Option<SurfaceId> {
        let mut current = surface_id;
        let mut guard = 0usize;
        while guard < 16 {
            guard += 1;
            let state = self.surfaces.get(&current)?;
            let active_modal = state.modal_children.iter().rev().copied().find(|cid| {
                self.surfaces
                    .get(cid)
                    .is_some_and(|c| c.phase != WindowLifecyclePhase::Closed)
            });
            match active_modal {
                Some(next) => current = next,
                None => return Some(current),
            }
        }
        Some(current)
    }

    /// Applies a lifecycle [`WindowAction`] to `surface_id`.
    ///
    /// For [`WindowAction::CloseTargeted`], prefer [`Self::close_targeted`] when unsaved-change
    /// confirmation control is needed; calling `apply_action` with `CloseTargeted` uses
    /// [`UnsavedChangesDecision::Prompt`].
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleError`] if the surface is missing or already closed.
    pub fn apply_action(
        &mut self,
        surface_id: SurfaceId,
        action: WindowAction,
    ) -> Result<WindowLifecyclePhase, LifecycleError> {
        match action {
            WindowAction::CloseTargeted => {
                let _ = self.close_targeted(surface_id, UnsavedChangesDecision::Prompt)?;
                Ok(self
                    .surfaces
                    .get(&surface_id)
                    .map_or(WindowLifecyclePhase::Closed, |s| s.phase))
            }
            WindowAction::Focus => {
                let target = self
                    .effective_focus_target(surface_id)
                    .ok_or(LifecycleError::UnknownSurface(surface_id))?;
                if self.surfaces.get(&target).map(|s| s.phase) == Some(WindowLifecyclePhase::Closed)
                {
                    return Err(LifecycleError::AlreadyClosed(target));
                }
                for state in self.surfaces.values_mut() {
                    if state.phase == WindowLifecyclePhase::Focused {
                        state.phase = WindowLifecyclePhase::Visible;
                    }
                }
                let state = self
                    .surfaces
                    .get_mut(&target)
                    .ok_or(LifecycleError::UnknownSurface(target))?;
                state.phase = WindowLifecyclePhase::Focused;
                Ok(state.phase)
            }
            WindowAction::Show | WindowAction::Restore => {
                let state = self
                    .surfaces
                    .get_mut(&surface_id)
                    .ok_or(LifecycleError::UnknownSurface(surface_id))?;
                if state.phase == WindowLifecyclePhase::Closed {
                    return Err(LifecycleError::AlreadyClosed(surface_id));
                }
                state.phase = WindowLifecyclePhase::Visible;
                Ok(state.phase)
            }
            WindowAction::MinimizeLocally => {
                let state = self
                    .surfaces
                    .get_mut(&surface_id)
                    .ok_or(LifecycleError::UnknownSurface(surface_id))?;
                if state.phase == WindowLifecyclePhase::Closed {
                    return Err(LifecycleError::AlreadyClosed(surface_id));
                }
                state.phase = WindowLifecyclePhase::MinimizedLocally;
                Ok(state.phase)
            }
            WindowAction::Detach => {
                let state = self
                    .surfaces
                    .get_mut(&surface_id)
                    .ok_or(LifecycleError::UnknownSurface(surface_id))?;
                if state.phase == WindowLifecyclePhase::Closed {
                    return Err(LifecycleError::AlreadyClosed(surface_id));
                }
                state.phase = WindowLifecyclePhase::Detached;
                Ok(state.phase)
            }
        }
    }

    /// Executes a targeted single-window close respecting unsaved-change prompts, sibling
    /// window preservation, and safe detach fallback when targeted close is unsupported.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleError`] if `surface_id` is unknown or already closed.
    pub fn close_targeted(
        &mut self,
        surface_id: SurfaceId,
        decision: UnsavedChangesDecision,
    ) -> Result<TargetedCloseOutcome, LifecycleError> {
        let (process_id, has_unsaved, targeted_supported, phase) = {
            let state = self
                .surfaces
                .get(&surface_id)
                .ok_or(LifecycleError::UnknownSurface(surface_id))?;
            (
                state.process_id,
                state.has_unsaved_changes,
                state.targeted_close_supported,
                state.phase,
            )
        };

        if phase == WindowLifecyclePhase::Closed {
            return Err(LifecycleError::AlreadyClosed(surface_id));
        }

        if !targeted_supported {
            if let Some(state) = self.surfaces.get_mut(&surface_id) {
                state.phase = WindowLifecyclePhase::Detached;
            }
            return Ok(TargetedCloseOutcome::FallbackDetached { surface_id });
        }

        if has_unsaved {
            match decision {
                UnsavedChangesDecision::Prompt => {
                    return Ok(TargetedCloseOutcome::NeedsUnsavedPrompt { surface_id });
                }
                UnsavedChangesDecision::Cancel => {
                    return Ok(TargetedCloseOutcome::CancelledByUser { surface_id });
                }
                UnsavedChangesDecision::ConfirmProceed => {}
            }
        }

        if let Some(state) = self.surfaces.get_mut(&surface_id) {
            state.phase = WindowLifecyclePhase::Closed;
            state.has_unsaved_changes = false;
        }

        // Remove from parent's modal list if applicable.
        for state in self.surfaces.values_mut() {
            state.modal_children.retain(|&cid| cid != surface_id);
        }

        let preserved_siblings = self
            .surfaces
            .values()
            .filter(|s| {
                s.surface_id != surface_id
                    && s.process_id == process_id
                    && s.phase != WindowLifecyclePhase::Closed
            })
            .count();

        Ok(TargetedCloseOutcome::ClosedOnlyTarget {
            surface_id,
            preserved_siblings,
        })
    }
}

/// Terminal reason that immediately stops reconnect retries for a window surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReconnectStopReason {
    /// User cancelled reconnection.
    Cancel,
    /// Host session became locked.
    HostLocked,
    /// Access or pairing grant was revoked.
    Revoked,
    /// Remote process exited cleanly or crashed.
    ProcessExited,
}

/// State of the reconnect brightness state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrightnessState {
    /// Normal full-brightness streaming state.
    Normal,
    /// Reconnecting with dimmed display brightness while awaiting a fresh matching frame.
    DimmedReconnecting {
        /// Target window surface being reconnected.
        surface_id: SurfaceId,
        /// Expected window generation.
        expected_generation: WindowGeneration,
        /// Minimum sequence number required for a fresh post-reconnect frame.
        min_fresh_seq: u64,
        /// Number of reconnect attempts performed so far.
        attempts: u32,
    },
    /// Brightness restored strictly after receiving a fresh matching frame.
    RestoredOnFreshFrame {
        /// Restored window surface.
        surface_id: SurfaceId,
        /// Confirmed window generation.
        generation: WindowGeneration,
        /// Sequence number of the fresh frame that cleared the dim state.
        frame_seq: u64,
    },
    /// Reconnect retries stopped immediately due to a terminal event.
    Stopped {
        /// Reason retries were halted.
        reason: ReconnectStopReason,
    },
}

/// Identity metadata attached to an incoming decoded video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameIdentity {
    /// Surface that produced the frame.
    pub surface_id: SurfaceId,
    /// Window generation associated with the frame.
    pub generation: WindowGeneration,
    /// Monotonic frame sequence number.
    pub frame_seq: u64,
    /// Whether this frame was captured after reconnect completed (`false` for cached/stale frames).
    pub is_fresh: bool,
}

/// Controls reconnect dimming and strict fresh-frame brightness restoration.
#[derive(Debug, Clone)]
pub struct ReconnectBrightnessController {
    state: BrightnessState,
    last_normal_seq: u64,
}

impl Default for ReconnectBrightnessController {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectBrightnessController {
    /// Creates a new controller in [`BrightnessState::Normal`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: BrightnessState::Normal,
            last_normal_seq: 0,
        }
    }

    /// Returns the current [`BrightnessState`].
    #[must_use]
    pub const fn state(&self) -> BrightnessState {
        self.state
    }

    /// Returns `true` when the surface should be rendered dimmed.
    #[must_use]
    pub const fn is_dimmed(&self) -> bool {
        matches!(self.state, BrightnessState::DimmedReconnecting { .. })
    }

    /// Returns `true` when reconnect retries are allowed to continue.
    #[must_use]
    pub const fn should_retry(&self) -> bool {
        matches!(self.state, BrightnessState::DimmedReconnecting { .. })
    }

    /// Records a normal frame while connected so the reconnect watermark advances.
    pub fn record_normal_frame(&mut self, frame_seq: u64) {
        if frame_seq > self.last_normal_seq {
            self.last_normal_seq = frame_seq;
        }
        if matches!(self.state, BrightnessState::RestoredOnFreshFrame { .. }) {
            self.state = BrightnessState::Normal;
        }
    }

    /// Transitions into [`BrightnessState::DimmedReconnecting`] when transport drops.
    pub fn begin_reconnect(
        &mut self,
        surface_id: SurfaceId,
        expected_generation: WindowGeneration,
    ) {
        self.state = BrightnessState::DimmedReconnecting {
            surface_id,
            expected_generation,
            min_fresh_seq: self.last_normal_seq.saturating_add(1),
            attempts: 1,
        };
    }

    /// Increments the retry counter when actively reconnecting.
    pub fn record_retry_attempt(&mut self) -> bool {
        if let BrightnessState::DimmedReconnecting { attempts, .. } = &mut self.state {
            *attempts = attempts.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Processes an incoming frame.
    ///
    /// Returns `true` if the frame was accepted as a fresh matching frame that cleared dimming,
    /// or `false` if the frame was stale/mismatched and rejected.
    pub fn on_frame(&mut self, frame: FrameIdentity) -> bool {
        match self.state {
            BrightnessState::DimmedReconnecting {
                surface_id,
                expected_generation,
                min_fresh_seq,
                ..
            } => {
                if frame.is_fresh
                    && frame.surface_id == surface_id
                    && frame.generation == expected_generation
                    && frame.frame_seq >= min_fresh_seq
                {
                    self.last_normal_seq = frame.frame_seq;
                    self.state = BrightnessState::RestoredOnFreshFrame {
                        surface_id: frame.surface_id,
                        generation: frame.generation,
                        frame_seq: frame.frame_seq,
                    };
                    true
                } else {
                    false
                }
            }
            BrightnessState::Normal | BrightnessState::RestoredOnFreshFrame { .. } => {
                if frame.frame_seq > self.last_normal_seq {
                    self.last_normal_seq = frame.frame_seq;
                }
                true
            }
            BrightnessState::Stopped { .. } => false,
        }
    }

    /// Immediately stops reconnect retries on a terminal reason (`Cancel`, `HostLocked`,
    /// `Revoked`, or `ProcessExited`).
    pub fn stop(&mut self, reason: ReconnectStopReason) {
        self.state = BrightnessState::Stopped { reason };
    }
}
