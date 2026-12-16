//! Sanitized read-only Tailscale status and transport path inspection.
//!
//! Only aggregate non-identifying fields (`BackendState` and peer counts of direct vs
//! relayed paths) are extracted from `tailscale status --json`. IP addresses, tailnet
//! domains, hostnames, and device identifiers are never stored or emitted.

use crate::inspector::{CommandResult, SystemInspector};
use crate::model::{CapabilityCheck, Platform, SupportStatus, TailscalePathStatus};
use crate::sanitize::{parse_json, sanitize_text};

const MACOS_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// Result of inspecting Tailscale availability and sanitized peer path state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleProbeOutcome {
    /// Capability check entry for the report.
    pub check: CapabilityCheck,
    /// Aggregate peer transport path classification.
    pub path_status: TailscalePathStatus,
    /// Optional non-fatal warning for the report.
    pub warning: Option<String>,
}

/// Inspects local Tailscale status in a strictly read-only, privacy-preserving manner.
#[must_use]
pub fn probe_tailscale(
    inspector: &dyn SystemInspector,
    platform: Platform,
) -> TailscaleProbeOutcome {
    let (source_label, cmd_result) = invoke_tailscale_status(inspector, platform);

    match cmd_result {
        CommandResult::NotFound => TailscaleProbeOutcome {
            check: CapabilityCheck {
                id: "network.tailscale".to_string(),
                category: "network".to_string(),
                status: SupportStatus::Unavailable,
                summary: "Tailscale CLI was not found on this host".to_string(),
                evidence: format!("source={source_label}, binary=not_found"),
                note: "Quickmote requires Tailscale networking; install and sign in to Tailscale before testing peer paths."
                    .to_string(),
            },
            path_status: TailscalePathStatus::Unavailable,
            warning: Some("Tailscale CLI not found; peer path could not be verified.".to_string()),
        },
        CommandResult::Failed(err) => TailscaleProbeOutcome {
            check: CapabilityCheck {
                id: "network.tailscale".to_string(),
                category: "network".to_string(),
                status: SupportStatus::Unknown,
                summary: "Failed to invoke Tailscale CLI".to_string(),
                evidence: format!("source={source_label}, error={}", sanitize_text(&err)),
                note: "Verify Tailscale CLI permissions and daemon availability.".to_string(),
            },
            path_status: TailscalePathStatus::Unknown,
            warning: Some("Tailscale CLI could not be executed.".to_string()),
        },
        CommandResult::Ok(output) => {
            if !output.success {
                let code = output
                    .status_code
                    .map_or_else(|| "signal".to_string(), |c| c.to_string());
                return TailscaleProbeOutcome {
                    check: CapabilityCheck {
                        id: "network.tailscale".to_string(),
                        category: "network".to_string(),
                        status: SupportStatus::Unavailable,
                        summary: "Tailscale daemon is not running or not logged in".to_string(),
                        evidence: format!("source={source_label}, exit_code={code}"),
                        note: "Start and authenticate Tailscale before verifying direct vs relayed peer paths."
                            .to_string(),
                    },
                    path_status: TailscalePathStatus::Unavailable,
                    warning: Some(
                        "Tailscale status returned a non-zero exit code; daemon may be stopped."
                            .to_string(),
                    ),
                };
            }

            parse_tailscale_status_json(&output.stdout, source_label)
        }
    }
}

fn invoke_tailscale_status(
    inspector: &dyn SystemInspector,
    platform: Platform,
) -> (&'static str, CommandResult) {
    let primary = inspector.run_command("tailscale", &["status", "--json"]);
    if !matches!(primary, CommandResult::NotFound) {
        let label = if platform == Platform::MacOs && inspector.path_exists(MACOS_APP_CLI) {
            "cli_in_path_with_app_bundle"
        } else {
            "cli_in_path"
        };
        return (label, primary);
    }

    if platform == Platform::MacOs {
        let app_result = inspector.run_command(MACOS_APP_CLI, &["status", "--json"]);
        if !matches!(app_result, CommandResult::NotFound) {
            return ("macos_app_bundle", app_result);
        }
    }

    ("none", CommandResult::NotFound)
}

