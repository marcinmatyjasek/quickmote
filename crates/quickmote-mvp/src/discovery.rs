//! Tailscale peer discovery and paired/favorite/manual device catalog.

use quickmote_probe::sanitize::{parse_json, JsonValue};

use crate::error::MvpError;
use crate::trust::{DevicePermissions, PairedDevice};

/// Peer discovered from `tailscale status --json`.
#[derive(Debug, Clone, PartialEq)]
pub struct TailscalePeer {
    /// Tailscale node identifier (falls back to the map key when `ID` is absent).
    pub id: String,
    /// Short Tailscale hostname (`HostName`).
    pub hostname: String,
    /// MagicDNS name (`DNSName`) without trailing dot.
    pub dns_name: String,
    /// Assigned Tailscale IPv4 and/or IPv6 addresses (`TailscaleIPs`).
    pub tailscale_ips: Vec<String>,
    /// Whether Tailscale currently reports the peer as online (`Online`).
    pub online: bool,
    /// Transport path classification: `Some(true)` for direct (`CurAddr`), `Some(false)` when only
    /// a DERP relay (`Relay`) is present, or `None` when neither is known.
    pub direct_path: Option<bool>,
    /// Optional DERP relay region code reported by Tailscale.
    pub relay: Option<String>,
    /// Operating system label reported by Tailscale (`OS`).
    pub os: String,
    /// Optional measured peer latency in milliseconds when available.
    pub latency_ms: Option<f64>,
}

