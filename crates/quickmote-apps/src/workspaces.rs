//! Portable multi-host workspace definitions, consolidated preflight checks with deduped
//! host-return resumption, and 4-stage live window/workspace handoff coordination.

use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::SurfaceId;

/// Portable application or project launch intent stored independently of local monitor geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLaunchIntent {
    /// Unique intent identifier inside a workspace.
    pub intent_id: String,
    /// Target host device identifier.
    pub host_device_id: String,
    /// Target application identifier.
    pub app_id: String,
    /// Optional project shortcut identifier.
    pub project_shortcut_id: Option<String>,
    /// Optional profile name.
    pub profile_name: Option<String>,
    /// Marked `true` when the target host device was removed, preserving a placeholder.
    pub device_unavailable_placeholder: bool,
}

/// Portable workspace definition containing launch intents (never storing local monitor geometry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDefinition {
    /// Stable workspace identifier.
    pub workspace_id: String,
    /// User-visible workspace name.
    pub name: String,
    /// Ordered portable launch intents across one or more hosts.
    pub intents: Vec<WorkspaceLaunchIntent>,
    /// Optional per-workspace preflight warning suppression flag.
    pub suppress_preflight_warning: bool,
}

/// Manages CRUD, side-effect-free duplication, and device-removal placeholder preservation
/// for [`WorkspaceDefinition`] entries.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceStore {
    workspaces: BTreeMap<String, WorkspaceDefinition>,
    next_copy_seq: u64,
}

impl WorkspaceStore {
    /// Creates an empty [`WorkspaceStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates or replaces a [`WorkspaceDefinition`].
    pub fn upsert(&mut self, definition: WorkspaceDefinition) {
        self.workspaces
            .insert(definition.workspace_id.clone(), definition);
    }

    /// Reads a workspace definition by ID.
    #[must_use]
    pub fn get(&self, workspace_id: &str) -> Option<&WorkspaceDefinition> {
        self.workspaces.get(workspace_id)
    }

    /// Updates a workspace definition using `updater` without touching live windows.
    pub fn update<F>(&mut self, workspace_id: &str, updater: F) -> bool
    where
        F: FnOnce(&mut WorkspaceDefinition),
    {
        if let Some(ws) = self.workspaces.get_mut(workspace_id) {
            updater(ws);
            true
        } else {
            false
        }
    }

    /// Deletes a workspace definition by ID.
    pub fn delete(&mut self, workspace_id: &str) -> Option<WorkspaceDefinition> {
        self.workspaces.remove(workspace_id)
    }

    /// Duplicates an existing workspace definition under a fresh ID and `new_name`
    /// without launching or touching any live windows.
    pub fn duplicate(
        &mut self,
        source_workspace_id: &str,
        new_name: impl Into<String>,
    ) -> Option<WorkspaceDefinition> {
        let source = self.workspaces.get(source_workspace_id)?.clone();
        self.next_copy_seq = self.next_copy_seq.saturating_add(1);
        let copy_id = format!("{}-copy-{}", source.workspace_id, self.next_copy_seq);
        let cloned = WorkspaceDefinition {
            workspace_id: copy_id.clone(),
            name: new_name.into(),
            intents: source.intents,
            suppress_preflight_warning: source.suppress_preflight_warning,
        };
        self.workspaces.insert(copy_id, cloned.clone());
        Some(cloned)
    }

    /// Marks intents targeting a removed host device as unavailable placeholders rather than
    /// destroying the workspace definition.
    pub fn mark_device_removed(&mut self, removed_device_id: &str) -> usize {
        let mut affected = 0;
        for ws in self.workspaces.values_mut() {
            for intent in &mut ws.intents {
                if intent.host_device_id == removed_device_id
                    && !intent.device_unavailable_placeholder
                {
                    intent.device_unavailable_placeholder = true;
                    affected += 1;
                }
            }
        }
        affected
    }