fn parse_tailscale_status_json(raw_json: &str, source_label: &str) -> TailscaleProbeOutcome {
    let Ok(root) = parse_json(raw_json) else {
        return TailscaleProbeOutcome {
            check: CapabilityCheck {
                id: "network.tailscale".to_string(),
                category: "network".to_string(),
                status: SupportStatus::Unknown,
                summary: "Tailscale status output could not be parsed as JSON".to_string(),
                evidence: format!("source={source_label}, json_parse=failed"),
                note: "Confirm the installed Tailscale version supports `tailscale status --json`."
                    .to_string(),
            },
            path_status: TailscalePathStatus::Unknown,
            warning: Some("Failed to parse `tailscale status --json` output.".to_string()),
        };
    };

    let backend_state = root
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");

    if backend_state != "Running" {
        return TailscaleProbeOutcome {
            check: CapabilityCheck {
                id: "network.tailscale".to_string(),
                category: "network".to_string(),
                status: SupportStatus::Unavailable,
                summary: format!("Tailscale backend is not running (state: {backend_state})"),
                evidence: format!("source={source_label}, backend_state={backend_state}"),
                note: "Tailscale must be in `Running` state to establish direct peer transport."
                    .to_string(),
            },
            path_status: TailscalePathStatus::Unavailable,
            warning: Some(format!(
                "Tailscale backend state is `{backend_state}`, not `Running`."
            )),
        };
    }

    let mut total_peers = 0usize;
    let mut online_peers = 0usize;
    let mut active_peers = 0usize;
    let mut direct_peers = 0usize;
    let mut active_relayed_peers = 0usize;

    if let Some(peers) = root.get("Peer").and_then(|v| v.as_object()) {
        for (_, peer_val) in peers {
            total_peers += 1;
            let online = peer_val
                .get("Online")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let active = peer_val
                .get("Active")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let has_direct_addr = peer_val
                .get("CurAddr")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            let has_relay = peer_val
                .get("Relay")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());

            if online || active {
                online_peers += 1;
            }
            if active {
                active_peers += 1;
            }
            if (online || active) && has_direct_addr {
                direct_peers += 1;
            } else if active && has_relay {
                active_relayed_peers += 1;
            }
        }
    }

    let (path_status, summary, note) = if direct_peers > 0 {
        (
            TailscalePathStatus::Direct,
            "Tailscale is running with at least one direct peer path observed".to_string(),
            "Observed direct peer state from local Tailscale metadata; end-to-end QUIC latency between target hosts still requires M1 testing."
                .to_string(),
        )
    } else if active_relayed_peers > 0 {
        (
            TailscalePathStatus::Relayed,
            "Tailscale is running, and active peer traffic is currently relayed via DERP"
                .to_string(),
            "Relayed DERP paths increase latency; verify NAT traversal or test active peer traffic between Mac and Ubuntu in M1."
                .to_string(),
        )
    } else if active_peers > 0 {
        (
            TailscalePathStatus::Unknown,
            "Tailscale is running with active peers, but path metadata did not report a direct endpoint or relay"
                .to_string(),
            "Active peers lacked direct endpoint or relay metadata; verify transport path directly between endpoints in M1."
                .to_string(),
        )
    } else if online_peers > 0 {
        (
            TailscalePathStatus::Unknown,
            "Tailscale is running with online peers, but none have active traffic to classify direct vs relayed path"
                .to_string(),
            "Idle Tailscale peers do not negotiate a direct UDP endpoint until traffic flows; verify direct vs relayed path with active peer traffic in M1."
                .to_string(),
        )
    } else {
        (
            TailscalePathStatus::ConnectedNoPeers,
            "Tailscale is running, but no online peers were observed".to_string(),
            "Direct vs relayed path status is only observable when both endpoints are online and exchanging traffic."
                .to_string(),
        )
    };

    TailscaleProbeOutcome {
        check: CapabilityCheck {
            id: "network.tailscale".to_string(),
            category: "network".to_string(),
            status: SupportStatus::Confirmed,
            summary,
            evidence: format!(
                "source={source_label}, backend_state=Running, peers={total_peers}, online={online_peers}, active={active_peers}, direct={direct_peers}, active_relayed={active_relayed_peers}"
            ),
            note,
        },
        path_status,
        warning: None,
    }
}