/// Parses `tailscale status --json` output into a deterministically ordered list of
/// [`TailscalePeer`] records.
///
/// The local `"Self"` node is excluded even if it appears inside the `"Peer"` map. Missing or
/// `null` `"Peer"` fields produce an empty list.
///
/// # Errors
///
/// Returns [`MvpError::InvalidInput`] if `raw` is not a valid JSON object or if `"Peer"` is
/// neither an object nor `null`.
pub fn parse_tailscale_status_json(raw: &str) -> Result<Vec<TailscalePeer>, MvpError> {
    let root = parse_json(raw)
        .map_err(|err| MvpError::InvalidInput(format!("invalid tailscale status JSON: {err}")))?;

    if root.as_object().is_none() {
        return Err(MvpError::InvalidInput(
            "tailscale status JSON root must be an object".to_string(),
        ));
    }

    let self_id = root
        .get("Self")
        .and_then(|v| v.get("ID"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let peers_obj = match root.get("Peer") {
        None | Some(JsonValue::Null) => return Ok(Vec::new()),
        Some(value) => value.as_object().ok_or_else(|| {
            MvpError::InvalidInput("tailscale status `Peer` field must be an object".to_string())
        })?,
    };

    let mut peers = Vec::new();
    for (peer_key, peer_val) in peers_obj {
        if peer_val.as_object().is_none() {
            continue;
        }

        let id = peer_val
            .get("ID")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(peer_key.as_str())
            .to_string();

        if self_id == Some(id.as_str()) {
            continue;
        }

        let hostname = peer_val
            .get("HostName")
            .and_then(|v| v.as_str())
            .map_or_else(String::new, |s| s.trim().to_string());

        let dns_name = peer_val
            .get("DNSName")
            .and_then(|v| v.as_str())
            .map_or_else(String::new, |s| s.trim().trim_end_matches('.').to_string());

        let tailscale_ips = peer_val
            .get("TailscaleIPs")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let online = peer_val
            .get("Online")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let has_cur_addr = peer_val
            .get("CurAddr")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());

        let relay = peer_val
            .get("Relay")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let direct_path = if has_cur_addr {
            Some(true)
        } else if relay.is_some() {
            Some(false)
        } else {
            None
        };

        let os = peer_val
            .get("OS")
            .and_then(|v| v.as_str())
            .map_or_else(String::new, |s| s.trim().to_string());

        let latency_ms = match peer_val.get("LatencyMs") {
            Some(JsonValue::Number(num)) => num.parse::<f64>().ok(),
            _ => None,
        };

        peers.push(TailscalePeer {
            id,
            hostname,
            dns_name,
            tailscale_ips,
            online,
            direct_path,
            relay,
            os,
            latency_ms,
        });
    }

    peers.sort_by(|a, b| {
        a.hostname
            .to_ascii_lowercase()
            .cmp(&b.hostname.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(peers)
}

/// Unified device catalog row merging paired devices, manual entries, and Tailscale peers.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    /// Stable device identifier (paired device ID or discovered Tailscale node ID).
    pub device_id: String,
    /// Human-readable device name shown in the device list.
    pub name: String,
    /// Primary address (`ip` or `ip:port`) when known.
    pub address: Option<String>,
    /// Whether this device has an active (non-revoked) pairing record.
    pub paired: bool,
    /// Whether the user marked this paired device as a favorite.
    pub favorite: bool,
    /// Whether Tailscale currently reports the device as online.
    pub online: bool,
    /// Connection path label: `"direct"`, `"relayed"`, `"manual"`, or `"unknown"`.
    pub connection_type: String,
    /// Measured peer latency in milliseconds when known.
    pub latency_ms: Option<f64>,
    /// Granted permissions for paired devices (`None` for unpaired peers).
    pub permissions: Option<DevicePermissions>,
    /// Whether the user can initiate a Quickmote session immediately without pairing first.
    pub can_connect: bool,
    /// Whether Wake-on-LAN is available (`false` in MVP; planned for post-MVP 0.3).
    pub can_wake: bool,
}

/// Merged, searchable device catalog shown in the Quickmote main window, tray menu, and CLI.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceCatalog {
    entries: Vec<CatalogEntry>,
}

impl DeviceCatalog {
    /// Builds a deduplicated [`DeviceCatalog`] by merging active paired devices with discovered
    /// [`TailscalePeer`] entries.
    ///
    /// - Revoked [`PairedDevice`] records are excluded from paired entries (if the host still
    ///   appears on Tailscale, it is shown only as an unpaired peer with `can_connect == false`).
    /// - Paired devices match discovered Tailscale peers by IP address, hostname, DNS name, or
    ///   device ID without emitting duplicate rows.
    /// - Paired devices not present in Tailscale discovery are represented as `"manual"` entries.
    #[must_use]
    pub fn build(paired: &[PairedDevice], discovered: &[TailscalePeer]) -> Self {
        let mut matched_peers = vec![false; discovered.len()];
        let mut entries = Vec::new();

        for dev in paired.iter().filter(|dev| !dev.revoked) {
            let matched_idx = discovered.iter().enumerate().find_map(|(idx, peer)| {
                if !matched_peers[idx] && matches_paired_to_peer(dev, peer) {
                    Some(idx)
                } else {
                    None
                }
            });

            if let Some(idx) = matched_idx {
                matched_peers[idx] = true;
                let peer = &discovered[idx];
                let address = dev
                    .address
                    .clone()
                    .or_else(|| peer.tailscale_ips.first().cloned());
                let connection_type = peer_connection_type(peer).to_string();
                let can_connect = peer.online
                    && dev.permissions.contains(DevicePermissions::VIEW)
                    && address.is_some();

                entries.push(CatalogEntry {
                    device_id: dev.device_id.clone(),
                    name: dev.name.clone(),
                    address,
                    paired: true,
                    favorite: dev.favorite,
                    online: peer.online,
                    connection_type,
                    latency_ms: peer.latency_ms,
                    permissions: Some(dev.permissions),
                    can_connect,
                    can_wake: false,
                });
            } else {
                let connection_type = if dev.address.is_some() {
                    "manual"
                } else {
                    "unknown"
                };
                let can_connect =
                    dev.address.is_some() && dev.permissions.contains(DevicePermissions::VIEW);

                entries.push(CatalogEntry {
                    device_id: dev.device_id.clone(),
                    name: dev.name.clone(),
                    address: dev.address.clone(),
                    paired: true,
                    favorite: dev.favorite,
                    online: false,
                    connection_type: connection_type.to_string(),
                    latency_ms: None,
                    permissions: Some(dev.permissions),
                    can_connect,
                    can_wake: false,
                });
            }
        }

        for (idx, peer) in discovered.iter().enumerate() {
            if matched_peers[idx] {
                continue;
            }
            let name = if !peer.hostname.is_empty() {
                peer.hostname.clone()
            } else if !peer.dns_name.is_empty() {
                peer.dns_name.clone()
            } else {
                peer.id.clone()
            };

            entries.push(CatalogEntry {
                device_id: peer.id.clone(),
                name,
                address: peer.tailscale_ips.first().cloned(),
                paired: false,
                favorite: false,
                online: peer.online,
                connection_type: peer_connection_type(peer).to_string(),
                latency_ms: peer.latency_ms,
                permissions: None,
                can_connect: false,
                can_wake: false,
            });
        }

        entries.sort_by(|a, b| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| b.paired.cmp(&a.paired))
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.device_id.cmp(&b.device_id))
        });

        Self { entries }
    }

    /// Returns all entries in deterministic display order.
    #[must_use]
    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    /// Returns paired devices marked as favorites.
    #[must_use]
    pub fn favorites(&self) -> Vec<&CatalogEntry> {
        self.entries.iter().filter(|entry| entry.favorite).collect()
    }

    /// Returns all catalog entries that are not marked as favorites.
    #[must_use]
    pub fn other_devices(&self) -> Vec<&CatalogEntry> {
        self.entries
            .iter()
            .filter(|entry| !entry.favorite)
            .collect()
    }

    /// Searches catalog entries using a case-insensitive substring match against `name`,
    /// `address`, or `device_id`. An empty or whitespace-only query returns all entries.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&CatalogEntry> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|entry| {
                entry.name.to_ascii_lowercase().contains(&needle)
                    || entry.device_id.to_ascii_lowercase().contains(&needle)
                    || entry
                        .address
                        .as_deref()
                        .is_some_and(|addr| addr.to_ascii_lowercase().contains(&needle))
            })
            .collect()
    }
}