    /// Lists all stored workspace definitions.
    #[must_use]
    pub fn list(&self) -> Vec<&WorkspaceDefinition> {
        self.workspaces.values().collect()
    }
}

/// Host readiness snapshot supplied to [`WorkspacePreflight`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPreflightSnapshot {
    /// Host device identifier.
    pub host_device_id: String,
    /// Whether the host is currently reachable online.
    pub reachable: bool,
    /// Whether the offline host can be woken via Wake-on-LAN or relay.
    pub wake_eligible: bool,
    /// Whether the user has launch permission on this host.
    pub permitted: bool,
    /// Installed application IDs available on this host.
    pub installed_apps: BTreeSet<String>,
}

/// Readiness assessment for an individual workspace intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntentPreflightStatus {
    /// Host is online, permitted, and application is installed.
    Ready,
    /// Host is offline but eligible for wake.
    HostOfflineWakeEligible,
    /// Host is offline and not eligible for wake.
    HostOfflineUnavailable,
    /// Device was removed (unavailable placeholder).
    DeviceRemovedPlaceholder,
    /// User lacks permission on the target host.
    PermissionDenied,
    /// Application is missing on the target host.
    MissingApp,
}

/// Single-choice action presented by the consolidated preflight summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreflightAction {
    /// Launch all ready intents and place offline intents into waiting placeholders.
    LaunchAvailable,
    /// Send wake requests to wake-eligible offline hosts and launch ready intents.
    WakeEligible,
    /// Cancel launching this workspace.
    Cancel,
}

/// Consolidated single summary returned by [`WorkspacePreflight::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePreflightSummary {
    /// Workspace evaluated.
    pub workspace_id: String,
    /// Per-intent status breakdown (`intent_id -> status`).
    pub intent_statuses: BTreeMap<String, IntentPreflightStatus>,
    /// Intent IDs immediately ready to launch.
    pub ready_intents: Vec<String>,
    /// Host IDs eligible for wake.
    pub wake_eligible_hosts: Vec<String>,
    /// Intent IDs placed into waiting placeholders pending host recovery.
    pub waiting_placeholders: Vec<String>,
    /// Available user actions (`LaunchAvailable`, `WakeEligible`, `Cancel`).
    pub available_actions: Vec<PreflightAction>,
    /// Whether the preflight warning banner should be shown to the user.
    pub should_show_warning: bool,
}

/// Evaluates workspace preflight readiness, tracks waiting placeholders, and deduplicates
/// launches when offline hosts return online.
#[derive(Debug, Clone, Default)]
pub struct WorkspacePreflight {
    global_suppress_warnings: bool,
    waiting_by_host: BTreeMap<String, BTreeSet<String>>,
    resumed_intents: BTreeSet<(String, String)>,
}

impl WorkspacePreflight {
    /// Creates a new [`WorkspacePreflight`] coordinator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets global warning suppression across all workspaces.
    pub fn set_global_suppress_warnings(&mut self, suppress: bool) {
        self.global_suppress_warnings = suppress;
    }