fn peer_connection_type(peer: &TailscalePeer) -> &'static str {
    match peer.direct_path {
        Some(true) => "direct",
        Some(false) => "relayed",
        None => "unknown",
    }
}

fn matches_paired_to_peer(dev: &PairedDevice, peer: &TailscalePeer) -> bool {
    if dev.device_id == peer.id {
        return true;
    }

    if let Some(addr) = dev.address.as_deref() {
        let host = extract_host_from_addr(addr);
        if !host.is_empty() {
            let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
            if peer
                .tailscale_ips
                .iter()
                .any(|ip| ip.eq_ignore_ascii_case(&host_lower))
            {
                return true;
            }
            if !peer.hostname.is_empty() && peer.hostname.eq_ignore_ascii_case(&host_lower) {
                return true;
            }
            if !peer.dns_name.is_empty()
                && peer
                    .dns_name
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(&host_lower)
            {
                return true;
            }
        }
    }

    let name_trimmed = dev.name.trim();
    if !name_trimmed.is_empty() {
        if !peer.hostname.is_empty() && peer.hostname.eq_ignore_ascii_case(name_trimmed) {
            return true;
        }
        if !peer.dns_name.is_empty()
            && peer
                .dns_name
                .trim_end_matches('.')
                .eq_ignore_ascii_case(name_trimmed.trim_end_matches('.'))
        {
            return true;
        }
    }

    false
}

fn extract_host_from_addr(addr: &str) -> &str {
    let trimmed = addr.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((ipv6, _)) = rest.split_once(']') {
            return ipv6;
        }
    }
    // Strip trailing `:port` when there is a single colon (IPv4 or hostname).
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        if !host.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            return host;
        }
    }
    trimmed
}