    /// Evaluates `workspace` against current `hosts` and produces ONE consolidated summary.
    pub fn evaluate(
        &mut self,
        workspace: &WorkspaceDefinition,
        hosts: &BTreeMap<String, HostPreflightSnapshot>,
    ) -> WorkspacePreflightSummary {
        let mut intent_statuses = BTreeMap::new();
        let mut ready_intents = Vec::new();
        let mut wake_hosts_set = BTreeSet::new();
        let mut waiting_placeholders = Vec::new();
        let mut has_issues = false;

        for intent in &workspace.intents {
            let status = if intent.device_unavailable_placeholder {
                has_issues = true;
                IntentPreflightStatus::DeviceRemovedPlaceholder
            } else if let Some(host) = hosts.get(&intent.host_device_id) {
                if !host.permitted {
                    has_issues = true;
                    IntentPreflightStatus::PermissionDenied
                } else if !host.reachable {
                    has_issues = true;
                    waiting_placeholders.push(intent.intent_id.clone());
                    self.waiting_by_host
                        .entry(intent.host_device_id.clone())
                        .or_default()
                        .insert(intent.intent_id.clone());
                    if host.wake_eligible {
                        wake_hosts_set.insert(intent.host_device_id.clone());
                        IntentPreflightStatus::HostOfflineWakeEligible
                    } else {
                        IntentPreflightStatus::HostOfflineUnavailable
                    }
                } else if !host.installed_apps.contains(&intent.app_id) {
                    has_issues = true;
                    IntentPreflightStatus::MissingApp
                } else {
                    ready_intents.push(intent.intent_id.clone());
                    IntentPreflightStatus::Ready
                }
            } else {
                has_issues = true;
                waiting_placeholders.push(intent.intent_id.clone());
                self.waiting_by_host
                    .entry(intent.host_device_id.clone())
                    .or_default()
                    .insert(intent.intent_id.clone());
                IntentPreflightStatus::HostOfflineUnavailable
            };
            intent_statuses.insert(intent.intent_id.clone(), status);
        }

        let wake_eligible_hosts: Vec<String> = wake_hosts_set.into_iter().collect();
        let mut available_actions = Vec::new();
        if !ready_intents.is_empty() {
            available_actions.push(PreflightAction::LaunchAvailable);
        }
        if !wake_eligible_hosts.is_empty() {
            available_actions.push(PreflightAction::WakeEligible);
        }
        available_actions.push(PreflightAction::Cancel);

        let should_show_warning =
            has_issues && !self.global_suppress_warnings && !workspace.suppress_preflight_warning;

        WorkspacePreflightSummary {
            workspace_id: workspace.workspace_id.clone(),
            intent_statuses,
            ready_intents,
            wake_eligible_hosts,
            waiting_placeholders,
            available_actions,
            should_show_warning,
        }
    }

    /// Returns waiting intent IDs to resume once `host_device_id` comes back online,
    /// guaranteeing each waiting intent is resumed at most once (deduped resumption).
    pub fn on_host_returned(&mut self, host_device_id: &str) -> Vec<String> {
        let Some(waiting) = self.waiting_by_host.remove(host_device_id) else {
            return Vec::new();
        };
        let mut to_launch = Vec::new();
        for intent_id in waiting {
            if self
                .resumed_intents
                .insert((host_device_id.to_string(), intent_id.clone()))
            {
                to_launch.push(intent_id);
            }
        }
        to_launch
    }
}

/// Atomic window group carried together during live handoff (parent + attached modal dialogs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffWindowGroup {
    /// Host device owning this window group.
    pub host_device_id: String,
    /// Parent window surface identifier.
    pub parent_surface: SurfaceId,
    /// Attached child/modal dialog surface identifiers carried intact with the parent.
    pub dialog_surfaces: Vec<SurfaceId>,
}

/// Deterministic 4-stage live handoff progression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandoffStage {
    /// Stage 1: Prepare destination viewer decoders and stream subscriptions.
    PrepareDestination,
    /// Stage 2: Confirm fresh first frame rendered on destination for every window group.
    ConfirmFirstFrame,
    /// Stage 3: Atomically transfer active input/control authority to destination.
    AtomicControlTransfer,
    /// Stage 4: Release source viewer streams cleanly.
    ReleaseSource,
    /// Handoff finished cleanly; destination holds control and source is released.
    Completed,
    /// Handoff aborted before control transfer; source viewer remains fully intact.
    AbortedRetainingSource,
}

/// Live state of an in-flight or completed handoff operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRecord {
    /// Idempotent handoff identifier.
    pub handoff_id: String,
    /// Source viewer device identifier.
    pub source_device_id: String,
    /// Destination viewer device identifier.
    pub destination_device_id: String,
    /// Atomic window groups (single window or multi-host workspace) being handed off.
    pub window_groups: Vec<HandoffWindowGroup>,
    /// Current stage.
    pub stage: HandoffStage,
    /// Whether the source viewer still holds active control and live streams.
    pub source_retained: bool,
    /// Whether the destination viewer has been granted control authority.
    pub destination_has_control: bool,
    /// Optional failure reason if aborted.
    pub failure_reason: Option<String>,
}

/// Coordinates single-window and multi-host workspace live handoffs through
/// `PrepareDestination -> ConfirmFirstFrame -> AtomicControlTransfer -> ReleaseSource`,
/// preserving parent+dialog groups, retaining source on any failure, and guaranteeing
/// idempotent retries.
#[derive(Debug, Clone, Default)]
pub struct LiveHandoffCoordinator {
    records: BTreeMap<String, HandoffRecord>,
}

impl LiveHandoffCoordinator {
    /// Creates a new [`LiveHandoffCoordinator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts (or idempotently returns an existing) handoff operation for `handoff_id`.
    pub fn begin_handoff(
        &mut self,
        handoff_id: impl Into<String>,
        source_device_id: impl Into<String>,
        destination_device_id: impl Into<String>,
        window_groups: Vec<HandoffWindowGroup>,
    ) -> HandoffRecord {
        let id = handoff_id.into();
        if let Some(existing) = self.records.get(&id) {
            // Idempotent retry: return existing record without creating duplicate handoffs.
            return existing.clone();
        }
        let record = HandoffRecord {
            handoff_id: id.clone(),
            source_device_id: source_device_id.into(),
            destination_device_id: destination_device_id.into(),
            window_groups,
            stage: HandoffStage::PrepareDestination,
            source_retained: true,
            destination_has_control: false,
            failure_reason: None,
        };
        self.records.insert(id, record.clone());
        record
    }

    /// Advances `handoff_id` cleanly through the 4-stage state machine.
    pub fn advance(&mut self, handoff_id: &str) -> Option<HandoffRecord> {
        let record = self.records.get_mut(handoff_id)?;
        match record.stage {
            HandoffStage::PrepareDestination => {
                record.stage = HandoffStage::ConfirmFirstFrame;
            }
            HandoffStage::ConfirmFirstFrame => {
                record.stage = HandoffStage::AtomicControlTransfer;
                record.destination_has_control = true;
            }
            HandoffStage::AtomicControlTransfer => {
                record.stage = HandoffStage::ReleaseSource;
                record.source_retained = false;
            }
            HandoffStage::ReleaseSource => {
                record.stage = HandoffStage::Completed;
                record.source_retained = false;
                record.destination_has_control = true;
            }
            HandoffStage::Completed | HandoffStage::AbortedRetainingSource => {}
        }
        Some(record.clone())
    }

    /// Records a target failure during preparation or first-frame confirmation, immediately
    /// aborting while strictly retaining the source viewer intact.
    pub fn fail_target(
        &mut self,
        handoff_id: &str,
        reason: impl Into<String>,
    ) -> Option<HandoffRecord> {
        let record = self.records.get_mut(handoff_id)?;
        if matches!(
            record.stage,
            HandoffStage::PrepareDestination | HandoffStage::ConfirmFirstFrame
        ) {
            record.stage = HandoffStage::AbortedRetainingSource;
            record.source_retained = true;
            record.destination_has_control = false;
            record.failure_reason = Some(reason.into());
        }
        Some(record.clone())
    }

    /// Retries a previously aborted handoff idempotently from `PrepareDestination`.
    pub fn retry_aborted(&mut self, handoff_id: &str) -> Option<HandoffRecord> {
        let record = self.records.get_mut(handoff_id)?;
        if record.stage == HandoffStage::AbortedRetainingSource {
            record.stage = HandoffStage::PrepareDestination;
            record.source_retained = true;
            record.destination_has_control = false;
            record.failure_reason = None;
        }
        Some(record.clone())
    }

    /// Retrieves a handoff record by identifier.
    #[must_use]
    pub fn get(&self, handoff_id: &str) -> Option<&HandoffRecord> {
        self.records.get(handoff_id)
    }
}
