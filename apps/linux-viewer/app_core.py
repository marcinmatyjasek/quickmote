"""Pure Python 3 standard-library core for Quickmote's native Linux GTK4 desktop app.

Provides JSON parsers for the ``quickmote-cli`` MVP CLI surface, ``quickmote://pair``
QR URI parsing, ``QUICKMOTE_HOST_EVENT`` stderr parsing, ``0600`` GUI settings
persistence (disabled in portable mode), complete English/Polish localization,
binary discovery, CLI command construction, and an offline self-test suite with
zero GTK/PyGObject imports.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, replace
import ipaddress
import json
import locale
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import urllib.request
import socket
import subprocess
import tempfile
import threading
import time
from typing import Any, Callable, Iterable, Mapping, NamedTuple, Optional, Sequence, Union
from urllib.parse import unquote


class AppCoreError(ValueError):
    """Raised when CLI JSON output, QR URIs, or configuration inputs are invalid."""


# ---------------------------------------------------------------------------
# JSON helpers & data models matching quickmote-cli MVP JSON schema
# ---------------------------------------------------------------------------


def _load_json_object(raw: Union[str, Mapping[str, Any]], context: str) -> Mapping[str, Any]:
    if isinstance(raw, Mapping):
        return raw
    if not isinstance(raw, str):
        raise AppCoreError(f"{context} payload must be a JSON string or mapping")
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise AppCoreError(f"Invalid {context} JSON: {exc}") from exc
    if not isinstance(parsed, dict):
        raise AppCoreError(f"{context} JSON root must be an object")
    return parsed


def _req_str(data: Mapping[str, Any], key: str, context: str) -> str:
    val = data.get(key)
    if not isinstance(val, str):
        raise AppCoreError(f"{context} field '{key}' must be a string")
    return val


def _opt_str(data: Mapping[str, Any], key: str, context: str) -> Optional[str]:
    val = data.get(key)
    if val is None:
        return None
    if not isinstance(val, str):
        raise AppCoreError(f"{context} field '{key}' must be a string or null")
    return val


def _req_bool(data: Mapping[str, Any], key: str, context: str) -> bool:
    val = data.get(key)
    if not isinstance(val, bool):
        raise AppCoreError(f"{context} field '{key}' must be a boolean")
    return val


def _req_int(data: Mapping[str, Any], key: str, context: str) -> int:
    val = data.get(key)
    if isinstance(val, bool) or not isinstance(val, int) or val < 0:
        raise AppCoreError(f"{context} field '{key}' must be a non-negative integer")
    return val


def _req_float(data: Mapping[str, Any], key: str, context: str) -> float:
    val = data.get(key)
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        raise AppCoreError(f"{context} field '{key}' must be a number")
    return float(val)


def _opt_float(data: Mapping[str, Any], key: str, context: str) -> Optional[float]:
    val = data.get(key)
    if val is None:
        return None
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        raise AppCoreError(f"{context} field '{key}' must be a number or null")
    return float(val)


@dataclass(frozen=True)
class DeviceEntry:
    """Single device record returned by ``quickmote-cli devices --json``."""

    device_id: str
    name: str
    address: Optional[str]
    paired: bool
    favorite: bool
    online: bool
    connection_type: str
    permissions: Optional[str]
    can_connect: bool
    can_wake: bool

    def permission_set(self) -> frozenset[str]:
        """Returns normalized lowercase permission tokens granted to this device."""
        if not self.permissions:
            return frozenset()
        return frozenset(
            token.strip().lower()
            for token in self.permissions.split(",")
            if token.strip()
        )

    def has_permission(self, permission: str) -> bool:
        """Returns ``True`` when the device has the given permission token."""
        return permission.strip().lower() in self.permission_set()

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DeviceEntry:
        if not isinstance(data, Mapping):
            raise AppCoreError("Device entry must be a JSON object")
        return cls(
            device_id=_req_str(data, "device_id", "device"),
            name=_req_str(data, "name", "device"),
            address=_opt_str(data, "address", "device"),
            paired=_req_bool(data, "paired", "device"),
            favorite=_req_bool(data, "favorite", "device"),
            online=_req_bool(data, "online", "device"),
            connection_type=_req_str(data, "connection_type", "device"),
            permissions=_opt_str(data, "permissions", "device"),
            can_connect=_req_bool(data, "can_connect", "device"),
            can_wake=_req_bool(data, "can_wake", "device"),
        )


def parse_devices_json(raw: Union[str, Mapping[str, Any]]) -> list[DeviceEntry]:
    """Parses ``quickmote-cli devices --json`` output into a list of ``DeviceEntry``."""
    obj = _load_json_object(raw, "devices")
    raw_list = obj.get("devices")
    if not isinstance(raw_list, list):
        raise AppCoreError("devices field 'devices' must be a JSON array")
    return [DeviceEntry.from_dict(item) for item in raw_list]


def split_and_filter_devices(
    devices: Sequence[DeviceEntry],
    query: str = "",
    *,
    online_only: bool = False,
    active_ids: frozenset[str] | set[str] = frozenset(),
) -> tuple[list[DeviceEntry], list[DeviceEntry]]:
    """Filters devices by case-insensitive substring and splits into ``(favorites, others)``."""
    needle = query.strip().lower()
    favorites: list[DeviceEntry] = []
    others: list[DeviceEntry] = []

    for dev in devices:
        if online_only and not dev.online and dev.device_id not in active_ids:
            continue
        if needle:
            haystack = " ".join(
                part
                for part in (
                    dev.name,
                    dev.device_id,
                    dev.address or "",
                    dev.connection_type,
                    dev.permissions or "",
                )
                if part
            ).lower()
            if needle not in haystack:
                continue
        if dev.favorite:
            favorites.append(dev)
        else:
            others.append(dev)

    return (favorites, others)


# ---------------------------------------------------------------------------
# Seamless Apps catalog, guided permission presets, workspaces & capabilities
# ---------------------------------------------------------------------------

VALID_CATALOG_VIEWS = ("pinned", "running", "recent", "all")
_UNAUTHORIZED_LAUNCH_POLICIES = frozenset(
    ("unauthorized", "denied", "revoked", "blocked", "forbidden")
)


def is_quickmote_self_entry(entry: CatalogAppEntry) -> bool:
    """Returns ``True`` when a catalog entry refers to Quickmote itself."""
    app_id_norm = entry.app_id.strip().lower()
    name_norm = entry.name.strip().lower()
    if app_id_norm == "quickmote" or app_id_norm.startswith("dev.quickmote"):
        return True
    if app_id_norm.startswith("quickmote.") or app_id_norm.startswith("quickmote-"):
        return True
    if name_norm in ("quickmote", "quickmote viewer", "podgląd quickmote"):
        return True
    return False


def is_catalog_entry_authorized(entry: CatalogAppEntry) -> bool:
    """Returns ``True`` when a catalog entry is authorized for launch/listing."""
    policy = (entry.launch_policy or "allowed").strip().lower()
    return policy not in _UNAUTHORIZED_LAUNCH_POLICIES


@dataclass(frozen=True)
class CatalogAppEntry:
    """Single remote application record for the Seamless Apps catalog."""

    app_id: str
    name: str
    host_device_id: str
    host_name: str
    os_kind: str
    pinned: bool = False
    running: bool = False
    recent: bool = False
    hidden: bool = False
    manual: bool = False
    group_ids: tuple[str, ...] = ()
    launch_policy: str = "allowed"
    pin_order: Optional[int] = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "app_id": self.app_id,
            "name": self.name,
            "host_device_id": self.host_device_id,
            "host_name": self.host_name,
            "os_kind": self.os_kind,
            "pinned": self.pinned,
            "running": self.running,
            "recent": self.recent,
            "hidden": self.hidden,
            "manual": self.manual,
            "group_ids": list(self.group_ids),
            "launch_policy": self.launch_policy,
            "pin_order": self.pin_order,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> CatalogAppEntry:
        if not isinstance(data, Mapping):
            raise AppCoreError("Catalog app entry must be a JSON object")
        raw_groups = data.get("group_ids", [])
        if not isinstance(raw_groups, list) or not all(isinstance(g, str) for g in raw_groups):
            raise AppCoreError("catalog app field 'group_ids' must be a list of strings")
        pin_order_raw = data.get("pin_order", None)
        pin_order: Optional[int] = None
        if pin_order_raw is not None:
            if isinstance(pin_order_raw, bool) or not isinstance(pin_order_raw, int) or pin_order_raw < 0:
                raise AppCoreError("catalog app field 'pin_order' must be a non-negative integer or null")
            pin_order = pin_order_raw
        return cls(
            app_id=_req_str(data, "app_id", "catalog_app"),
            name=_req_str(data, "name", "catalog_app"),
            host_device_id=_req_str(data, "host_device_id", "catalog_app"),
            host_name=_req_str(data, "host_name", "catalog_app"),
            os_kind=_req_str(data, "os_kind", "catalog_app").strip().lower(),
            pinned=bool(data.get("pinned", False)),
            running=bool(data.get("running", False)),
            recent=bool(data.get("recent", False)),
            hidden=bool(data.get("hidden", False)),
            manual=bool(data.get("manual", False)),
            group_ids=tuple(g.strip() for g in raw_groups if g.strip()),
            launch_policy=str(data.get("launch_policy", "allowed") or "allowed"),
            pin_order=pin_order,
        )


def parse_catalog_apps_json(raw: Union[str, Mapping[str, Any]]) -> list[CatalogAppEntry]:
    """Parses ``quickmote-cli apps catalog --json`` output into ``CatalogAppEntry`` items."""
    obj = _load_json_object(raw, "apps_catalog")
    raw_list = obj.get("apps")
    if not isinstance(raw_list, list):
        raise AppCoreError("apps catalog field 'apps' must be a JSON array")
    return [CatalogAppEntry.from_dict(item) for item in raw_list]


def _eligible_catalog_entries(
    entries: Sequence[CatalogAppEntry], *, include_hidden: bool = False
) -> list[CatalogAppEntry]:
    result: list[CatalogAppEntry] = []
    for entry in entries:
        if is_quickmote_self_entry(entry):
            continue
        if not is_catalog_entry_authorized(entry):
            continue
        if entry.hidden and not include_hidden:
            continue
        result.append(entry)
    return result


def default_catalog_view(entries: Sequence[CatalogAppEntry]) -> str:
    """Prefers ``'pinned'`` once any eligible visible entry is pinned, else ``'all'``."""
    for entry in _eligible_catalog_entries(entries, include_hidden=False):
        if entry.pinned:
            return "pinned"
    return "all"


def filter_catalog_entries(
    entries: Sequence[CatalogAppEntry],
    *,
    view: Optional[str] = None,
    query: str = "",
    host_device_id: Optional[str] = None,
    group_id: Optional[str] = None,
    os_kind: Optional[str] = None,
    include_hidden: bool = False,
) -> list[CatalogAppEntry]:
    """Filters remote app catalog entries across views, search, host, group, and OS."""
    eligible = _eligible_catalog_entries(entries, include_hidden=include_hidden)
    resolved_view = view.strip().lower() if isinstance(view, str) and view.strip() else default_catalog_view(eligible)
    if resolved_view not in VALID_CATALOG_VIEWS:
        resolved_view = "all"

    needle = query.strip().lower()
    host_filter = host_device_id.strip() if host_device_id else None
    group_filter = group_id.strip().lower() if group_id else None
    os_filter = os_kind.strip().lower() if os_kind else None

    matched: list[CatalogAppEntry] = []
    for entry in eligible:
        if resolved_view == "pinned" and not entry.pinned:
            continue
        if resolved_view == "running" and not entry.running:
            continue
        if resolved_view == "recent" and not entry.recent:
            continue
        if host_filter and entry.host_device_id != host_filter:
            continue
        if os_filter and entry.os_kind.strip().lower() != os_filter:
            continue
        if group_filter and not any(g.strip().lower() == group_filter for g in entry.group_ids):
            continue
        if needle:
            haystack = " ".join(
                (
                    entry.name,
                    entry.app_id,
                    entry.host_name,
                    entry.host_device_id,
                    entry.os_kind,
                    " ".join(entry.group_ids),
                )
            ).lower()
            if needle not in haystack:
                continue
        matched.append(entry)

    if resolved_view == "pinned":
        matched.sort(
            key=lambda e: (
                0 if e.pin_order is not None else 1,
                e.pin_order if e.pin_order is not None else 0,
                e.name.lower(),
                e.app_id.lower(),
            )
        )
    return matched


def set_catalog_entry_pinned(
    entries: Sequence[CatalogAppEntry],
    app_id: str,
    host_device_id: str,
    pinned: bool,
) -> list[CatalogAppEntry]:
    """Returns a new catalog list with the target entry's pinned state updated."""
    next_order = (
        max((e.pin_order for e in entries if e.pinned and e.pin_order is not None), default=-1) + 1
    )
    updated: list[CatalogAppEntry] = []
    for entry in entries:
        if entry.app_id == app_id and entry.host_device_id == host_device_id:
            updated.append(
                replace(
                    entry,
                    pinned=pinned,
                    pin_order=(entry.pin_order if entry.pin_order is not None else next_order)
                    if pinned
                    else None,
                )
            )
        else:
            updated.append(entry)
    return updated


def reorder_pinned_entries(
    entries: Sequence[CatalogAppEntry],
    ordered_keys: Sequence[tuple[str, str]],
) -> list[CatalogAppEntry]:
    """Assigns explicit ``pin_order`` positions for ``(host_device_id, app_id)`` pairs."""
    order_map = {key: idx for idx, key in enumerate(ordered_keys)}
    fallback = len(order_map)
    updated: list[CatalogAppEntry] = []
    for entry in entries:
        key = (entry.host_device_id, entry.app_id)
        if key in order_map:
            updated.append(replace(entry, pinned=True, pin_order=order_map[key]))
        elif entry.pinned:
            updated.append(replace(entry, pin_order=fallback))
            fallback += 1
        else:
            updated.append(entry)
    return updated


def set_catalog_entry_hidden(
    entries: Sequence[CatalogAppEntry],
    app_id: str,
    host_device_id: str,
    hidden: bool,
) -> list[CatalogAppEntry]:
    """Returns a new catalog list with the target entry's hidden state updated."""
    return [
        replace(entry, hidden=hidden)
        if (entry.app_id == app_id and entry.host_device_id == host_device_id)
        else entry
        for entry in entries
    ]


def merge_remote_catalog_entries(
    existing: Sequence[CatalogAppEntry],
    incoming: Sequence[CatalogAppEntry],
    host_device_id: str,
    host_name: Optional[str] = None,
) -> list[CatalogAppEntry]:
    """Replaces entries for ``host_device_id`` while preserving local pin and hidden state."""
    prior_by_key: dict[tuple[str, str], CatalogAppEntry] = {}
    retained: list[CatalogAppEntry] = []
    for entry in existing:
        if entry.host_device_id == host_device_id:
            prior_by_key[(entry.host_device_id, entry.app_id)] = entry
        else:
            retained.append(entry)

    fallback_host_name = host_name.strip() if isinstance(host_name, str) else ""
    merged_incoming: list[CatalogAppEntry] = []
    for item in incoming:
        effective_host_id = (
            host_device_id
            if (not item.host_device_id or item.host_device_id == "local")
            else item.host_device_id
        )
        raw_host_name = item.host_name.strip()
        effective_host_name = (
            fallback_host_name
            if fallback_host_name
            and (not raw_host_name or raw_host_name.lower() == "quickmote-host")
            else item.host_name
        )
        if effective_host_id != item.host_device_id or effective_host_name != item.host_name:
            normalized = replace(
                item,
                host_device_id=effective_host_id,
                host_name=effective_host_name,
            )
        else:
            normalized = item
        prior = prior_by_key.get((normalized.host_device_id, normalized.app_id))
        if prior is not None:
            merged_incoming.append(
                replace(
                    normalized,
                    pinned=prior.pinned,
                    pin_order=prior.pin_order,
                    hidden=prior.hidden,
                )
            )
        else:
            merged_incoming.append(normalized)

    return retained + merged_incoming


def format_catalog_error_notice(host_name: str, error_message: str, lang: str = "en") -> str:
    """Formats a clear, localized EN/PL notice for a remote host catalog error."""
    loc = AppLocalization.for_language(lang)
    trimmed = (error_message or "").strip()
    lower = trimmed.lower()
    if "linux app exited during startup" in lower:
        detail = loc.t("apps_notice_app_exited")
    elif "linux app executable could not be found" in lower:
        detail = loc.t("apps_notice_app_missing")
    elif "isolated linux app session" in lower:
        detail = loc.t("apps_notice_isolation_failed")
    elif "locate the macos app window" in lower:
        detail = loc.t("apps_notice_window_missing")
    elif any(
        tok in lower
        for tok in (
            "unauthorized",
            "permission",
            "denied",
            "forbidden",
            "preset",
            "capability",
            "not permitted",
        )
    ):
        detail = loc.t("apps_notice_permission_denied")
    elif any(
        tok in lower
        for tok in (
            "protocol",
            "unsupported",
            "older",
            "version",
            "unimplemented",
            "unknown request",
            "unknown command",
        )
    ):
        detail = loc.t("apps_notice_older_peer")
    elif any(
        tok in lower
        for tok in ("refused", "timed out", "timeout", "unreachable", "no route", "offline")
    ):
        detail = loc.t("apps_notice_unreachable")
    else:
        detail = trimmed or loc.t("apps_notice_unreachable")
    return f"{host_name}: {detail}"


# ---------------------------------------------------------------------------
# 6 Guided Permission Presets
# ---------------------------------------------------------------------------

PERMISSION_PRESET_IDS = (
    "my_devices",
    "desktop_only",
    "apps_only",
    "selected_apps",
    "view_only",
    "custom",
)


@dataclass(frozen=True)
class PermissionPreset:
    """Guided pairing & device permission preset definition."""

    preset_id: str
    label_key: str
    description_key: str
    grants: frozenset[str]
    cli_permissions: tuple[str, ...]


_PERMISSION_PRESETS: dict[str, PermissionPreset] = {
    "my_devices": PermissionPreset(
        preset_id="my_devices",
        label_key="preset_my_devices_label",
        description_key="preset_my_devices_desc",
        grants=frozenset({"view", "control", "clipboard", "desktop", "apps_catalog", "apps_launch"}),
        cli_permissions=("view", "control", "clipboard"),
    ),
    "desktop_only": PermissionPreset(
        preset_id="desktop_only",
        label_key="preset_desktop_only_label",
        description_key="preset_desktop_only_desc",
        grants=frozenset({"view", "control", "clipboard", "desktop"}),
        cli_permissions=("view", "control", "clipboard"),
    ),
    "apps_only": PermissionPreset(
        preset_id="apps_only",
        label_key="preset_apps_only_label",
        description_key="preset_apps_only_desc",
        grants=frozenset({"apps_catalog", "apps_launch", "control", "clipboard"}),
        cli_permissions=(),
    ),
    "selected_apps": PermissionPreset(
        preset_id="selected_apps",
        label_key="preset_selected_apps_label",
        description_key="preset_selected_apps_desc",
        grants=frozenset({"apps_selected", "control"}),
        cli_permissions=(),
    ),
    "view_only": PermissionPreset(
        preset_id="view_only",
        label_key="preset_view_only_label",
        description_key="preset_view_only_desc",
        grants=frozenset({"view", "desktop"}),
        cli_permissions=("view",),
    ),
    "custom": PermissionPreset(
        preset_id="custom",
        label_key="preset_custom_label",
        description_key="preset_custom_desc",
        grants=frozenset(),
        cli_permissions=("view",),
    ),
}


def list_permission_presets() -> tuple[PermissionPreset, ...]:
    """Returns all 6 guided permission presets in canonical display order."""
    return tuple(_PERMISSION_PRESETS[pid] for pid in PERMISSION_PRESET_IDS)


def get_permission_preset(preset_id: str) -> PermissionPreset:
    """Looks up a permission preset by ID, raising ``AppCoreError`` if unknown."""
    key = (preset_id or "").strip().lower()
    preset = _PERMISSION_PRESETS.get(key)
    if preset is None:
        raise AppCoreError(f"Unknown permission preset: {preset_id!r}")
    return preset


def preset_label(preset_id: str, lang: str = "en") -> str:
    """Returns the localized EN/PL label for a guided permission preset."""
    preset = get_permission_preset(preset_id)
    return AppLocalization.for_language(lang).t(preset.label_key)


def preset_description(preset_id: str, lang: str = "en") -> str:
    """Returns the localized EN/PL description for a guided permission preset."""
    preset = get_permission_preset(preset_id)
    return AppLocalization.for_language(lang).t(preset.description_key)


def _normalize_grant_tokens(granted: Union[str, Iterable[str]]) -> frozenset[str]:
    if isinstance(granted, str):
        tokens = granted.split(",")
    else:
        tokens = list(granted)
    return frozenset(str(tok).strip().lower() for tok in tokens if str(tok).strip())


def derive_missing_grants(
    preset_id: str,
    granted: Union[str, Iterable[str]],
    *,
    custom_required: Optional[Iterable[str]] = None,
) -> tuple[str, ...]:
    """Derives the sorted tuple of missing capability grants required by a preset."""
    preset = get_permission_preset(preset_id)
    required = (
        _normalize_grant_tokens(custom_required)
        if preset.preset_id == "custom" and custom_required is not None
        else preset.grants
    )
    have = _normalize_grant_tokens(granted)
    return tuple(sorted(required - have))


# ---------------------------------------------------------------------------
# WorkspaceSummary & HostCapabilitySummary
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class WorkspaceSummary:
    """Summary of a saved multi-app workspace spanning one or more hosts."""

    workspace_id: str
    name: str
    app_count: int
    host_device_ids: tuple[str, ...]
    active_windows: int = 0
    pinned: bool = False

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WorkspaceSummary:
        if not isinstance(data, Mapping):
            raise AppCoreError("Workspace summary must be a JSON object")
        hosts_raw = data.get("host_device_ids", [])
        if not isinstance(hosts_raw, list) or not all(isinstance(h, str) for h in hosts_raw):
            raise AppCoreError("workspace field 'host_device_ids' must be a list of strings")
        return cls(
            workspace_id=_req_str(data, "workspace_id", "workspace"),
            name=_req_str(data, "name", "workspace"),
            app_count=_req_int(data, "app_count", "workspace"),
            host_device_ids=tuple(hosts_raw),
            active_windows=_req_int(data, "active_windows", "workspace")
            if "active_windows" in data
            else 0,
            pinned=bool(data.get("pinned", False)),
        )


def parse_workspaces_json(raw: Union[str, Mapping[str, Any]]) -> list[WorkspaceSummary]:
    """Parses workspace summaries JSON."""
    obj = _load_json_object(raw, "workspaces")
    raw_list = obj.get("workspaces")
    if not isinstance(raw_list, list):
        raise AppCoreError("workspaces field 'workspaces' must be a JSON array")
    return [WorkspaceSummary.from_dict(item) for item in raw_list]


# ---------------------------------------------------------------------------
# Saved Workspaces (user-persisted multi-app launch groups) & App Badges
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class WorkspaceTarget:
    """Single remote application target stored inside a ``SavedWorkspace``."""

    host_device_id: str
    app_id: str
    app_name: str
    host_name: str = ""
    os_kind: str = ""

    @property
    def key(self) -> tuple[str, str]:
        return (self.host_device_id, self.app_id)

    def to_dict(self) -> dict[str, Any]:
        return {
            "host_device_id": self.host_device_id,
            "app_id": self.app_id,
            "app_name": self.app_name,
            "host_name": self.host_name,
            "os_kind": self.os_kind,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WorkspaceTarget:
        if not isinstance(data, Mapping):
            raise AppCoreError("Workspace target must be a JSON object")
        host_device_id = _req_str(data, "host_device_id", "workspace_target").strip()
        app_id = _req_str(data, "app_id", "workspace_target").strip()
        if not host_device_id or not app_id:
            raise AppCoreError("workspace_target requires non-empty host_device_id and app_id")
        raw_name = data.get("app_name")
        if raw_name is None:
            raw_name = data.get("display_name")
        app_name = (
            raw_name.strip()
            if isinstance(raw_name, str) and raw_name.strip()
            else app_id
        )
        raw_host = data.get("host_name", "")
        host_name = raw_host.strip() if isinstance(raw_host, str) else ""
        raw_os = data.get("os_kind", "")
        os_kind = raw_os.strip().lower() if isinstance(raw_os, str) else ""
        return cls(
            host_device_id=host_device_id,
            app_id=app_id,
            app_name=app_name,
            host_name=host_name,
            os_kind=os_kind,
        )

    @classmethod
    def from_catalog_entry(cls, entry: CatalogAppEntry) -> WorkspaceTarget:
        return cls(
            host_device_id=entry.host_device_id,
            app_id=entry.app_id,
            app_name=entry.name,
            host_name=entry.host_name,
            os_kind=entry.os_kind,
        )


@dataclass(frozen=True)
class SavedWorkspace:
    """User-defined multi-app workspace persisted inside ``AppSettings``."""

    workspace_id: str
    name: str
    targets: tuple[WorkspaceTarget, ...] = ()

    def contains_app(self, host_device_id: str, app_id: str) -> bool:
        return any(
            t.host_device_id == host_device_id and t.app_id == app_id
            for t in self.targets
        )

    def host_device_ids(self) -> tuple[str, ...]:
        seen: list[str] = []
        for target in self.targets:
            if target.host_device_id not in seen:
                seen.append(target.host_device_id)
        return tuple(seen)

    def to_dict(self) -> dict[str, Any]:
        return {
            "workspace_id": self.workspace_id,
            "name": self.name,
            "targets": [t.to_dict() for t in self.targets],
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SavedWorkspace:
        if not isinstance(data, Mapping):
            raise AppCoreError("Saved workspace must be a JSON object")
        workspace_id = _req_str(data, "workspace_id", "saved_workspace").strip()
        name = _req_str(data, "name", "saved_workspace").strip()
        if not workspace_id or not name:
            raise AppCoreError("saved_workspace requires non-empty workspace_id and name")
        raw_targets = data.get("targets", [])
        if not isinstance(raw_targets, list):
            raise AppCoreError("saved_workspace field 'targets' must be a list")
        targets: list[WorkspaceTarget] = []
        seen_keys: set[tuple[str, str]] = set()
        for item in raw_targets:
            target = WorkspaceTarget.from_dict(item)
            if target.key not in seen_keys:
                seen_keys.add(target.key)
                targets.append(target)
        return cls(
            workspace_id=workspace_id,
            name=name,
            targets=tuple(targets),
        )


def _dedupe_workspace_targets(targets: Sequence[WorkspaceTarget]) -> tuple[WorkspaceTarget, ...]:
    deduped: list[WorkspaceTarget] = []
    seen: set[tuple[str, str]] = set()
    for target in targets:
        if target.key not in seen:
            seen.add(target.key)
            deduped.append(target)
    return tuple(deduped)


def upsert_workspace(
    workspaces: Sequence[SavedWorkspace],
    workspace: SavedWorkspace,
) -> tuple[SavedWorkspace, ...]:
    """Inserts a new ``SavedWorkspace`` or replaces an existing one by ``workspace_id``."""
    ws_id = workspace.workspace_id.strip()
    ws_name = workspace.name.strip()
    if not ws_id or not ws_name:
        raise AppCoreError("Workspace must have non-empty workspace_id and name")
    normalized = SavedWorkspace(
        workspace_id=ws_id,
        name=ws_name,
        targets=_dedupe_workspace_targets(workspace.targets),
    )
    updated: list[SavedWorkspace] = []
    replaced = False
    for existing in workspaces:
        if existing.workspace_id == normalized.workspace_id:
            updated.append(normalized)
            replaced = True
        else:
            updated.append(existing)
    if not replaced:
        updated.append(normalized)
    return tuple(updated)


def delete_workspace(
    workspaces: Sequence[SavedWorkspace],
    workspace_id: str,
) -> tuple[SavedWorkspace, ...]:
    """Removes the workspace matching ``workspace_id`` if present."""
    return tuple(ws for ws in workspaces if ws.workspace_id != workspace_id)


def toggle_app_in_workspace(
    workspaces: Sequence[SavedWorkspace],
    workspace_id: str,
    target: WorkspaceTarget,
) -> tuple[SavedWorkspace, ...]:
    """Adds ``target`` to ``workspace_id`` if absent, or removes it if already present."""
    updated: list[SavedWorkspace] = []
    for ws in workspaces:
        if ws.workspace_id != workspace_id:
            updated.append(ws)
            continue
        if ws.contains_app(target.host_device_id, target.app_id):
            new_targets = tuple(
                t for t in ws.targets if t.key != target.key
            )
        else:
            new_targets = ws.targets + (target,)
        updated.append(replace(ws, targets=new_targets))
    return tuple(updated)


def workspaces_for_app(
    workspaces: Sequence[SavedWorkspace],
    host_device_id: str,
    app_id: str,
) -> tuple[SavedWorkspace, ...]:
    """Returns all saved workspaces that include ``(host_device_id, app_id)``."""
    return tuple(
        ws for ws in workspaces if ws.contains_app(host_device_id, app_id)
    )


def partition_workspace_targets(
    workspace: SavedWorkspace,
    devices: Sequence[DeviceEntry],
    catalog_apps: Sequence[CatalogAppEntry],
) -> tuple[list[CatalogAppEntry], list[WorkspaceTarget]]:
    """Splits a workspace's targets into ``(launchable_entries, unavailable_targets)``."""
    device_by_id = {d.device_id: d for d in devices}
    catalog_by_key = {(e.host_device_id, e.app_id): e for e in catalog_apps}
    hosts_with_catalog = {e.host_device_id for e in catalog_apps}

    launchable: list[CatalogAppEntry] = []
    unavailable: list[WorkspaceTarget] = []

    for target in workspace.targets:
        dev = device_by_id.get(target.host_device_id)
        if dev is None or not dev.paired or not dev.online:
            unavailable.append(target)
            continue

        entry = catalog_by_key.get(target.key)
        if entry is not None:
            if is_catalog_entry_authorized(entry) and not is_quickmote_self_entry(entry):
                launchable.append(entry)
            else:
                unavailable.append(target)
        elif target.host_device_id in hosts_with_catalog:
            # Catalog loaded for this host, but app is missing or no longer permitted.
            unavailable.append(target)
        else:
            # Host is online & paired, catalog not yet fetched; synthesize entry for immediate launch.
            launchable.append(
                CatalogAppEntry(
                    app_id=target.app_id,
                    name=target.app_name,
                    host_device_id=target.host_device_id,
                    host_name=dev.name or target.host_name or target.host_device_id,
                    os_kind=target.os_kind or "linux",
                )
            )

    return (launchable, unavailable)


class AppBadgeSpec(NamedTuple):
    """Visual badge spec for an app row/card: uppercase monogram, symbolic icon, and CSS accent class."""

    label: str
    icon_name: str
    accent_class: str


_BADGE_CATEGORY_RULES: tuple[tuple[str, str, tuple[str, ...]], ...] = (
    (
        "web-browser-symbolic",
        "qm-badge-browser",
        (
            "firefox",
            "chrome",
            "chromium",
            "brave",
            "safari",
            "msedge",
            "edge",
            "vivaldi",
            "opera",
            "epiphany",
            "falkon",
            "librewolf",
            "waterfox",
            "qutebrowser",
            "midori",
            "browser",
            "arc",
        ),
    ),
    (
        "utilities-terminal-symbolic",
        "qm-badge-terminal",
        (
            "terminal",
            "alacritty",
            "kitty",
            "wezterm",
            "ghostty",
            "konsole",
            "tilix",
            "terminator",
            "kgx",
            "iterm",
            "warp",
            "foot",
            "xterm",
            "urxvt",
            "console",
            "shell",
            "tmux",
        ),
    ),
    (
        "accessories-text-editor-symbolic",
        "qm-badge-editor",
        (
            "vscode",
            "visualstudio",
            "visual studio",
            "code",
            "cursor",
            "zed",
            "neovim",
            "nvim",
            "gvim",
            "vim",
            "emacs",
            "sublime",
            "jetbrains",
            "intellij",
            "pycharm",
            "webstorm",
            "clion",
            "goland",
            "rustrover",
            "rider",
            "phpstorm",
            "datagrip",
            "xcode",
            "android studio",
            "android-studio",
            "kate",
            "gedit",
            "text-editor",
            "text editor",
            "textedit",
            "notepad",
            "geany",
            "kdevelop",
            "eclipse",
            "netbeans",
            "windsurf",
            "antigravity",
            "helix",
            "lapce",
            "postman",
            "insomnia",
            "dbeaver",
        ),
    ),
    (
        "system-software-install-symbolic",
        "qm-badge-store",
        (
            "snap-store",
            "snap store",
            "app-center",
            "app center",
            "appcenter",
            "gnome-software",
            "app store",
            "appstore",
            "software",
            "discover",
            "synaptic",
            "pamac",
            "flatpak",
            "bazaar",
            "store",
        ),
    ),
    (
        "system-file-manager-symbolic",
        "qm-badge-files",
        (
            "nautilus",
            "dolphin",
            "thunar",
            "nemo",
            "pcmanfm",
            "caja",
            "finder",
            "file-manager",
            "file manager",
            "file-roller",
            "files",
            "pliki",
            "krusader",
        ),
    ),
    (
        "x-office-document-symbolic",
        "qm-badge-docs",
        (
            "libreoffice",
            "writer",
            "impress",
            "evince",
            "okular",
            "zathura",
            "obsidian",
            "notion",
            "logseq",
            "joplin",
            "notes",
            "pages",
            "keynote",
            "numbers",
            "excel",
            "powerpoint",
            "word",
            "pdf",
            "document",
            "calibre",
            "anki",
            "typora",
        ),
    ),
    (
        "accessories-calculator-symbolic",
        "qm-badge-calc",
        (
            "calculator",
            "kalkulator",
            "kcalc",
            "qalculate",
            "galculator",
            "speedcrunch",
            "calc",
        ),
    ),
    (
        "mail-unread-symbolic",
        "qm-badge-comms",
        (
            "thunderbird",
            "geary",
            "evolution",
            "mailspring",
            "mail",
            "poczta",
            "slack",
            "discord",
            "telegram",
            "signal",
            "whatsapp",
            "teams",
            "zoom",
            "element",
            "matrix",
            "messages",
            "claude",
            "chatgpt",
            "mattermost",
            "webex",
        ),
    ),
    (
        "applications-graphics-symbolic",
        "qm-badge-graphics",
        (
            "gimp",
            "inkscape",
            "krita",
            "blender",
            "figma",
            "photoshop",
            "illustrator",
            "darktable",
            "rawtherapee",
            "digikam",
            "shotwell",
            "loupe",
            "eog",
            "gwenview",
            "preview",
            "photos",
            "image-viewer",
            "image viewer",
            "aseprite",
            "pinta",
        ),
    ),
    (
        "applications-multimedia-symbolic",
        "qm-badge-media",
        (
            "vlc",
            "mpv",
            "spotify",
            "rhythmbox",
            "audacious",
            "audacity",
            "obs",
            "kdenlive",
            "handbrake",
            "totem",
            "celluloid",
            "elisa",
            "strawberry",
            "music",
            "videos",
            "video",
            "player",
            "plex",
            "kodi",
            "cheese",
            "amberol",
            "davinci",
        ),
    ),
    (
        "preferences-system-symbolic",
        "qm-badge-system",
        (
            "settings",
            "ustawienia",
            "control-center",
            "control center",
            "preferences",
            "systemsettings",
            "tweaks",
            "gparted",
            "disks",
            "system-monitor",
            "system monitor",
            "activity monitor",
            "htop",
            "btop",
            "dconf",
            "seahorse",
            "1password",
            "bitwarden",
            "keepass",
        ),
    ),
    (
        "applications-games-symbolic",
        "qm-badge-games",
        (
            "steam",
            "lutris",
            "heroic",
            "minecraft",
            "retroarch",
            "bottles",
            "games",
        ),
    ),
)


def _derive_app_monogram(name: str, app_id: str) -> str:
    source = (name or "").strip()
    words = [w for w in re.findall(r"[A-Za-z0-9]+", source) if w]
    if not words:
        tail = (app_id or "").strip().rsplit(".", 1)[-1]
        words = [w for w in re.findall(r"[A-Za-z0-9]+", tail) if w]
    if not words:
        return "A"
    if len(words) >= 2:
        return (words[0][0] + words[1][0]).upper()
    word = words[0]
    return word[:2].upper() if len(word) >= 2 else word[0].upper()


def app_badge_label_and_icon(name: str, app_id: str = "") -> AppBadgeSpec:
    """Maps an app's display name and ID to ``(monogram, symbolic_icon_name, accent_class)``.

    Categorizes common desktop apps (browsers, terminals, editors, stores, files,
    calculators, docs, comms, graphics, media, settings, games) to crisp Freedesktop
    symbolic icons and accent classes so catalog rows never show blank squares.
    """
    monogram = _derive_app_monogram(name, app_id)
    haystack = f"{name or ''} {app_id or ''}".lower()
    tokens = set(re.findall(r"[a-z0-9]+", haystack))

    for icon_name, accent_class, keywords in _BADGE_CATEGORY_RULES:
        for kw in keywords:
            if " " in kw or "-" in kw:
                if kw in haystack:
                    return AppBadgeSpec(monogram, icon_name, accent_class)
            elif kw in tokens:
                return AppBadgeSpec(monogram, icon_name, accent_class)

    return AppBadgeSpec(monogram, "application-x-executable-symbolic", "qm-badge-neutral")


@dataclass(frozen=True)
class HostCapabilitySummary:
    """Describes Seamless Apps host capabilities and platform-accurate limitations."""

    host_device_id: str
    host_name: str
    os_kind: str
    desktop_environment: Optional[str] = None
    os_version: Optional[str] = None
    supports_desktop: bool = True
    supports_seamless_apps: bool = True
    supports_virtual_app_windows: bool = True
    supports_window_isolation: bool = True
    max_concurrent_app_windows: Optional[int] = None
    limitation_codes: tuple[str, ...] = ()

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> HostCapabilitySummary:
        if not isinstance(data, Mapping):
            raise AppCoreError("Host capability summary must be a JSON object")
        lims_raw = data.get("limitation_codes", [])
        if not isinstance(lims_raw, list) or not all(isinstance(x, str) for x in lims_raw):
            raise AppCoreError("capability field 'limitation_codes' must be a list of strings")
        max_win = data.get("max_concurrent_app_windows", None)
        if max_win is not None and (isinstance(max_win, bool) or not isinstance(max_win, int) or max_win < 0):
            raise AppCoreError("capability field 'max_concurrent_app_windows' must be a non-negative integer or null")
        return cls(
            host_device_id=_req_str(data, "host_device_id", "capability"),
            host_name=_req_str(data, "host_name", "capability"),
            os_kind=_req_str(data, "os_kind", "capability").strip().lower(),
            desktop_environment=_opt_str(data, "desktop_environment", "capability"),
            os_version=_opt_str(data, "os_version", "capability"),
            supports_desktop=bool(data.get("supports_desktop", True)),
            supports_seamless_apps=bool(data.get("supports_seamless_apps", True)),
            supports_virtual_app_windows=bool(data.get("supports_virtual_app_windows", True)),
            supports_window_isolation=bool(data.get("supports_window_isolation", True)),
            max_concurrent_app_windows=max_win,
            limitation_codes=tuple(lims_raw),
        )

    def localized_notices(self, lang: str = "en") -> tuple[str, ...]:
        """Returns accurate EN/PL platform capability notices for this host."""
        loc = AppLocalization.for_language(lang)
        notices: list[str] = []
        for code in self.limitation_codes:
            key = f"cap_notice_{code}"
            if key in loc.strings:
                notices.append(loc.t(key))
        return tuple(notices)


def _parse_version_tuple(version_str: Optional[str]) -> tuple[int, ...]:
    if not version_str:
        return ()
    parts: list[int] = []
    for match in re.findall(r"\d+", version_str):
        parts.append(int(match))
    return tuple(parts)


def build_host_capability_summary(
    host_device_id: str,
    host_name: str,
    os_kind: str,
    *,
    desktop_environment: Optional[str] = None,
    os_version: Optional[str] = None,
    max_concurrent_app_windows: Optional[int] = None,
) -> HostCapabilitySummary:
    """Derives accurate Seamless Apps host capability flags and limitation notices."""
    os_norm = (os_kind or "").strip().lower()
    de_norm = (desktop_environment or "").strip().lower()
    limitations: list[str] = []
    supports_seamless = True
    supports_virtual = True
    supports_isolation = True

    if os_norm == "linux" and "gnome" in de_norm and "wayland" in de_norm:
        limitations.append("gnome_wayland_physical_windows")
    elif os_norm == "macos":
        ver = _parse_version_tuple(os_version)
        if ver and ver < (14, 2):
            supports_seamless = False
            supports_virtual = False
            supports_isolation = False
            limitations.append("macos_13_capture_limits")
        else:
            supports_virtual = False
            supports_isolation = False
            limitations.append("macos_14_2_picker_grants")

    return HostCapabilitySummary(
        host_device_id=host_device_id,
        host_name=host_name,
        os_kind=os_norm,
        desktop_environment=desktop_environment,
        os_version=os_version,
        supports_desktop=True,
        supports_seamless_apps=supports_seamless,
        supports_virtual_app_windows=supports_virtual,
        supports_window_isolation=supports_isolation,
        max_concurrent_app_windows=max_concurrent_app_windows,
        limitation_codes=tuple(limitations),
    )


# ---------------------------------------------------------------------------
# Sanitized XDG .desktop launcher generator & trust-revocation cleanup
# ---------------------------------------------------------------------------

VALID_LAUNCHER_INDEXING = ("favorites", "all", "manual")
_QUICKMOTE_MANAGED_MARKER = "X-Quickmote-Managed=true"
_QUICKMOTE_HOST_PREFIX = "X-Quickmote-Host-Id="


def sanitize_launcher_token(value: str, fallback: str = "item") -> str:
    """Sanitizes an identifier into a path-safe, shell-safe XDG token."""
    cleaned = re.sub(r"[^A-Za-z0-9._-]+", "-", (value or "").strip())
    cleaned = cleaned.replace("..", "-")
    cleaned = cleaned.strip(".-_")
    return cleaned[:64] if cleaned else fallback


def _sanitize_desktop_text(value: str) -> str:
    """Strips control characters and newlines from XDG desktop entry text fields."""
    single_line = re.sub(r"[\r\n\x00-\x1f\x7f]+", " ", value or "")
    return " ".join(single_line.split()).strip()


def _sanitize_desktop_arg(value: str) -> str:
    """Sanitizes a CLI argument embedded in an XDG Exec line."""
    # Reject shell metacharacters, path traversal, and control characters
    cleaned = re.sub(r"[^A-Za-z0-9._:@+-]+", "-", (value or "").strip())
    cleaned = cleaned.replace("..", "-")
    cleaned = cleaned.strip("-")
    return cleaned or "unknown"


@dataclass(frozen=True)
class DesktopLauncherEntry:
    """Generates a sanitized XDG ``.desktop`` launcher with zero secrets in ``Exec``."""

    app_id: str
    name: str
    host_device_id: str
    host_name: str
    project_id: Optional[str] = None
    quickmote_bin: str = "/usr/bin/quickmote-cli"
    icon: str = "quickmote"
    categories: tuple[str, ...] = ("Network", "RemoteAccess")

    @property
    def sanitized_host_id(self) -> str:
        return _sanitize_desktop_arg(self.host_device_id)

    @property
    def sanitized_app_id(self) -> str:
        return _sanitize_desktop_arg(self.app_id)

    @property
    def sanitized_project_id(self) -> Optional[str]:
        if not self.project_id:
            return None
        return _sanitize_desktop_arg(self.project_id)

    @property
    def startup_wm_class(self) -> str:
        host_slug = sanitize_launcher_token(self.host_device_id, "host")
        app_slug = sanitize_launcher_token(self.app_id, "app")
        base = f"quickmote-app-{host_slug}-{app_slug}"
        if self.project_id:
            proj_slug = sanitize_launcher_token(self.project_id, "project")
            return f"{base}-{proj_slug}"
        return base

    @property
    def desktop_filename(self) -> str:
        host_slug = sanitize_launcher_token(self.host_device_id, "host")
        app_slug = sanitize_launcher_token(self.app_id, "app")
        if self.project_id:
            proj_slug = sanitize_launcher_token(self.project_id, "project")
            return f"quickmote-app-{host_slug}-{app_slug}--{proj_slug}.desktop"
        return f"quickmote-app-{host_slug}-{app_slug}.desktop"

    def exec_line(self) -> str:
        """Builds a sanitized ``Exec=`` command containing zero secrets, tokens, or IPs."""
        safe_bin = _sanitize_desktop_text(self.quickmote_bin) or "/usr/bin/quickmote-cli"
        parts = [
            shlex.quote(safe_bin),
            "apps",
            "launch",
            shlex.quote(self.sanitized_host_id),
            "--app",
            shlex.quote(self.sanitized_app_id),
        ]
        if self.sanitized_project_id:
            parts.extend(["--project", shlex.quote(self.sanitized_project_id)])
        return " ".join(parts)

    def render_desktop_file(self) -> str:
        """Renders a complete XDG ``.desktop`` file string."""
        first_line = (self.name or "").splitlines()[0] if (self.name or "").splitlines() else ""
        safe_name = _sanitize_desktop_text(first_line) or self.sanitized_app_id
        safe_host = _sanitize_desktop_text(self.host_name) or self.sanitized_host_id
        safe_icon = sanitize_launcher_token(self.icon, "quickmote")
        cats = ";".join(sanitize_launcher_token(c, "Network") for c in self.categories) + ";"

        lines = [
            "[Desktop Entry]",
            "Version=1.5",
            "Type=Application",
            f"Name={safe_name} ({safe_host})",
            f"Comment=Launch {safe_name} on {safe_host} via Quickmote",
            f"Exec={self.exec_line()}",
            f"Icon={safe_icon}",
            "Terminal=false",
            f"StartupWMClass={self.startup_wm_class}",
            f"Categories={cats}",
            _QUICKMOTE_MANAGED_MARKER,
            f"{_QUICKMOTE_HOST_PREFIX}{self.sanitized_host_id}",
            f"X-Quickmote-App-Id={self.sanitized_app_id}",
        ]
        if self.sanitized_project_id:
            lines.append(f"X-Quickmote-Project-Id={self.sanitized_project_id}")
        return "\n".join(lines) + "\n"


def should_index_launcher(entry: CatalogAppEntry, indexing_mode: str = "favorites") -> bool:
    """Determines whether a catalog entry should be indexed as an XDG ``.desktop`` launcher."""
    if entry.hidden or is_quickmote_self_entry(entry) or not is_catalog_entry_authorized(entry):
        return False
    mode = (indexing_mode or "favorites").strip().lower()
    if mode == "favorites":
        return bool(entry.pinned)
    if mode == "all":
        return True
    return False


def _is_managed_quickmote_desktop(path: Path) -> Optional[str]:
    """Returns the managed host ID if ``path`` is a Quickmote-generated launcher, else ``None``."""
    try:
        content = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return None
    if _QUICKMOTE_MANAGED_MARKER not in content.splitlines():
        return None
    for line in content.splitlines():
        if line.startswith(_QUICKMOTE_HOST_PREFIX):
            return line[len(_QUICKMOTE_HOST_PREFIX) :].strip()
    return ""


def sync_desktop_launchers(
    directory: Path,
    entries: Sequence[CatalogAppEntry],
    indexing_mode: str = "favorites",
    quickmote_bin: str = "/usr/bin/quickmote-cli",
    project_ids: Optional[Mapping[tuple[str, str], str]] = None,
) -> tuple[list[Path], list[Path]]:
    """Writes/updates Quickmote-managed ``.desktop`` launchers and removes stale managed ones."""
    directory.mkdir(parents=True, exist_ok=True)
    desired: dict[str, DesktopLauncherEntry] = {}
    for entry in entries:
        if not should_index_launcher(entry, indexing_mode):
            continue
        proj_id = (
            project_ids.get((entry.host_device_id, entry.app_id))
            if project_ids is not None
            else None
        )
        launcher = DesktopLauncherEntry(
            app_id=entry.app_id,
            name=entry.name,
            host_device_id=entry.host_device_id,
            host_name=entry.host_name,
            project_id=proj_id,
            quickmote_bin=quickmote_bin,
        )
        desired[launcher.desktop_filename] = launcher

    written: list[Path] = []
    for filename, launcher in desired.items():
        target = directory / filename
        payload = launcher.render_desktop_file()
        existing_host = _is_managed_quickmote_desktop(target) if target.exists() else ""
        if target.exists() and existing_host is None:
            # Never overwrite a user's custom non-Quickmote desktop entry
            continue
        target.write_text(payload, encoding="utf-8")
        written.append(target)

    removed: list[Path] = []
    for candidate in sorted(directory.glob("*.desktop")):
        if candidate.name in desired:
            continue
        if _is_managed_quickmote_desktop(candidate) is not None:
            try:
                candidate.unlink()
                removed.append(candidate)
            except OSError:
                pass

    return (written, removed)


def cleanup_host_desktop_launchers(directory: Path, host_device_id: str) -> list[Path]:
    """Removes only Quickmote-managed ``.desktop`` launchers for a revoked host."""
    if not directory.is_dir():
        return []
    target_host = _sanitize_desktop_arg(host_device_id)
    removed: list[Path] = []
    for candidate in sorted(directory.glob("*.desktop")):
        managed_host = _is_managed_quickmote_desktop(candidate)
        if managed_host is not None and managed_host == target_host:
            try:
                candidate.unlink()
                removed.append(candidate)
            except OSError:
                pass
    return removed


@dataclass(frozen=True)
class TailscaleSummary:
    """Sanitized Tailscale reachability counters returned by status/diagnostics."""

    available: bool
    status: str
    peer_count: int
    online_peers: int
    direct_peers: int
    relayed_peers: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> TailscaleSummary:
        if not isinstance(data, Mapping):
            raise AppCoreError("tailscale summary must be a JSON object")
        return cls(
            available=_req_bool(data, "available", "tailscale"),
            status=_req_str(data, "status", "tailscale"),
            peer_count=_req_int(data, "peer_count", "tailscale"),
            online_peers=_req_int(data, "online_peers", "tailscale"),
            direct_peers=_req_int(data, "direct_peers", "tailscale"),
            relayed_peers=_req_int(data, "relayed_peers", "tailscale"),
        )


@dataclass(frozen=True)
class StatusSnapshot:
    """Local Quickmote identity and reachability snapshot from ``status --json``."""

    schema_version: int
    device_id: Optional[str]
    fingerprint: Optional[str]
    storage_mode: str
    paired_devices_active: int
    active_sessions: int
    tailscale: TailscaleSummary

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> StatusSnapshot:
        ts_raw = data.get("tailscale")
        if not isinstance(ts_raw, Mapping):
            raise AppCoreError("status field 'tailscale' must be an object")
        return cls(
            schema_version=_req_int(data, "schema_version", "status"),
            device_id=_opt_str(data, "device_id", "status"),
            fingerprint=_opt_str(data, "fingerprint", "status"),
            storage_mode=_req_str(data, "storage_mode", "status"),
            paired_devices_active=_req_int(data, "paired_devices_active", "status"),
            active_sessions=_req_int(data, "active_sessions", "status"),
            tailscale=TailscaleSummary.from_dict(ts_raw),
        )


def parse_status_json(raw: Union[str, Mapping[str, Any]]) -> StatusSnapshot:
    """Parses ``quickmote-cli status --json`` output."""
    return StatusSnapshot.from_dict(_load_json_object(raw, "status"))


@dataclass(frozen=True)
class PairChallengeView:
    """Single-use host pairing challenge from ``pair --json``."""

    host_device_id: str
    host_name: str
    host_fingerprint: str
    code: str
    qr_uri: str
    ttl_secs: int
    expires_at_secs: int
    portable: bool = False

    def remaining_secs(self, now_secs: Optional[float] = None) -> int:
        """Returns remaining validity in seconds (clamped to ``>= 0``)."""
        now = time.time() if now_secs is None else now_secs
        return max(0, int(self.expires_at_secs - now))

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PairChallengeView:
        portable_raw = data.get("portable", False)
        if not isinstance(portable_raw, bool):
            raise AppCoreError("pair challenge field 'portable' must be a boolean")
        return cls(
            host_device_id=_req_str(data, "host_device_id", "pair"),
            host_name=_req_str(data, "host_name", "pair"),
            host_fingerprint=_req_str(data, "host_fingerprint", "pair"),
            code=_req_str(data, "code", "pair"),
            qr_uri=_req_str(data, "qr_uri", "pair"),
            ttl_secs=_req_int(data, "ttl_secs", "pair"),
            expires_at_secs=_req_int(data, "expires_at_secs", "pair"),
            portable=portable_raw,
        )


def parse_pair_challenge_json(raw: Union[str, Mapping[str, Any]]) -> PairChallengeView:
    """Parses ``quickmote-cli pair --json`` challenge output."""
    return PairChallengeView.from_dict(_load_json_object(raw, "pair"))


@dataclass(frozen=True)
class PairAcceptResult:
    """Accepted peer result from ``pair --accept-code ... --json``."""

    paired: bool
    confirmation_code: str
    peer_device_id: str
    peer_name: str
    peer_fingerprint: str
    permissions: str

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PairAcceptResult:
        return cls(
            paired=_req_bool(data, "paired", "pair-accept"),
            confirmation_code=_req_str(data, "confirmation_code", "pair-accept"),
            peer_device_id=_req_str(data, "peer_device_id", "pair-accept"),
            peer_name=_req_str(data, "peer_name", "pair-accept"),
            peer_fingerprint=_req_str(data, "peer_fingerprint", "pair-accept"),
            permissions=_req_str(data, "permissions", "pair-accept"),
        )


def parse_pair_accept_json(raw: Union[str, Mapping[str, Any]]) -> PairAcceptResult:
    """Parses ``quickmote-cli pair --accept-code ... --json`` output."""
    return PairAcceptResult.from_dict(_load_json_object(raw, "pair-accept"))


@dataclass(frozen=True)
class PairRemoteResult:
    """One-step QUIC pairing result from ``pair --remote ... --code ... --json``."""

    paired: bool
    host_device_id: str
    host_name: str
    host_fingerprint: str
    address: str
    permissions: str

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PairRemoteResult:
        return cls(
            paired=_req_bool(data, "paired", "pair-remote"),
            host_device_id=_req_str(data, "host_device_id", "pair-remote"),
            host_name=_req_str(data, "host_name", "pair-remote"),
            host_fingerprint=_req_str(data, "host_fingerprint", "pair-remote"),
            address=_req_str(data, "address", "pair-remote"),
            permissions=_req_str(data, "permissions", "pair-remote"),
        )


def parse_pair_remote_json(raw: Union[str, Mapping[str, Any]]) -> PairRemoteResult:
    """Parses ``quickmote-cli pair --remote ... --code ... --json`` output."""
    return PairRemoteResult.from_dict(_load_json_object(raw, "pair-remote"))


@dataclass(frozen=True)
class DiagnosticsSnapshot:
    """Sanitized local diagnostics returned by ``quickmote-cli diagnostics --json``."""

    schema_version: int
    platform: str
    encoder_capabilities: tuple[str, ...]
    decoder_capabilities: tuple[str, ...]
    tailscale: TailscaleSummary
    process_rss_mb: Optional[float]
    binary_size_mb: float
    paired_devices_active: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DiagnosticsSnapshot:
        enc_raw = data.get("encoder_capabilities")
        dec_raw = data.get("decoder_capabilities")
        if not isinstance(enc_raw, list) or not all(isinstance(x, str) for x in enc_raw):
            raise AppCoreError("diagnostics field 'encoder_capabilities' must be a list of strings")
        if not isinstance(dec_raw, list) or not all(isinstance(x, str) for x in dec_raw):
            raise AppCoreError("diagnostics field 'decoder_capabilities' must be a list of strings")
        ts_raw = data.get("tailscale")
        if not isinstance(ts_raw, Mapping):
            raise AppCoreError("diagnostics field 'tailscale' must be an object")

        return cls(
            schema_version=_req_int(data, "schema_version", "diagnostics"),
            platform=_req_str(data, "platform", "diagnostics"),
            encoder_capabilities=tuple(enc_raw),
            decoder_capabilities=tuple(dec_raw),
            tailscale=TailscaleSummary.from_dict(ts_raw),
            process_rss_mb=_opt_float(data, "process_rss_mb", "diagnostics"),
            binary_size_mb=_req_float(data, "binary_size_mb", "diagnostics"),
            paired_devices_active=_req_int(data, "paired_devices_active", "diagnostics"),
        )


def parse_diagnostics_json(raw: Union[str, Mapping[str, Any]]) -> DiagnosticsSnapshot:
    """Parses ``quickmote-cli diagnostics --json`` output."""
    return DiagnosticsSnapshot.from_dict(_load_json_object(raw, "diagnostics"))


# ---------------------------------------------------------------------------
# QR pairing URI parser (quickmote://pair?host=...&fp=...&code=...&addr=...)
# ---------------------------------------------------------------------------

_QR_PREFIX = "quickmote://pair?"
_HEX_DIGITS = frozenset("0123456789abcdefABCDEF")


def _validate_sha256_hex(fp: str) -> str:
    cleaned = fp.strip()
    plain = cleaned.replace(":", "")
    if len(plain) != 64 or not all(ch in _HEX_DIGITS for ch in plain):
        raise AppCoreError(
            "QR pairing fingerprint must be a 64-character SHA-256 hex string"
        )
    return cleaned


@dataclass(frozen=True)
class QrPairingInfo:
    """Decoded fields from a ``quickmote://pair?...`` QR pairing URI."""

    host_device_id: str
    host_fingerprint: str
    code: str
    host_addr: str
    host_name: Optional[str] = None


def parse_qr_pairing_uri(uri: str) -> QrPairingInfo:
    """Parses and validates a ``quickmote://pair?...`` QR pairing URI."""
    if not isinstance(uri, str):
        raise AppCoreError("QR pairing URI must be a string")
    trimmed = uri.strip()
    if not trimmed.startswith(_QR_PREFIX):
        raise AppCoreError("QR pairing URI must start with 'quickmote://pair?'")

    query = trimmed[len(_QR_PREFIX) :]
    values: dict[str, str] = {}
    for pair in query.split("&"):
        if not pair:
            continue
        if "=" not in pair:
            raise AppCoreError(f"Malformed query pair '{pair}' in QR pairing URI")
        key, raw_val = pair.split("=", 1)
        values[key] = unquote(raw_val)

    host_device_id = values.get("host", "").strip()
    if not host_device_id:
        raise AppCoreError("QR pairing URI missing required 'host' parameter")

    raw_fp = values.get("fp", "").strip()
    if not raw_fp:
        raise AppCoreError("QR pairing URI missing required 'fp' parameter")
    host_fingerprint = _validate_sha256_hex(raw_fp)

    code = values.get("code", "").strip()
    if not code:
        raise AppCoreError("QR pairing URI missing required 'code' parameter")

    host_addr = values.get("addr", "").strip()
    if not host_addr:
        raise AppCoreError("QR pairing URI missing required 'addr' parameter")

    raw_name = values.get("name", "").strip()
    host_name = raw_name if raw_name else None

    return QrPairingInfo(
        host_device_id=host_device_id,
        host_fingerprint=host_fingerprint,
        code=code,
        host_addr=host_addr,
        host_name=host_name,
    )


# ---------------------------------------------------------------------------
# QUICKMOTE_HOST_EVENT stderr parser
# ---------------------------------------------------------------------------

_HOST_EVENT_PREFIX = "QUICKMOTE_HOST_EVENT "


@dataclass(frozen=True)
class HostEvent:
    """Structured event parsed from ``quickmote-cli host --serve`` stderr lines."""

    kind: str  # "ready", "connected", "disconnected", "rejected", "paired"
    port: Optional[int] = None
    fingerprint: Optional[str] = None
    reason: Optional[str] = None
    detail: Optional[str] = None


class SessionProgress(NamedTuple):
    phase: str
    remaining: Optional[int] = None

    def label(self, loc: AppLocalization) -> str:
        suffix = "" if self.remaining is None else f" {self.remaining} s"
        return loc.t(self.phase) + suffix


def session_progress(line: str) -> Optional[SessionProgress]:
    if line == "QUICKMOTE_CLIENT_EVENT ready input=true":
        return SessionProgress("desktopReady")
    if line == "QUICKMOTE_CLIENT_EVENT ready input=false":
        return SessionProgress("viewOnly")
    if line == "QUICKMOTE_CLIENT_EVENT presented":
        return SessionProgress("status_active")
    prefix = "QUICKMOTE_CLIENT_EVENT retry remaining_secs="
    if line.startswith(prefix):
        value = line[len(prefix):]
        if len(value) <= 20 and value.isascii() and value.isdecimal():
            return SessionProgress("reconnecting", int(value))
    return None


def parse_host_event_line(line: str) -> Optional[HostEvent]:
    """Parses a single stderr line from ``quickmote-cli host`` into a ``HostEvent``."""
    if not isinstance(line, str):
        return None
    stripped = line.strip()
    if not stripped.startswith(_HOST_EVENT_PREFIX):
        return None

    body = stripped[len(_HOST_EVENT_PREFIX) :].strip()
    if not body:
        return None

    parts = body.split(None, 1)
    kind = parts[0]
    rest = parts[1].strip() if len(parts) > 1 else ""

    if kind == "ready":
        port: Optional[int] = None
        fingerprint: Optional[str] = None
        for token in rest.split():
            if token.startswith("port="):
                try:
                    port = int(token[len("port=") :])
                except ValueError:
                    port = None
            elif token.startswith("fingerprint="):
                fingerprint = token[len("fingerprint=") :]
        return HostEvent(kind="ready", port=port, fingerprint=fingerprint)

    if kind == "connected":
        return HostEvent(kind="connected")

    if kind == "disconnected":
        return HostEvent(kind="disconnected")

    if kind == "rejected":
        reason = rest[len("reason=") :].strip() if rest.startswith("reason=") else rest
        return HostEvent(kind="rejected", reason=reason or None)

    if kind == "paired":
        peer = rest[len("peer=") :].strip() if rest.startswith("peer=") else rest.strip()
        return HostEvent(kind="paired", detail=peer or None)

    return None


# ---------------------------------------------------------------------------
# GUI Settings model & 0600 atomic persistence (zero-write in portable mode)
# ---------------------------------------------------------------------------

VALID_LANGUAGES = ("en", "pl")
VALID_CURSOR_MODES = ("local", "embedded")
VALID_INPUT_MODES = ("auto-translate", "physical")
VALID_QUALITY_PROFILES = ("auto", "coding", "balanced", "ultra-low-latency", "max-quality")
VALID_RESOLUTION_SCALES = ("auto", "native", "75", "50")
VALID_DEFAULT_DEVICE_ACTIONS = ("desktop", "apps", "details", "remembered")
VALID_STARTUP_TABS = ("devices", "apps", "workspaces")


@dataclass
class AppSettings:
    """User-configurable settings for the Quickmote Linux desktop app."""

    lang: str = "en"
    host_port: int = 4433
    cursor_mode: str = "local"
    input_mode: str = "auto-translate"
    portable: bool = False
    allow_loopback: bool = False
    host_fps: int = 60
    reconnect_window_secs: int = 120
    quality_profile: str = "auto"
    resolution_scale: str = "auto"
    max_bitrate_kbps: Optional[int] = None
    capture_gestures: bool = True
    default_device_action: str = "desktop"
    startup_tab: str = "devices"
    enable_corner_dwell: bool = False
    game_mode_enabled: bool = False
    launcher_indexing: str = "favorites"
    pinned_apps: tuple[str, ...] = ()
    hidden_apps: tuple[str, ...] = ()
    workspaces: tuple[SavedWorkspace, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        return {
            "lang": self.lang,
            "host_port": self.host_port,
            "cursor_mode": self.cursor_mode,
            "input_mode": self.input_mode,
            "capture_gestures": self.capture_gestures,
            "portable": self.portable,
            "allow_loopback": self.allow_loopback,
            "host_fps": self.host_fps,
            "reconnect_window_secs": self.reconnect_window_secs,
            "quality_profile": self.quality_profile,
            "resolution_scale": self.resolution_scale,
            "max_bitrate_kbps": self.max_bitrate_kbps,
            "default_device_action": self.default_device_action,
            "startup_tab": self.startup_tab,
            "enable_corner_dwell": self.enable_corner_dwell,
            "game_mode_enabled": self.game_mode_enabled,
            "launcher_indexing": self.launcher_indexing,
            "pinned_apps": list(self.pinned_apps),
            "hidden_apps": list(self.hidden_apps),
            "workspaces": [ws.to_dict() for ws in self.workspaces],
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> AppSettings:
        lang = data.get("lang", "en")
        if lang not in VALID_LANGUAGES:
            lang = "en"

        host_port = data.get("host_port", 4433)
        if isinstance(host_port, bool) or not isinstance(host_port, int) or not (1 <= host_port <= 65535):
            host_port = 4433

        cursor_mode = data.get("cursor_mode", "local")
        if cursor_mode not in VALID_CURSOR_MODES:
            cursor_mode = "local"

        input_mode = data.get("input_mode", "auto-translate")
        if input_mode not in VALID_INPUT_MODES:
            input_mode = "auto-translate"

        capture_gestures = data.get("capture_gestures", True)
        if not isinstance(capture_gestures, bool):
            capture_gestures = True

        portable = bool(data.get("portable", False))
        allow_loopback = bool(data.get("allow_loopback", False))

        host_fps = data.get("host_fps", 60)
        if isinstance(host_fps, bool) or not isinstance(host_fps, int) or not (1 <= host_fps <= 240):
            host_fps = 60

        reconnect_window_secs = data.get("reconnect_window_secs", 120)
        if (
            isinstance(reconnect_window_secs, bool)
            or not isinstance(reconnect_window_secs, int)
            or not (0 <= reconnect_window_secs <= 3600)
        ):
            reconnect_window_secs = 120

        quality_profile = data.get("quality_profile", "auto")
        if quality_profile not in VALID_QUALITY_PROFILES:
            quality_profile = "auto"

        resolution_scale = data.get("resolution_scale", "auto")
        if resolution_scale not in VALID_RESOLUTION_SCALES:
            resolution_scale = "auto"

        max_bitrate_raw = data.get("max_bitrate_kbps", None)
        max_bitrate_kbps: Optional[int] = None
        if (
            max_bitrate_raw is not None
            and not isinstance(max_bitrate_raw, bool)
            and isinstance(max_bitrate_raw, int)
            and 1 <= max_bitrate_raw <= 500_000
        ):
            max_bitrate_kbps = max_bitrate_raw

        default_device_action = data.get("default_device_action", "desktop")
        if default_device_action not in VALID_DEFAULT_DEVICE_ACTIONS:
            default_device_action = "desktop"

        startup_tab = data.get("startup_tab", "devices")
        if startup_tab not in VALID_STARTUP_TABS:
            startup_tab = "devices"

        enable_corner_dwell = data.get("enable_corner_dwell", False)
        if not isinstance(enable_corner_dwell, bool):
            enable_corner_dwell = False

        game_mode_enabled = data.get("game_mode_enabled", False)
        if not isinstance(game_mode_enabled, bool):
            game_mode_enabled = False

        launcher_indexing = data.get("launcher_indexing", "favorites")
        if launcher_indexing not in VALID_LAUNCHER_INDEXING:
            launcher_indexing = "favorites"

        raw_pinned = data.get("pinned_apps", ())
        pinned_apps = tuple(
            sorted({str(k) for k in raw_pinned if isinstance(k, str) and k.strip()})
            if isinstance(raw_pinned, list)
            else ()
        )
        raw_hidden = data.get("hidden_apps", ())
        hidden_apps = tuple(
            sorted({str(k) for k in raw_hidden if isinstance(k, str) and k.strip()})
            if isinstance(raw_hidden, list)
            else ()
        )

        raw_workspaces = data.get("workspaces", ())
        parsed_workspaces: list[SavedWorkspace] = []
        if isinstance(raw_workspaces, list):
            seen_ws_ids: set[str] = set()
            for item in raw_workspaces:
                try:
                    ws = SavedWorkspace.from_dict(item)
                except AppCoreError:
                    continue
                if ws.workspace_id not in seen_ws_ids:
                    seen_ws_ids.add(ws.workspace_id)
                    parsed_workspaces.append(ws)
        workspaces = tuple(parsed_workspaces)

        return cls(
            lang=lang,
            host_port=host_port,
            cursor_mode=cursor_mode,
            input_mode=input_mode,
            capture_gestures=capture_gestures,
            portable=portable,
            allow_loopback=allow_loopback,
            host_fps=host_fps,
            reconnect_window_secs=reconnect_window_secs,
            quality_profile=quality_profile,
            resolution_scale=resolution_scale,
            max_bitrate_kbps=max_bitrate_kbps,
            default_device_action=default_device_action,
            startup_tab=startup_tab,
            enable_corner_dwell=enable_corner_dwell,
            game_mode_enabled=game_mode_enabled,
            launcher_indexing=launcher_indexing,
            pinned_apps=pinned_apps,
            hidden_apps=hidden_apps,
            workspaces=workspaces,
        )


LOGIN_ENTRY = """[Desktop Entry]
Type=Application
Name=Quickmote
TryExec=/usr/bin/quickmote
Exec=/usr/bin/quickmote --share-at-login
Terminal=false
"""


def login_sharing(directory: Path) -> bool:
    try:
        return (directory / "quickmote.desktop").read_text() == LOGIN_ENTRY
    except (OSError, UnicodeError):
        return False


def set_login_sharing(directory: Path, enabled: bool) -> None:
    """Only manage the entry created by Quickmote, never overwrite a custom launcher."""
    path = directory / "quickmote.desktop"
    if login_sharing(directory):
        if not enabled:
            path.unlink()
    elif enabled:
        directory.mkdir(parents=True, exist_ok=True)
        with path.open("x") as entry:
            entry.write(LOGIN_ENTRY)


def default_settings_path(config_dir: Optional[Union[str, Path]] = None) -> Path:
    """Returns the settings JSON path (default ``~/.config/quickmote/gui-settings.json``)."""
    base = Path(config_dir) if config_dir is not None else (Path.home() / ".config" / "quickmote")
    return base / "gui-settings.json"


def load_settings(
    config_dir: Optional[Union[str, Path]] = None, portable: bool = False
) -> AppSettings:
    """Loads GUI settings from disk, returning defaults if absent, unreadable, or portable."""
    if portable:
        return AppSettings(portable=True)
    path = default_settings_path(config_dir)
    if not path.is_file():
        return AppSettings(lang="pl" if (locale.getlocale()[0] or "").startswith("pl") else "en")
    try:
        raw = path.read_text(encoding="utf-8")
        data = json.loads(raw)
        if not isinstance(data, dict):
            return AppSettings()
        return AppSettings.from_dict(data)
    except (OSError, json.JSONDecodeError):
        return AppSettings()


def save_settings(
    settings: AppSettings,
    config_dir: Optional[Union[str, Path]] = None,
    portable: Optional[bool] = None,
) -> Optional[Path]:
    """Persists ``AppSettings`` atomically with ``0600`` mode, or no-ops in portable mode."""
    is_portable = settings.portable if portable is None else portable
    if is_portable:
        return None

    path = default_settings_path(config_dir)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path.parent, 0o700)
    except OSError:
        pass

    payload = json.dumps(settings.to_dict(), indent=2, sort_keys=True) + "\n"
    fd, tmp_name = tempfile.mkstemp(prefix=".gui-settings-", suffix=".tmp", dir=str(path.parent))
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload)
            handle.flush()
        os.replace(tmp_name, path)
        os.chmod(path, 0o600)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return path


# ---------------------------------------------------------------------------
# English & Polish UI Localization
# ---------------------------------------------------------------------------

_EN_STRINGS: dict[str, str] = {
    "picker": "Allow system permission prompts on the first connection",
    "share": "Share this computer",
    "join": "Connect to another computer",
    "welcome": "What would you like to do?",
    "intro": "Use the same Tailscale network on both computers. Quickmote needs no account.",
    "networkInstall": "Install Tailscale",
    "installHelp": "Open the Tailscale download in your software installer. After installation, select Check again.",
    "loginHelp": "Approve the system prompt and sign in to Tailscale in your browser.",
    "connectHelp": "Approve the system prompt to connect this computer to Tailscale.",
    "approvalHelp": "Ask your network administrator to approve this device.",
    "networkBusy": "Waiting for Tailscale…",
    "networkFailed": "Tailscale setup did not finish. Check your connection and try again.",
    "networkGuide": "Open Tailscale help",
    "renew": "This code is inactive. Generate a new code and compare it on both screens.",
    "networkLogin": "Sign in to Tailscale",
    "networkStart": "Connect to Tailscale",
    "retry": "Check again",
    "choose": "Select a computer or paste a pairing link",
    "details": "Advanced",
    "pairNow": "Pair and connect",
    "invite": "Allow access and show code",
    "consent": "Sharing enables incoming connections. Anyone with this code on your network can view and control this computer and sync text. Only share it with a device you trust.",
    "paste": "Enter code or paste pairing link",
    "pasteLink": "Paste pairing link",
    "copyLink": "Copy pairing link",
    "pairHelp": "Open Pairing code on the other computer. Select its name and enter its code, or paste its link. For a missing computer, enter its address in Advanced.",
    "loginFailed": "Could not save startup settings. Check your autostart folder permissions and try again.",
    "login": "Start sharing at login",
    "background": "Keep Quickmote running in the background",
    "endShare": "Closing this window will stop remote access.",
    "quitShare": "Stop sharing and quit",
    "networkOnly": "On network",
    "connecting": "Connecting…",
    "reconnecting": "Reconnecting…",
    "hostHelp": "No response. Check Tailscale and incoming access on the other computer.",
    "check": "Type here from the remote window, disconnect and reconnect from saved devices. Portable guests need a new code. Enable automatic sharing in Settings.",
    "failed": "Check the code or ask for a new one on the other computer.",
    "approve": "Codes match. Activate code",
    "desktopReady": "Desktop ready",
    "viewOnly": "View only. Check remote control permissions on the sharing computer.",
    "testInput": "Type here to test remote control",
    "ready": "Ready to pair",
    "pairDone": "Paired. Manage access in the device menu.",
    "startHelp": "After sign-in, trusted devices can connect while Quickmote runs. Turn off this option to stop automatic sharing.",
    "confirm": "Compare the name and code on both screens. Activate the code on the sharing computer before pairing.",
    "app_title": "Quickmote",
    "header_incoming_host": "Incoming access",
    "host_status_off": "Host off",
    "host_status_starting": "Starting host…",
    "host_status_ready": "Listening for connections",
    "host_status_connected": "Client connected",
    "host_status_rejected": "Host: Rejected ({reason})",
    "host_status_error": "Host error",
    "host_event_paired": "Paired new client: {peer}",
    "host_event_paired_generic": "Paired new client",
    "banner_dismiss": "Dismiss",
    "btn_pair": "Pairing code",
    "btn_pair_device": "Pair",
    "btn_refresh": "Refresh",
    "btn_add_pair_device": "Add Device",
    "tab_devices": "Devices",
    "tab_diagnostics": "Diagnostics",
    "tab_settings": "Settings",
    "this_computer": "This computer",
    "filter_all": "All",
    "no_matches": "No matching devices",
    "reset_filter": "Clear filters",
    "more_actions": "Device actions",
    "copy_address": "Copy address",
    "empty_title": "No devices yet",
    "empty_subtitle": "Add a computer using its pairing code, or share this computer’s code to allow access.",
    "status_active": "Connected",
    "network_unavailable": "Unavailable",
    "pair_tab": "Pair with Code",
    "manual_tab": "Manual",
    "pair_instructions": "On the other computer, turn on Incoming access and open Pairing code. Enter its code or paste the QR link below.",
    "settings_host": "Incoming connections",
    "settings_client": "Remote desktop",
    "diag_identity": "Local Identity",
    "diag_storage": "Storage Mode",
    "diag_device_id": "Device ID",
    "diag_resources": "Resource Footprint",
    "diag_sessions": "Trust & Sessions",
    "diag_active": "Active sessions",
    "diag_fp": "Fingerprint",
    "search_placeholder": "Search by name, address or ID",
    "section_favorites": "Favorites",
    "section_other_devices": "Other Devices",
    "status_online": "Online",
    "status_offline": "Offline",
    "badge_direct": "Direct",
    "badge_relayed": "Relayed",
    "badge_manual": "Manual",
    "badge_paired": "Paired",
    "badge_unpaired": "Discovered",
    "btn_favorite_add": "Favorite",
    "btn_favorite_remove": "Unfavorite",
    "btn_connect": "Connect",
    "btn_disconnect": "Disconnect",
    "btn_permissions": "Permissions",
    "btn_revoke": "Revoke Access",
    "btn_wake": "Wake",
    "wake_planned_tooltip": "Wake-on-LAN is planned for 0.3",
    "status_bar_ready": "Ready",
    "status_bar_refreshing": "Refreshing devices and status...",
    "status_bar_connecting": "Connecting to {name}...",
    "status_bar_connected": "Connected session active for {name}",
    "status_bar_disconnected": "Disconnected from {name}",
    "status_bar_binary_missing": "A required component is missing. Reinstall Quickmote from the .deb package.",
    "identity_uninitialized": "Not initialized yet",
    "diag_platform": "Platform",
    "diag_encoders": "Video Encoders",
    "diag_decoders": "Video Decoders",
    "diag_touchpad_gestures": "Trackpad Gestures",
    "diag_tailscale": "Tailscale",
    "diag_rss_mb": "Process RSS",
    "diag_binary_mb": "Binary Size",
    "diag_paired_count": "Paired Devices (Active)",
    "diag_unmeasured": "Unmeasured",
    "diag_loading": "Loading diagnostics...",
    "optional": "optional",
    "settings_fps": "Frame rate",
    "diag_peers": "Peers",
    "settings_language": "Language",
    "settings_host_port": "Host Listening Port",
    "settings_cursor_mode": "Host Cursor Mode",
    "settings_cursor_local": "Local (0 ms client cursor)",
    "settings_cursor_embedded": "Embedded (host video cursor)",
    "settings_input_mode": "Keyboard Input Mode",
    "settings_capture_gestures": "Capture trackpad gestures in sessions",
    "settings_input_auto": "Auto-Translate (Ctrl/Cmd & Polish)",
    "settings_input_physical": "Physical (1:1 keycodes)",
    "settings_quality_profile": "Quality Profile",
    "settings_quality_auto": "Auto (adaptive)",
    "settings_quality_coding": "Coding (sharp text)",
    "settings_quality_balanced": "Balanced",
    "settings_quality_ultra_low_latency": "Ultra-Low Latency",
    "settings_quality_max_quality": "Max Quality",
    "settings_resolution_scale": "Resolution Scale",
    "settings_scale_auto": "Auto (match display)",
    "settings_scale_native": "Native (100%)",
    "settings_scale_75": "75%",
    "settings_scale_50": "50%",
    "settings_max_bitrate": "Max Bitrate (kbps, 0 = Auto)",
    "settings_portable_mode": "Portable Mode (write zero files to disk)",
    "settings_allow_loopback": "Allow Loopback (127.0.0.1 testing)",
    "settings_saved": "Settings saved",
    "settings_portable_notice": "Portable mode active — settings are kept in memory only.",
    "btn_save_settings": "Save Settings",
    "dialog_pair_title": "Pair a New Device",
    "dialog_pair_details": "Host name and address",
    "dialog_pair_tab_accept": "Accept Client",
    "dialog_pair_host_name": "Host Name",
    "dialog_pair_host_addr": "Host Address (ip:port)",
    "dialog_pair_generate_btn": "Generate 5-Min Code",
    "dialog_pair_code_label": "Single-Use Code",
    "dialog_pair_expires": "Expires in {secs}",
    "dialog_pair_expired": "Code expired — generate a new code",
    "dialog_pair_copy_code": "Copy Code",
    "dialog_pair_copy_qr": "Copy QR URI",
    "dialog_pair_copied": "Copied to clipboard",
    "dialog_pair_accept_code": "Pairing Code",
    "dialog_pair_peer_name": "Client Device Name",
    "dialog_pair_peer_fp": "Client SHA-256 Fingerprint",
    "dialog_pair_accept_btn": "Accept & Trust Client",
    "dialog_pair_accepted_msg": "Paired {name}! Confirmation code: {code}",
    "dialog_pair_remote_title": "Pair Device",
    "dialog_pair_remote_instructions": "On {name}, turn on Incoming access and open Pairing code. Enter its code or paste the QR link below.",
    "dialog_pair_remote_code_label": "Pairing Code",
    "dialog_pair_remote_code_placeholder": "XXXX-XXXX",
    "dialog_pair_remote_qr_placeholder": "Paste quickmote://pair?... URI to auto-fill (optional)",
    "dialog_pair_remote_submit": "Pair and connect",
    "dialog_pair_remote_success": "Paired with {name}",
    "dialog_add_title": "Add Device",
    "dialog_add_parse_qr_btn": "Auto-Fill from QR URI",
    "dialog_add_name": "Device Name",
    "dialog_add_addr": "Host Address (ip:port)",
    "dialog_add_fp": "Host SHA-256 Fingerprint",
    "dialog_add_favorite": "Add to Favorites",
    "dialog_add_submit": "Save Device",
    "dialog_perms_title": "Device Permissions",
    "dialog_perms_subtitle": "Configure allowed capabilities for {name}:",
    "perm_view": "View screen (view)",
    "perm_control": "Mouse & keyboard control (control)",
    "perm_clipboard": "Clipboard synchronization (clipboard)",
    "dialog_perms_save": "Update Permissions",
    "btn_cancel": "Cancel",
    "btn_close": "Close",
    "confirm_revoke_title": "Revoke Device Trust",
    "confirm_revoke_body": "Immediately revoke trust for '{name}'? Future connections will be rejected until re-paired.",
    "err_missing_fields": "Please fill in all required fields.",
    "err_no_tailscale_ip": "No local Tailscale IPv4 detected. Enable 'Allow Loopback' in Settings for local 127.0.0.1 testing or start Tailscale.",
    "tab_apps": "Apps",
    "tab_workspaces": "Workspaces",
    "btn_apps": "Apps",
    "btn_desktop": "Desktop",
    "btn_launch_app": "Launch",
    "btn_pin_app": "Pin",
    "btn_unpin_app": "Unpin",
    "btn_hide_app": "Hide",
    "btn_unhide_app": "Show again",
    "apps_show_hidden": "Show hidden ({count})",
    "apps_hidden_badge": "Hidden",
    "apps_view_pinned": "Pinned",
    "apps_view_running": "Running",
    "apps_view_recent": "Recent",
    "apps_view_all": "All",
    "apps_search_placeholder": "Search remote apps by name, ID or host",
    "apps_filter_all_hosts": "All hosts",
    "apps_filter_all_os": "All OS",
    "apps_layout_list": "List",
    "apps_layout_grid": "Grid",
    "apps_empty_title": "No remote apps available",
    "apps_empty_subtitle": "Connect or pair with a host that permits remote applications to browse and launch apps here.",
    "apps_launching": "Launching {name} on {host}…",
    "apps_notice_isolation_failed": "Could not start a separate app session. Check Xvfb, Weston and D-Bus on the Linux host. The desktop was not shared.",
    "apps_notice_app_exited": "The application closed before opening a window in the separate session. Some Snap, single-instance, or system apps cannot run isolated. The desktop was not shared.",
    "apps_notice_app_missing": "The application executable was not found on the Linux host. Refresh the app list or reinstall the app. The desktop was not shared.",
    "apps_notice_window_missing": "Could not find the app window on the Mac. Check Screen Recording permission. The desktop was not shared.",
    "apps_notice_permission_denied": "Remote apps access is not permitted on this host. Open Permissions on the host and choose the “My Devices” or “Apps Only” preset (required for devices paired on older versions).",
    "apps_notice_older_peer": "This host is running an older Quickmote version without Seamless Apps support. Remote Desktop still works; update Quickmote on the host to browse apps.",
    "apps_notice_unreachable": "Could not reach this host to load its app catalog. Make sure Incoming access is turned on and Tailscale is connected.",
    "preset_title": "Access Preset",
    "preset_my_devices_label": "My Devices (Full Access)",
    "preset_my_devices_desc": "Full desktop, seamless apps, remote input, and clipboard for your own devices.",
    "preset_desktop_only_label": "Desktop Only",
    "preset_desktop_only_desc": "Full remote desktop access without exposing the remote app catalog.",
    "preset_apps_only_label": "Apps Only",
    "preset_apps_only_desc": "Browse and launch remote apps in native windows without full desktop access.",
    "preset_selected_apps_label": "Selected Apps",
    "preset_selected_apps_desc": "Allow access strictly to explicitly approved applications.",
    "preset_view_only_label": "View Only",
    "preset_view_only_desc": "Screen observation only without remote mouse, keyboard, or clipboard input.",
    "preset_custom_label": "Custom",
    "preset_custom_desc": "Choose individual capabilities manually.",
    "cap_notice_gnome_wayland_physical_windows": "On GNOME Wayland, Seamless Apps opens a separate window with its own mouse and keyboard. It requires Xvfb, Weston and D-Bus on the host.",
    "cap_notice_macos_13_capture_limits": "macOS 13 requires Screen Recording and Accessibility permissions and uses legacy window capture limits without the macOS 14.2+ content sharing picker.",
    "cap_notice_macos_14_2_picker_grants": "macOS 14.2+ supports per-window ScreenCaptureKit sharing via the system picker; Screen Recording and Accessibility permissions are still required.",
    "settings_seamless": "Seamless Apps & Experience",
    "settings_default_device_action": "Default Device Action",
    "settings_action_desktop": "Open Desktop",
    "settings_action_apps": "Open Apps",
    "settings_action_details": "Show Details",
    "settings_action_remembered": "Remember Last Action",
    "settings_startup_tab": "Startup View",
    "settings_enable_corner_dwell": "Enable corner-dwell window controls",
    "settings_game_mode_enabled": "Enable Game Mode (relative pointer & suppressed hover UI)",
    "settings_launcher_indexing": "Desktop Launcher Indexing",
    "settings_indexing_favorites": "Favorites (Pinned Apps)",
    "settings_indexing_all": "All Allowed Apps",
    "settings_indexing_manual": "Manual Only",
    "apps_more_actions": "App actions",
    "apps_clear_filters": "Browse all apps",
    "workspace_new": "New Workspace",
    "workspace_edit": "Edit",
    "workspace_delete": "Delete",
    "workspace_open": "Open Workspace",
    "workspace_empty_title": "No saved workspaces",
    "workspace_empty_subtitle": "Group remote apps across your computers to launch them together in one click.",
    "workspace_name_label": "Workspace Name",
    "workspace_name_placeholder": "e.g. Coding, Design, Daily Ops",
    "workspace_select_apps": "Applications in Workspace",
    "workspace_search_apps_placeholder": "Filter apps by name or host",
    "workspace_add_to": "Add to Workspace",
    "workspace_new_with_app": "New Workspace with this app…",
    "workspace_incomplete_warning": "Some apps in this workspace are currently offline or unavailable.",
    "workspace_save": "Save Workspace",
    "workspace_cancel": "Cancel",
    "workspace_dialog_new_title": "New Workspace",
    "workspace_dialog_edit_title": "Edit Workspace",
    "workspace_offline_targets_header": "Saved apps from offline hosts (preserved)",
    "workspace_no_apps_available": "No remote apps loaded yet. Connect an online host in Apps to add applications.",
    "workspace_err_name_required": "Please enter a workspace name.",
    "workspace_err_no_apps": "Select at least one application for this workspace.",
    "workspace_confirm_delete_title": "Delete Workspace",
    "workspace_confirm_delete_body": "Delete workspace '{name}'? Your remote apps will not be affected.",
    "workspace_opening": "Opening workspace {name} ({count})…",
    "workspace_nothing_launchable": "No apps in '{name}' are currently reachable. Bring their hosts online first.",
    "workspace_app_count_one": "1 app",
    "workspace_app_count_many": "{count} apps",
    "workspace_offline_badge": "Offline",
    "workspace_saved_status": "Saved workspace {name}",
}

_PL_STRINGS: dict[str, str] = {
    "picker": "Zezwól na pytania systemu o uprawnienia przy pierwszym połączeniu",
    "share": "Udostępnij ten komputer",
    "join": "Połącz z innym komputerem",
    "welcome": "Co chcesz zrobić?",
    "intro": "Połącz oba komputery z tą samą siecią Tailscale. Quickmote nie wymaga konta.",
    "networkInstall": "Zainstaluj Tailscale",
    "installHelp": "Otwórz pobrany pakiet Tailscale w instalatorze. Po instalacji wybierz Sprawdź ponownie.",
    "loginHelp": "Zatwierdź prośbę systemu i zaloguj się do Tailscale w przeglądarce.",
    "connectHelp": "Zatwierdź prośbę systemu, aby połączyć ten komputer z Tailscale.",
    "approvalHelp": "Poproś administratora sieci o zatwierdzenie tego urządzenia.",
    "networkBusy": "Oczekiwanie na Tailscale…",
    "networkFailed": "Nie ukończono konfiguracji Tailscale. Sprawdź połączenie i spróbuj ponownie.",
    "networkGuide": "Otwórz pomoc Tailscale",
    "renew": "Kod jest już nieaktywny. Wygeneruj nowy kod i porównaj go na obu ekranach.",
    "networkLogin": "Zaloguj się do Tailscale",
    "networkStart": "Połącz z Tailscale",
    "retry": "Sprawdź ponownie",
    "choose": "Wybierz komputer lub wklej link parowania",
    "details": "Zaawansowane",
    "pairNow": "Sparuj i połącz",
    "invite": "Zezwól na dostęp i pokaż kod",
    "consent": "Udostępnienie włączy połączenia przychodzące. Osoba z kodem w Twojej sieci może widzieć ekran, sterować komputerem i synchronizować tekst. Udostępnij kod tylko zaufanemu urządzeniu.",
    "paste": "Wpisz kod lub wklej link parowania",
    "pasteLink": "Wklej link parowania",
    "copyLink": "Kopiuj link do parowania",
    "pairHelp": "Otwórz Kod parowania na drugim komputerze. Wybierz jego nazwę i wpisz kod lub wklej link. Jeśli brakuje komputera, wpisz jego adres w opcjach zaawansowanych.",
    "loginFailed": "Nie udało się zapisać ustawień uruchamiania. Sprawdź uprawnienia do folderu autostartu i spróbuj ponownie.",
    "login": "Udostępniaj po zalogowaniu",
    "background": "Pozostaw Quickmote w tle",
    "endShare": "Zamknięcie okna wyłączy zdalny dostęp.",
    "quitShare": "Wyłącz dostęp i zakończ",
    "networkOnly": "W sieci",
    "connecting": "Łączenie…",
    "reconnecting": "Wznawianie…",
    "hostHelp": "Brak odpowiedzi. Sprawdź Tailscale i zdalny dostęp na drugim komputerze.",
    "check": "Wpisz tekst ze zdalnego okna, rozłącz się i połącz z listy zapisanych urządzeń. Gość w trybie przenośnym potrzebuje nowego kodu. Autostart włączysz w ustawieniach.",
    "failed": "Sprawdź kod lub wygeneruj nowy na drugim komputerze.",
    "approve": "Kody są zgodne. Aktywuj kod",
    "desktopReady": "Pulpit gotowy",
    "viewOnly": "Tylko podgląd. Sprawdź uprawnienia sterowania na udostępnianym komputerze.",
    "testInput": "Wpisz tekst, aby sprawdzić sterowanie",
    "ready": "Gotowy do parowania",
    "pairDone": "Sparowano. Zarządzaj dostępem w menu urządzenia.",
    "startHelp": "Po zalogowaniu zaufane urządzenia mogą się łączyć, gdy działa Quickmote. Wyłącz tę opcję, aby zatrzymać automatyczne udostępnianie.",
    "confirm": "Porównaj nazwę i kod na obu ekranach. Aktywuj kod na udostępnianym komputerze przed parowaniem.",
    "app_title": "Quickmote",
    "header_incoming_host": "Zdalny dostęp",
    "host_status_off": "Host wyłączony",
    "host_status_starting": "Uruchamianie hosta…",
    "host_status_ready": "Nasłuchiwanie połączeń",
    "host_status_connected": "Klient połączony",
    "host_status_rejected": "Host: Odrzucono ({reason})",
    "host_status_error": "Błąd hosta",
    "host_event_paired": "Sparowano nowego klienta: {peer}",
    "host_event_paired_generic": "Sparowano nowego klienta",
    "banner_dismiss": "Zamknij",
    "btn_pair": "Kod parowania",
    "btn_pair_device": "Paruj",
    "btn_refresh": "Odśwież",
    "btn_add_pair_device": "Dodaj urządzenie",
    "tab_devices": "Urządzenia",
    "tab_diagnostics": "Diagnostyka",
    "tab_settings": "Ustawienia",
    "this_computer": "Ten komputer",
    "filter_all": "Wszystkie",
    "no_matches": "Brak pasujących urządzeń",
    "reset_filter": "Wyczyść filtry",
    "more_actions": "Opcje urządzenia",
    "copy_address": "Kopiuj adres",
    "empty_title": "Brak urządzeń",
    "empty_subtitle": "Dodaj komputer za pomocą jego kodu parowania lub udostępnij kod tego komputera, aby zezwolić na dostęp.",
    "status_active": "Połączono",
    "network_unavailable": "Niedostępne",
    "pair_tab": "Paruj kodem",
    "manual_tab": "Ręcznie",
    "pair_instructions": "Na drugim komputerze włącz Zdalny dostęp i otwórz Kod parowania. Wpisz kod lub wklej link z kodu QR.",
    "settings_host": "Połączenia przychodzące",
    "settings_client": "Pulpit zdalny",
    "diag_identity": "Lokalna tożsamość",
    "diag_storage": "Tryb zapisu",
    "diag_device_id": "ID urządzenia",
    "diag_resources": "Zużycie zasobów",
    "diag_sessions": "Zaufanie i sesje",
    "diag_active": "Aktywne sesje",
    "diag_fp": "Odcisk klucza",
    "search_placeholder": "Szukaj po nazwie, adresie lub ID",
    "section_favorites": "Ulubione",
    "section_other_devices": "Inne urządzenia",
    "status_online": "Online",
    "status_offline": "Offline",
    "badge_direct": "Bezpośrednie",
    "badge_relayed": "Przez przekaźnik",
    "badge_manual": "Ręczne",
    "badge_paired": "Sparowane",
    "badge_unpaired": "Wykryte",
    "btn_favorite_add": "Ulubione",
    "btn_favorite_remove": "Usuń z ulubionych",
    "btn_connect": "Połącz",
    "btn_disconnect": "Rozłącz",
    "btn_permissions": "Uprawnienia",
    "btn_revoke": "Cofnij dostęp",
    "btn_wake": "Wybudź",
    "wake_planned_tooltip": "Wake-on-LAN jest planowane w wersji 0.3",
    "status_bar_ready": "Gotowy",
    "status_bar_refreshing": "Odświeżanie urządzeń i statusu...",
    "status_bar_connecting": "Łączenie z {name}...",
    "status_bar_connected": "Aktywna sesja z {name}",
    "status_bar_disconnected": "Rozłączono z {name}",
    "status_bar_binary_missing": "Brakuje wymaganego składnika. Zainstaluj Quickmote ponownie z pakietu .deb.",
    "identity_uninitialized": "Jeszcze niezainicjalizowane",
    "diag_platform": "Platforma",
    "diag_encoders": "Enkodery wideo",
    "diag_decoders": "Dekodery wideo",
    "diag_touchpad_gestures": "Gesty gładzika",
    "diag_tailscale": "Tailscale",
    "diag_rss_mb": "Pamięć RSS procesu",
    "diag_binary_mb": "Rozmiar binarki",
    "diag_paired_count": "Aktywne sparowane urządzenia",
    "diag_unmeasured": "Nie zmierzono",
    "diag_loading": "Wczytywanie diagnostyki...",
    "optional": "opcjonalnie",
    "settings_fps": "Liczba klatek na sekundę",
    "diag_peers": "Urządzenia",
    "settings_language": "Język",
    "settings_host_port": "Port nasłuchu hosta",
    "settings_cursor_mode": "Tryb kursora hosta",
    "settings_cursor_local": "Lokalny (kursor klienta 0 ms)",
    "settings_cursor_embedded": "Osadzony (kursor w obrazie hosta)",
    "settings_input_mode": "Tryb klawiatury",
    "settings_capture_gestures": "Przechwytuj gesty gładzika w sesjach",
    "settings_input_auto": "Auto-tłumaczenie (Ctrl/Cmd i polskie znaki)",
    "settings_input_physical": "Fizyczny (klawisze 1:1)",
    "settings_quality_profile": "Profil jakości",
    "settings_quality_auto": "Auto (adaptacyjny)",
    "settings_quality_coding": "Programowanie (ostry tekst)",
    "settings_quality_balanced": "Zrównoważony",
    "settings_quality_ultra_low_latency": "Ultraniskie opóźnienie",
    "settings_quality_max_quality": "Maksymalna jakość",
    "settings_resolution_scale": "Skala rozdzielczości",
    "settings_scale_auto": "Auto (dopasuj do ekranu)",
    "settings_scale_native": "Natywna (100%)",
    "settings_scale_75": "75%",
    "settings_scale_50": "50%",
    "settings_max_bitrate": "Maks. przepływność (kbps, 0 = Auto)",
    "settings_portable_mode": "Tryb przenośny (bez zapisu plików na dysk)",
    "settings_allow_loopback": "Zezwól na loopback (testy 127.0.0.1)",
    "settings_saved": "Zapisano ustawienia",
    "settings_portable_notice": "Aktywny tryb przenośny — ustawienia są przechowywane tylko w pamięci.",
    "btn_save_settings": "Zapisz ustawienia",
    "dialog_pair_title": "Paruj nowe urządzenie",
    "dialog_pair_details": "Nazwa i adres hosta",
    "dialog_pair_tab_accept": "Zaakceptuj klienta",
    "dialog_pair_host_name": "Nazwa hosta",
    "dialog_pair_host_addr": "Adres hosta (ip:port)",
    "dialog_pair_generate_btn": "Generuj kod (5 min)",
    "dialog_pair_code_label": "Jednorazowy kod",
    "dialog_pair_expires": "Wygasa za {secs}",
    "dialog_pair_expired": "Kod wygasł — wygeneruj nowy kod",
    "dialog_pair_copy_code": "Kopiuj kod",
    "dialog_pair_copy_qr": "Kopiuj QR URI",
    "dialog_pair_copied": "Skopiowano do schowka",
    "dialog_pair_accept_code": "Kod parowania",
    "dialog_pair_peer_name": "Nazwa urządzenia klienta",
    "dialog_pair_peer_fp": "Odcisk SHA-256 klienta",
    "dialog_pair_accept_btn": "Zaakceptuj i zaufaj klientowi",
    "dialog_pair_accepted_msg": "Sparowano {name}! Kod potwierdzenia: {code}",
    "dialog_pair_remote_title": "Paruj urządzenie",
    "dialog_pair_remote_instructions": "Na urządzeniu {name} włącz Zdalny dostęp i otwórz Kod parowania. Wpisz kod lub wklej link z kodu QR.",
    "dialog_pair_remote_code_label": "Kod parowania",
    "dialog_pair_remote_code_placeholder": "XXXX-XXXX",
    "dialog_pair_remote_qr_placeholder": "Wklej URI quickmote://pair?..., aby wypełnić automatycznie (opcjonalnie)",
    "dialog_pair_remote_submit": "Sparuj i połącz",
    "dialog_pair_remote_success": "Sparowano z {name}",
    "dialog_add_title": "Dodaj urządzenie",
    "dialog_add_parse_qr_btn": "Wypełnij z QR URI",
    "dialog_add_name": "Nazwa urządzenia",
    "dialog_add_addr": "Adres hosta (ip:port)",
    "dialog_add_fp": "Odcisk SHA-256 hosta",
    "dialog_add_favorite": "Dodaj do ulubionych",
    "dialog_add_submit": "Zapisz urządzenie",
    "dialog_perms_title": "Uprawnienia urządzenia",
    "dialog_perms_subtitle": "Skonfiguruj dozwolone możliwości dla {name}:",
    "perm_view": "Podgląd ekranu (view)",
    "perm_control": "Sterowanie myszą i klawiaturą (control)",
    "perm_clipboard": "Synchronizacja schowka (clipboard)",
    "dialog_perms_save": "Zapisz uprawnienia",
    "btn_cancel": "Anuluj",
    "btn_close": "Zamknij",
    "confirm_revoke_title": "Cofnij zaufanie urządzenia",
    "confirm_revoke_body": "Natychmiast cofnąć zaufanie dla '{name}'? Przyszłe połączenia będą odrzucane do ponownego sparowania.",
    "err_missing_fields": "Wypełnij wszystkie wymagane pola.",
    "err_no_tailscale_ip": "Nie wykryto lokalnego adresu IPv4 Tailscale. Włącz 'Zezwól na loopback' w Ustawieniach lub uruchom Tailscale.",
    "tab_apps": "Aplikacje",
    "tab_workspaces": "Przestrzenie",
    "btn_apps": "Aplikacje",
    "btn_desktop": "Pulpit",
    "btn_launch_app": "Uruchom",
    "btn_pin_app": "Przypnij",
    "btn_unpin_app": "Odepnij",
    "btn_hide_app": "Ukryj",
    "btn_unhide_app": "Pokaż ponownie",
    "apps_show_hidden": "Pokaż ukryte ({count})",
    "apps_hidden_badge": "Ukryta",
    "apps_view_pinned": "Przypięte",
    "apps_view_running": "Uruchomione",
    "apps_view_recent": "Ostatnie",
    "apps_view_all": "Wszystkie",
    "apps_search_placeholder": "Szukaj zdalnych aplikacji po nazwie, ID lub hoście",
    "apps_filter_all_hosts": "Wszystkie hosty",
    "apps_filter_all_os": "Wszystkie systemy",
    "apps_layout_list": "Lista",
    "apps_layout_grid": "Siatka",
    "apps_empty_title": "Brak dostępnych zdalnych aplikacji",
    "apps_empty_subtitle": "Połącz się lub sparuj z hostem zezwalającym na zdalne aplikacje, aby przeglądać je i uruchamiać tutaj.",
    "apps_launching": "Uruchamianie {name} na {host}…",
    "apps_notice_isolation_failed": "Nie udało się uruchomić osobnej sesji aplikacji. Sprawdź Xvfb, Weston i D-Bus na komputerze z Linuksem. Pulpit nie został udostępniony.",
    "apps_notice_app_exited": "Aplikacja zamknęła się przed otwarciem okna w osobnej sesji. Część aplikacji systemowych, Snap lub jednokopiowych nie obsługuje izolacji. Pulpit nie został udostępniony.",
    "apps_notice_app_missing": "Nie znaleziono pliku wykonywalnego aplikacji na komputerze z Linuksem. Odśwież listę aplikacji lub zainstaluj aplikację ponownie. Pulpit nie został udostępniony.",
    "apps_notice_window_missing": "Nie znaleziono okna aplikacji na Macu. Sprawdź uprawnienia do nagrywania ekranu. Pulpit nie został udostępniony.",
    "apps_notice_permission_denied": "Ten host nie zezwala na dostęp do Zdalnych Aplikacji. Otwórz Uprawnienia na hoście i wybierz profil „Moje urządzenia” lub „Tylko aplikacje” (wymagane dla urządzeń sparowanych w starszej wersji).",
    "apps_notice_older_peer": "Ten host używa starszej wersji Quickmote bez obsługi Zdalnych Aplikacji. Pulpit Zdalny nadal działa; zaktualizuj Quickmote na hoście, aby przeglądać aplikacje.",
    "apps_notice_unreachable": "Nie udało się połączyć z tym hostem, aby pobrać katalog aplikacji. Upewnij się, że Zdalny dostęp jest włączony, a Tailscale działa.",
    "preset_title": "Profil uprawnień",
    "preset_my_devices_label": "Moje urządzenia (pełny dostęp)",
    "preset_my_devices_desc": "Pełny pulpit, zdalne aplikacje, sterowanie i schowek dla Twoich urządzeń.",
    "preset_desktop_only_label": "Tylko pulpit",
    "preset_desktop_only_desc": "Pełny zdalny pulpit bez udostępniania katalogu zdalnych aplikacji.",
    "preset_apps_only_label": "Tylko aplikacje",
    "preset_apps_only_desc": "Przeglądanie i uruchamianie zdalnych aplikacji w osobnych oknach bez pełnego pulpitu.",
    "preset_selected_apps_label": "Wybrane aplikacje",
    "preset_selected_apps_desc": "Dostęp wyłącznie do ręcznie zatwierdzonych aplikacji.",
    "preset_view_only_label": "Tylko podgląd",
    "preset_view_only_desc": "Wyłącznie podgląd ekranu bez sterowania myszą, klawiaturą ani schowkiem.",
    "preset_custom_label": "Własne",
    "preset_custom_desc": "Ręczny wybór poszczególnych uprawnień.",
    "cap_notice_gnome_wayland_physical_windows": "W GNOME Wayland aplikacja zdalna otwiera się w osobnym oknie z niezależną myszą i klawiaturą. Na hoście są wymagane Xvfb, Weston i D-Bus.",
    "cap_notice_macos_13_capture_limits": "macOS 13 wymaga uprawnień Nagrywania ekranu i Dostępności oraz ma starsze ograniczenia przechwytywania okien bez selektora z macOS 14.2+.",
    "cap_notice_macos_14_2_picker_grants": "macOS 14.2+ obsługuje udostępnianie pojedynczych okien przez systemowy selektor ScreenCaptureKit; nadal wymagane są uprawnienia Nagrywania ekranu i Dostępności.",
    "settings_seamless": "Zdalne aplikacje i zachowanie",
    "settings_default_device_action": "Domyślna akcja urządzenia",
    "settings_action_desktop": "Otwórz pulpit",
    "settings_action_apps": "Otwórz aplikacje",
    "settings_action_details": "Pokaż szczegóły",
    "settings_action_remembered": "Zapamiętaj ostatnią akcję",
    "settings_startup_tab": "Widok startowy",
    "settings_enable_corner_dwell": "Włącz sterowanie oknem po najechaniu na róg",
    "settings_game_mode_enabled": "Włącz tryb gry (względny kursor i ukryte paski najechania)",
    "settings_launcher_indexing": "Indeksowanie skrótów pulpitu (.desktop)",
    "settings_indexing_favorites": "Ulubione (przypięte aplikacje)",
    "settings_indexing_all": "Wszystkie dozwolone aplikacje",
    "settings_indexing_manual": "Tylko ręcznie",
    "apps_more_actions": "Opcje aplikacji",
    "apps_clear_filters": "Przeglądaj wszystkie aplikacje",
    "workspace_new": "Nowa przestrzeń",
    "workspace_edit": "Edytuj",
    "workspace_delete": "Usuń",
    "workspace_open": "Otwórz przestrzeń",
    "workspace_empty_title": "Brak zapisanych przestrzeni",
    "workspace_empty_subtitle": "Grupuj zdalne aplikacje z różnych komputerów, aby uruchamiać je razem jednym kliknięciem.",
    "workspace_name_label": "Nazwa przestrzeni",
    "workspace_name_placeholder": "np. Programowanie, Projektowanie, Praca",
    "workspace_select_apps": "Aplikacje w przestrzeni",
    "workspace_search_apps_placeholder": "Filtruj aplikacje po nazwie lub hoście",
    "workspace_add_to": "Dodaj do przestrzeni",
    "workspace_new_with_app": "Nowa przestrzeń z tą aplikacją…",
    "workspace_incomplete_warning": "Część aplikacji w tej przestrzeni jest obecnie offline lub niedostępna.",
    "workspace_save": "Zapisz przestrzeń",
    "workspace_cancel": "Anuluj",
    "workspace_dialog_new_title": "Nowa przestrzeń",
    "workspace_dialog_edit_title": "Edytuj przestrzeń",
    "workspace_offline_targets_header": "Zapisane aplikacje z hostów offline (zachowane)",
    "workspace_no_apps_available": "Nie wczytano jeszcze zdalnych aplikacji. Połącz hosta online w zakładce Aplikacje, aby dodać programy.",
    "workspace_err_name_required": "Wpisz nazwę przestrzeni.",
    "workspace_err_no_apps": "Wybierz co najmniej jedną aplikację do tej przestrzeni.",
    "workspace_confirm_delete_title": "Usuń przestrzeń",
    "workspace_confirm_delete_body": "Usunąć przestrzeń „{name}”? Nie wpłynie to na aplikacje na Twoich hostach.",
    "workspace_opening": "Otwieranie przestrzeni {name} ({count})…",
    "workspace_nothing_launchable": "Żadna aplikacja w przestrzeni „{name}” nie jest teraz osiągalna. Najpierw uruchom ich hosty.",
    "workspace_app_count_one": "1 aplikacja",
    "workspace_app_count_many": "Aplikacje: {count}",
    "workspace_offline_badge": "Offline",
    "workspace_saved_status": "Zapisano przestrzeń {name}",
}


def format_app_touchpad_status(lang: str, status: Any) -> str:
    """Formats Linux touchpad gesture capture status for the desktop app Diagnostics view."""
    from viewer_core import format_touchpad_gesture_status

    return format_touchpad_gesture_status(status, lang)


@dataclass(frozen=True)
class AppLocalization:
    """English and Polish localization provider for the Quickmote desktop app."""

    lang: str
    strings: Mapping[str, str]

    @classmethod
    def for_language(cls, lang: str) -> AppLocalization:
        normalized = (lang or "en").strip().lower()
        if normalized == "pl":
            return cls(lang="pl", strings=dict(_PL_STRINGS))
        return cls(lang="en", strings=dict(_EN_STRINGS))

    def t(self, key: str, **kwargs: Any) -> str:
        """Returns the localized string for ``key`` with optional format arguments."""
        template = self.strings.get(key)
        if template is None:
            template = _EN_STRINGS.get(key, key)
        if kwargs:
            return template.format(**kwargs)
        return template


# ---------------------------------------------------------------------------
# Binary discovery, network helpers, and CliCommandBuilder
# ---------------------------------------------------------------------------


def _is_executable_file(path: Path) -> bool:
    return path.is_file() and os.access(path, os.X_OK)


def resolve_quickmote_binary(
    env: Optional[Mapping[str, str]] = None,
    repo_root: Optional[Path] = None,
    which_fn: Callable[[str], Optional[str]] = shutil.which,
) -> Optional[Path]:
    """Resolves ``quickmote-cli`` checking ``QUICKMOTE_BIN``, target/release, target/debug, and PATH."""
    environ = os.environ if env is None else env
    env_override = environ.get("QUICKMOTE_BIN", "").strip()
    if env_override:
        candidate = Path(env_override)
        if _is_executable_file(candidate):
            return candidate

    root = repo_root if repo_root is not None else Path(__file__).resolve().parent.parent.parent
    for rel in (Path("target") / "release" / "quickmote-cli", Path("target") / "debug" / "quickmote-cli"):
        candidate = root / rel
        if _is_executable_file(candidate):
            return candidate

    found = which_fn("quickmote-cli")
    if found:
        candidate = Path(found)
        if _is_executable_file(candidate):
            return candidate

    return None


def resolve_viewer_script(app_dir: Optional[Path] = None) -> Path:
    """Returns the sibling ``quickmote_linux_viewer.py`` path."""
    base = app_dir if app_dir is not None else Path(__file__).resolve().parent
    return base / "quickmote_linux_viewer.py"


def is_loopback_address(addr: str) -> bool:
    """Returns ``True`` when an ``ip:port`` or ``[ipv6]:port`` string targets loopback."""
    trimmed = addr.strip()
    if not trimmed:
        return False

    host = trimmed
    if trimmed.startswith("["):
        end_bracket = trimmed.find("]")
        if end_bracket != -1:
            host = trimmed[1:end_bracket]
    elif trimmed.count(":") == 1:
        host = trimmed.split(":", 1)[0]

    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def normalize_remote_address(addr: str, default_port: int = 4433) -> str:
    """Ensures a remote host address includes a port (default ``:4433``), bracketing bare IPv6."""
    trimmed = addr.strip()
    if not trimmed:
        return trimmed
    if trimmed.startswith("["):
        end_bracket = trimmed.find("]")
        if end_bracket != -1:
            after = trimmed[end_bracket + 1 :]
            if after.startswith(":") and len(after) > 1:
                return trimmed
            return f"{trimmed[: end_bracket + 1]}:{default_port}"
        return trimmed
    try:
        ip = ipaddress.ip_address(trimmed)
        if isinstance(ip, ipaddress.IPv6Address):
            return f"[{trimmed}]:{default_port}"
        return f"{trimmed}:{default_port}"
    except ValueError:
        pass
    if ":" in trimmed:
        return trimmed
    return f"{trimmed}:{default_port}"


def connect_tailscale(open_login: Callable[[str], None]) -> bool:
    """Request system authorization only on a user-initiated connection."""
    try:
        with subprocess.Popen(
            ["/usr/bin/pkexec", "/usr/bin/tailscale", "up", "--timeout=2m"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            text=True, errors="replace",
        ) as process:
            # Tailscale prints its sign-in link before waiting for browser approval.
            # Never display raw diagnostics or send the link to the log.
            for line in process.stderr:
                url = line.strip()
                if re.fullmatch(r"https://login\.tailscale\.com/a/[A-Za-z0-9_-]+", url):
                    open_login(url)
            return process.wait() == 0
    except OSError:
        return False


def tailscale_download(distro: str, release: str, arch: str) -> str:
    """Resolve the vendor's current package only after the user requests installation."""
    fallback = "https://tailscale.com/download/linux"
    if distro not in ("debian", "ubuntu") or arch not in ("amd64", "arm64") or not release.isalpha():
        return fallback
    root = f"https://pkgs.tailscale.com/stable/{distro}"
    index = f"{root}/dists/{release}/main/binary-{arch}/Packages"
    try:
        with urllib.request.urlopen(index, timeout=8) as response:
            packages = response.read(2_000_000).decode()
        versions = re.findall(
            rf"^Filename: pool/tailscale_([0-9]{{1,4}}\.[0-9]{{1,4}}\.[0-9]{{1,4}})_{arch}\.deb$",
            packages, re.MULTILINE,
        )
        latest = max(versions, key=lambda version: tuple(map(int, version.split("."))))
        return f"{root}/pool/tailscale_{latest}_{arch}.deb"
    except (OSError, ValueError):
        return fallback


def detect_local_tailscale_ipv4(timeout_secs: float = 2.0) -> Optional[str]:
    """Queries local ``tailscale ip -4`` at runtime without persisting any IP address."""
    try:
        proc = subprocess.run(
            ["tailscale", "ip", "-4"],
            capture_output=True,
            text=True,
            timeout=timeout_secs,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    for line in proc.stdout.splitlines():
        candidate = line.strip()
        if not candidate:
            continue
        try:
            ip = ipaddress.ip_address(candidate)
            if isinstance(ip, ipaddress.IPv4Address):
                return candidate
        except ValueError:
            continue
    return None


def default_host_name() -> str:
    """Returns a sanitized local hostname suitable for pairing display."""
    name = socket.gethostname().strip()
    return name if name else "quickmote-host"


# ---------------------------------------------------------------------------
# Subprocess supervision helpers (orphan prevention & graceful teardown)
# ---------------------------------------------------------------------------


def build_child_env(
    base_env: Optional[Mapping[str, str]] = None,
    extra: Optional[Mapping[str, Optional[str]]] = None,
    parent_pid: Optional[int] = None,
) -> dict[str, str]:
    """Builds a child environment injecting ``QUICKMOTE_PARENT_PID`` for orphan prevention."""
    env = dict(os.environ if base_env is None else base_env)
    if extra:
        for key, value in extra.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value
    pid = parent_pid if (parent_pid is not None and parent_pid > 0) else os.getpid()
    env["QUICKMOTE_PARENT_PID"] = str(pid)
    return env


def terminate_process_gracefully(
    proc: Optional[subprocess.Popen[Any]],
    initial_signal: int = signal.SIGINT,
    grace_seconds: float = 1.5,
) -> None:
    """Gracefully terminates a subprocess, escalating SIGINT -> SIGTERM -> SIGKILL and reaping."""
    if proc is None or proc.poll() is not None:
        return

    grace = max(0.0, float(grace_seconds))

    def _signal_and_wait(sig: int, wait_secs: float) -> bool:
        if proc.poll() is not None:
            return True
        try:
            proc.send_signal(sig)
        except (ProcessLookupError, OSError):
            pass
        try:
            proc.wait(timeout=wait_secs)
            return True
        except subprocess.TimeoutExpired:
            return proc.poll() is not None
        except OSError:
            return proc.poll() is not None

    if _signal_and_wait(initial_signal, grace):
        return

    if initial_signal not in (signal.SIGTERM, signal.SIGKILL):
        if _signal_and_wait(signal.SIGTERM, 0.3):
            return

    if initial_signal != signal.SIGKILL:
        if _signal_and_wait(signal.SIGKILL, 1.0):
            return
    else:
        try:
            proc.wait(timeout=1.0)
        except (subprocess.TimeoutExpired, OSError):
            pass


class ManagedProcessTracker:
    """Thread-safe tracker of in-flight short CLI ``Popen`` calls with timeout & shutdown cleanup."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._procs: set[subprocess.Popen[Any]] = set()

    @property
    def active_count(self) -> int:
        with self._lock:
            return len(self._procs)

    def run_with_timeout(
        self,
        argv: Sequence[str],
        timeout_seconds: float = 15.0,
        input_text: Optional[str] = None,
        env: Optional[Mapping[str, str]] = None,
    ) -> subprocess.CompletedProcess[str]:
        """Runs a short CLI subprocess, killing and reaping it on timeout or shutdown."""
        if env is None:
            child_env = build_child_env()
        else:
            child_env = dict(env)
            if "QUICKMOTE_PARENT_PID" not in child_env:
                child_env = build_child_env(base_env=child_env)

        cmd = list(argv)
        with self._lock:
            proc: subprocess.Popen[str] = subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE if input_text is not None else subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                errors="replace",
                env=child_env,
            )
            self._procs.add(proc)

        try:
            try:
                stdout, stderr = proc.communicate(
                    input=input_text, timeout=timeout_seconds
                )
            except subprocess.TimeoutExpired:
                terminate_process_gracefully(
                    proc,
                    initial_signal=signal.SIGINT,
                    grace_seconds=0.3,
                )
                try:
                    stdout, stderr = proc.communicate(timeout=0.5)
                except subprocess.TimeoutExpired:
                    stdout, stderr = "", ""
                raise subprocess.TimeoutExpired(
                    cmd=cmd,
                    timeout=timeout_seconds,
                    output=stdout,
                    stderr=stderr,
                )
            return subprocess.CompletedProcess(
                args=cmd,
                returncode=proc.returncode if proc.returncode is not None else 0,
                stdout=stdout,
                stderr=stderr,
            )
        finally:
            if proc.poll() is None:
                terminate_process_gracefully(
                    proc,
                    initial_signal=signal.SIGINT,
                    grace_seconds=0.3,
                )
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError:
                        pass
            with self._lock:
                self._procs.discard(proc)

    def terminate_all(self, grace_seconds: float = 0.5) -> None:
        """Gracefully terminates and reaps all tracked in-flight subprocesses."""
        with self._lock:
            procs = list(self._procs)
        if not procs:
            return

        if len(procs) == 1:
            terminate_process_gracefully(
                procs[0],
                initial_signal=signal.SIGINT,
                grace_seconds=grace_seconds,
            )
        else:
            threads = [
                threading.Thread(
                    target=terminate_process_gracefully,
                    args=(proc, signal.SIGINT, grace_seconds),
                    daemon=True,
                )
                for proc in procs
            ]
            for thread in threads:
                thread.start()
            join_timeout = max(0.0, float(grace_seconds)) + 2.0
            for thread in threads:
                thread.join(timeout=join_timeout)

        with self._lock:
            for proc in procs:
                if proc.poll() is not None:
                    self._procs.discard(proc)


def _format_permissions(permissions: Union[str, Sequence[str]]) -> str:
    if isinstance(permissions, str):
        tokens = [tok.strip().lower() for tok in permissions.split(",") if tok.strip()]
    else:
        tokens = [str(tok).strip().lower() for tok in permissions if str(tok).strip()]
    return ",".join(tokens) if tokens else "view"


class CliCommandBuilder:
    """Builds exact ``quickmote-cli`` CLI argument vectors for all desktop app actions."""

    def __init__(
        self,
        binary: Union[str, Path],
        config_dir: Optional[Union[str, Path]] = None,
        viewer_bin: Optional[Union[str, Path]] = None,
    ) -> None:
        self.binary = str(binary)
        self.config_dir = str(config_dir) if config_dir is not None else None
        self.viewer_bin = str(viewer_bin) if viewer_bin is not None else str(resolve_viewer_script())

    def _append_config_dir(self, args: list[str]) -> list[str]:
        if self.config_dir:
            args.extend(["--config-dir", self.config_dir])
        return args

    def devices_list_cmd(
        self, search: Optional[str] = None, favorites_only: bool = False
    ) -> list[str]:
        cmd = [self.binary, "devices"]
        if search:
            cmd.extend(["--search", search])
        if favorites_only:
            cmd.append("--favorites")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def devices_add_cmd(
        self,
        name: str,
        addr: str,
        fingerprint: str,
        permissions: Union[str, Sequence[str]],
        favorite: bool = False,
    ) -> list[str]:
        cmd = [
            self.binary,
            "devices",
            "--add",
            name,
            "--addr",
            addr,
            "--fingerprint",
            fingerprint,
            "--permissions",
            _format_permissions(permissions),
        ]
        if favorite:
            cmd.append("--favorite")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def devices_set_permissions_cmd(
        self, device_id: str, permissions: Union[str, Sequence[str]]
    ) -> list[str]:
        cmd = [
            self.binary,
            "devices",
            "--set-permissions",
            device_id,
            _format_permissions(permissions),
        ]
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def devices_set_favorite_cmd(self, device_id: str, favorite: bool) -> list[str]:
        cmd = [
            self.binary,
            "devices",
            "--favorite-set",
            device_id,
            "true" if favorite else "false",
        ]
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def devices_revoke_cmd(self, device_id: str) -> list[str]:
        cmd = [self.binary, "devices", "--revoke", device_id]
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def pair_generate_cmd(
        self,
        host_name: str,
        addr: str,
        ttl_secs: int = 300,
        portable: bool = False,
        require_approval: bool = False,
    ) -> list[str]:
        cmd = [
            self.binary,
            "pair",
            "--name",
            host_name,
            "--addr",
            addr,
            "--ttl-secs",
            str(ttl_secs),
        ]
        if require_approval:
            cmd.append("--require-approval")
        if portable:
            cmd.append("--portable")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def approve_invitation_cmd(self) -> list[str]:
        return self._append_config_dir([self.binary, "pair", "--approve-stdin"])

    def pair_accept_cmd(
        self,
        code: str,
        peer_name: str,
        peer_fingerprint: str,
        permissions: Union[str, Sequence[str]],
    ) -> list[str]:
        cmd = [
            self.binary,
            "pair",
            "--accept-code",
            code,
            "--peer-name",
            peer_name,
            "--peer-fingerprint",
            peer_fingerprint,
            "--permissions",
            _format_permissions(permissions),
        ]
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def pair_remote(
        self,
        remote_address: str,
        code: str,
        client_name: Optional[str] = None,
        peer_name: Optional[str] = None,
        expected_fingerprint: Optional[str] = None,
        favorite: bool = False,
        allow_loopback: bool = False,
    ) -> list[str]:
        normalized_addr = normalize_remote_address(remote_address)
        cmd = [
            self.binary,
            "pair",
            "--remote",
            normalized_addr,
            "--code",
            code.strip(),
        ]
        if client_name and client_name.strip():
            cmd.extend(["--name", client_name.strip()])
        if peer_name and peer_name.strip():
            cmd.extend(["--peer-name", peer_name.strip()])
        if expected_fingerprint and expected_fingerprint.strip():
            cmd.extend(["--fingerprint", expected_fingerprint.strip()])
        if favorite:
            cmd.append("--favorite")
        if allow_loopback or is_loopback_address(normalized_addr):
            cmd.append("--allow-loopback")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def status_cmd(self, portable: bool = False) -> list[str]:
        cmd = [self.binary, "status"]
        if portable:
            cmd.append("--portable")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def diagnostics_cmd(self) -> list[str]:
        cmd = [self.binary, "diagnostics"]
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def host_cmd(
        self,
        bind_addr: str,
        cursor_mode: str = "local",
        fps: int = 60,
        allow_loopback: Optional[bool] = None,
        source: str = "wayland",
        unattended: bool = True,
        input_backend: str = "auto",
        encoder: str = "auto",
        width: Optional[int] = None,
        height: Optional[int] = None,
        bitrate_kbps: Optional[int] = None,
        quality_profile: str = "auto",
        resolution_scale: str = "auto",
    ) -> list[str]:
        cmd = [
            self.binary,
            "host",
            "--bind",
            bind_addr,
            "--require-trust",
            "--serve",
            "--source",
            source,
        ]
        if unattended:
            cmd.append("--unattended")
        cmd.extend(
            [
                "--input",
                input_backend,
                "--encoder",
                encoder,
                "--cursor",
                cursor_mode,
                "--fps",
                str(fps),
            ]
        )
        if width is not None and height is not None and width > 0 and height > 0:
            cmd.extend(["--width", str(width), "--height", str(height)])
        if bitrate_kbps is not None and bitrate_kbps > 0:
            cmd.extend(["--bitrate-kbps", str(bitrate_kbps)])
        if quality_profile in VALID_QUALITY_PROFILES and quality_profile != "auto":
            cmd.extend(["--quality-profile", quality_profile])
        if resolution_scale in VALID_RESOLUTION_SCALES and resolution_scale != "auto":
            cmd.extend(["--resolution-scale", resolution_scale])
        need_loopback = (
            allow_loopback if allow_loopback is not None else is_loopback_address(bind_addr)
        )
        if need_loopback or is_loopback_address(bind_addr):
            cmd.append("--allow-loopback")
        self._append_config_dir(cmd)
        return cmd

    def connect_cmd(
        self,
        target: str,
        lang: str = "en",
        input_mode: str = "auto-translate",
        reconnect_window_secs: int = 120,
        portable: bool = False,
        remember_pairing: bool = False,
        allow_loopback: bool = False,
        fingerprint: Optional[str] = None,
        pair_on_connect: bool = False,
        preferred_width: Optional[int] = None,
        preferred_height: Optional[int] = None,
    ) -> list[str]:
        cmd = [
            self.binary,
            "connect",
            target,
            "--render",
            "linux-window",
            "--viewer-bin",
            self.viewer_bin,
            "--lang",
            lang,
            "--input-mode",
            input_mode,
            "--reconnect-window-secs",
            str(reconnect_window_secs),
        ]
        if fingerprint:
            cmd.extend(["--fingerprint", fingerprint])
        if portable:
            cmd.append("--portable")
        if pair_on_connect:
            cmd.append("--pair-code-stdin")
        if remember_pairing:
            cmd.append("--remember-pairing")
        if allow_loopback:
            cmd.append("--allow-loopback")
        if (
            preferred_width is not None
            and preferred_height is not None
            and not isinstance(preferred_width, bool)
            and not isinstance(preferred_height, bool)
            and preferred_width > 0
            and preferred_height > 0
        ):
            cmd.extend(
                [
                    "--preferred-width",
                    str(int(preferred_width)),
                    "--preferred-height",
                    str(int(preferred_height)),
                ]
            )
        self._append_config_dir(cmd)
        return cmd

    def disconnect_cmd(self, target: Optional[str] = None) -> list[str]:
        cmd = [self.binary, "disconnect"]
        if target:
            cmd.append(target)
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def apps_catalog_cmd(
        self,
        target: Optional[str] = None,
        search: Optional[str] = None,
        include_running: bool = True,
        allow_loopback: bool = False,
    ) -> list[str]:
        cmd = [self.binary, "apps", "catalog"]
        if target:
            cmd.append(target)
        if search:
            cmd.extend(["--search", search])
        if not include_running:
            cmd.append("--no-running")
        if allow_loopback:
            cmd.append("--allow-loopback")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def apps_launch_cmd(
        self,
        target: str,
        app_id: str,
        lang: str = "en",
        input_mode: str = "auto-translate",
        project_id: Optional[str] = None,
        allow_loopback: bool = False,
        portable: bool = False,
    ) -> list[str]:
        cmd = [
            self.binary,
            "apps",
            "launch",
            target,
            "--app",
            app_id,
            "--render",
            "linux-window",
            "--viewer-bin",
            self.viewer_bin,
            "--lang",
            lang,
            "--input-mode",
            input_mode,
        ]
        if project_id:
            cmd.extend(["--project", project_id])
        if portable:
            cmd.append("--portable")
        if allow_loopback:
            cmd.append("--allow-loopback")
        self._append_config_dir(cmd)
        return cmd

    def apps_windows_cmd(
        self,
        target: Optional[str] = None,
        allow_loopback: bool = False,
    ) -> list[str]:
        cmd = [self.binary, "apps", "windows"]
        if target:
            cmd.append(target)
        if allow_loopback:
            cmd.append("--allow-loopback")
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd

    def access_set_preset_cmd(
        self,
        device_id: str,
        preset_id: str,
        allowed_app_ids: Sequence[str] = (),
    ) -> list[str]:
        token = preset_id.strip().lower().replace("_", "-")
        cmd = [self.binary, "access", "set-preset", "--device", device_id, "--preset", token]
        for app_id in allowed_app_ids:
            cleaned = app_id.strip()
            if cleaned:
                cmd.extend(["--app", cleaned])
        self._append_config_dir(cmd)
        cmd.append("--json")
        return cmd


# ---------------------------------------------------------------------------
# App CLI options parser
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class AppCliConfig:
    """Parsed command-line options for ``quickmote_linux_app.py``."""

    lang: str = "en"
    self_test: bool = False
    config_dir: Optional[str] = None
    portable: bool = False
    share_at_login: bool = False


def parse_app_cli_args(argv: Optional[Sequence[str]] = None) -> AppCliConfig:
    """Parses command-line flags for the native Linux desktop application."""
    parser = argparse.ArgumentParser(
        prog="quickmote_linux_app.py",
        description="Quickmote native Linux GTK4 desktop application.",
    )
    parser.add_argument(
        "--lang",
        choices=VALID_LANGUAGES,
        default="en",
        help="UI language ('en' or 'pl', default: en)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run offline zero-GTK core self-tests and exit",
    )
    parser.add_argument(
        "--config-dir",
        default=None,
        help="Override Quickmote configuration directory",
    )
    parser.add_argument(
        "--portable",
        action="store_true",
        help="Run in portable mode (write zero files to disk)",
    )
    parser.add_argument("--share-at-login", action="store_true", help="Resume opted-in sharing after sign-in")
    parsed = parser.parse_args(argv)
    return AppCliConfig(
        lang=parsed.lang,
        self_test=bool(parsed.self_test),
        config_dir=parsed.config_dir,
        portable=bool(parsed.portable),
        share_at_login=parsed.share_at_login,
    )


# ---------------------------------------------------------------------------
# Offline zero-GTK self-test runner
# ---------------------------------------------------------------------------


def run_self_test() -> str:
    """Runs offline verification of parsers, QR URI, host events, l10n, and CLI builders."""
    sample_addr = f"{100}.{64}.20.30:4433"
    sample_fp = "ab" * 32
    sample_fp_colon = ":".join(["AB"] * 32)

    # 1. Devices JSON & split/filter
    devices = parse_devices_json(
        json.dumps(
            {
                "schema_version": 1,
                "command": "devices",
                "action": "list",
                "count": 2,
                "devices": [
                    {
                        "device_id": "qm-mac",
                        "name": "Mac Studio",
                        "address": sample_addr,
                        "paired": True,
                        "favorite": True,
                        "online": True,
                        "connection_type": "direct",
                        "permissions": "view,control,clipboard",
                        "can_connect": True,
                        "can_wake": False,
                    },
                    {
                        "device_id": "qm-box",
                        "name": "Linux Node",
                        "address": None,
                        "paired": False,
                        "favorite": False,
                        "online": False,
                        "connection_type": "offline",
                        "permissions": None,
                        "can_connect": False,
                        "can_wake": False,
                    },
                ],
            }
        )
    )
    favs, others = split_and_filter_devices(devices, "")
    assert len(favs) == 1 and len(others) == 1
    assert favs[0].has_permission("control")

    # 2. Status JSON
    status = parse_status_json(
        json.dumps(
            {
                "schema_version": 1,
                "command": "status",
                "device_id": "qm-self",
                "fingerprint": sample_fp_colon,
                "storage_mode": "persistent",
                "paired_devices_active": 1,
                "active_sessions": 0,
                "tailscale": {
                    "available": True,
                    "status": "available",
                    "peer_count": 2,
                    "online_peers": 1,
                    "direct_peers": 1,
                    "relayed_peers": 0,
                },
            }
        )
    )
    assert status.device_id == "qm-self" and status.tailscale.online_peers == 1

    # 3. Pair challenge & accept JSON
    qr_uri = (
        f"quickmote://pair?host=qm-host&fp={sample_fp}&code=ABCD-EFGH"
        f"&addr={sample_addr.replace(':', '%3A')}&name=Ubuntu%20Host"
    )
    challenge = parse_pair_challenge_json(
        json.dumps(
            {
                "schema_version": 1,
                "command": "pair",
                "action": "generate",
                "portable": False,
                "host_device_id": "qm-host",
                "host_name": "Ubuntu Host",
                "host_fingerprint": sample_fp_colon,
                "code": "ABCD-EFGH",
                "qr_uri": qr_uri,
                "ttl_secs": 300,
                "expires_at_secs": 2000,
            }
        )
    )
    assert challenge.remaining_secs(1900) == 100

    accepted = parse_pair_accept_json(
        json.dumps(
            {
                "schema_version": 1,
                "command": "pair",
                "action": "accept",
                "paired": True,
                "confirmation_code": "123456",
                "peer_device_id": "qm-peer",
                "peer_name": "Mac Client",
                "peer_fingerprint": sample_fp_colon,
                "permissions": "view,control,clipboard",
            }
        )
    )
    assert accepted.paired and accepted.confirmation_code == "123456"

    # 4. Diagnostics JSON
    diag = parse_diagnostics_json(
        json.dumps(
            {
                "schema_version": 1,
                "command": "diagnostics",
                "platform": "linux-x86_64",
                "encoder_capabilities": ["h264_vaapi", "libx264"],
                "decoder_capabilities": ["software"],
                "tailscale": {
                    "available": True,
                    "status": "available",
                    "peer_count": 1,
                    "online_peers": 1,
                    "direct_peers": 1,
                    "relayed_peers": 0,
                },
                "process_rss_mb": 18.2,
                "binary_size_mb": 11.4,
                "paired_devices_active": 1,
            }
        )
    )
    assert diag.platform == "linux-x86_64" and diag.binary_size_mb > 0.0

    # 5. QR pairing URI round-trip
    qr = parse_qr_pairing_uri(qr_uri)
    assert qr.host_device_id == "qm-host"
    assert qr.host_addr == sample_addr
    assert qr.host_name == "Ubuntu Host"
    assert qr.code == "ABCD-EFGH"

    # 6. Host event line parser
    ev_ready = parse_host_event_line(
        f"QUICKMOTE_HOST_EVENT ready port=4433 fingerprint={sample_fp_colon}"
    )
    assert ev_ready is not None and ev_ready.kind == "ready" and ev_ready.port == 4433
    ev_rej = parse_host_event_line("QUICKMOTE_HOST_EVENT rejected reason=access denied")
    assert ev_rej is not None and ev_rej.reason == "access denied"
    ev_paired = parse_host_event_line("QUICKMOTE_HOST_EVENT paired peer=MacBook Pro")
    assert ev_paired is not None and ev_paired.kind == "paired" and ev_paired.detail == "MacBook Pro"
    assert parse_host_event_line("noise line") is None

    # 7. Settings model & portable no-write check
    settings = AppSettings.from_dict({"lang": "pl", "host_port": 4455, "portable": True})
    assert settings.lang == "pl" and settings.host_port == 4455
    assert save_settings(settings, portable=True) is None

    # 8. Localization EN/PL completeness
    en = AppLocalization.for_language("en")
    pl = AppLocalization.for_language("pl")
    assert set(en.strings.keys()) == set(pl.strings.keys())
    assert all(en.strings[k].strip() and pl.strings[k].strip() for k in en.strings)

    # 9. CLI command builder
    builder = CliCommandBuilder("quickmote-cli", viewer_bin="quickmote_linux_viewer.py")
    assert "--json" in builder.devices_list_cmd()
    assert "--allow-loopback" in builder.host_cmd("127.0.0.1:4433")
    assert "--allow-loopback" not in builder.host_cmd(sample_addr)
    assert "--render" in builder.connect_cmd("Mac Studio", lang="pl")
    assert "--json" in builder.disconnect_cmd("Mac Studio")
    pair_remote_loop = builder.pair_remote("127.0.0.1", "ABCD-EFGH")
    assert "127.0.0.1:4433" in pair_remote_loop and "--allow-loopback" in pair_remote_loop
    pair_remote_ts = builder.pair_remote(sample_addr.split(":", 1)[0], "ABCD-EFGH")
    assert sample_addr in pair_remote_ts and "--allow-loopback" not in pair_remote_ts
    assert builder.apps_catalog_cmd("Mac Studio")[:3] == ["quickmote-cli", "apps", "catalog"]
    assert builder.apps_launch_cmd("Mac Studio", "com.apple.Terminal")[:3] == ["quickmote-cli", "apps", "launch"]
    assert builder.apps_windows_cmd("Mac Studio")[:3] == ["quickmote-cli", "apps", "windows"]

    # 10. Seamless Apps catalog, presets, capabilities, and sanitized .desktop generator
    sample_catalog = [
        CatalogAppEntry("org.gnome.Terminal", "Terminal", "qm-linux", "Linux", "linux", pinned=True),
        CatalogAppEntry("dev.quickmote.DesktopApp", "Quickmote", "qm-linux", "Linux", "linux", pinned=True),
    ]
    assert [e.app_id for e in filter_catalog_entries(sample_catalog)] == ["org.gnome.Terminal"]
    assert len(list_permission_presets()) == 6
    assert derive_missing_grants("view_only", "view") == ("desktop",)
    cap = build_host_capability_summary("qm-linux", "Linux", "linux", desktop_environment="gnome-wayland")
    assert cap.localized_notices("en") and cap.localized_notices("pl")
    desktop_entry = DesktopLauncherEntry("org.gnome.Terminal", "Terminal", "qm-linux", "Linux")
    assert "StartupWMClass=quickmote-app-" in desktop_entry.render_desktop_file()
    ws_target = WorkspaceTarget("qm-linux", "org.gnome.Terminal", "Terminal", "Linux", "linux")
    ws = SavedWorkspace("ws-1", "Dev", (ws_target,))
    ws_list = upsert_workspace((), ws)
    assert len(ws_list) == 1 and ws_list[0].contains_app("qm-linux", "org.gnome.Terminal")
    ws_list = toggle_app_in_workspace(ws_list, "ws-1", ws_target)
    assert len(ws_list[0].targets) == 0
    assert delete_workspace(ws_list, "ws-1") == ()
    badge = app_badge_label_and_icon("Firefox", "org.mozilla.firefox")
    assert badge.icon_name == "web-browser-symbolic"

    # 11. Process supervision helpers
    child_env = build_child_env(base_env={"PATH": "/usr/bin"}, extra={"FOO": "bar"}, parent_pid=4242)
    assert child_env["QUICKMOTE_PARENT_PID"] == "4242" and child_env["FOO"] == "bar"
    terminate_process_gracefully(None)
    tracker = ManagedProcessTracker()
    assert tracker.active_count == 0
    tracker.terminate_all()

    return (
        "SELF_TEST_OK: 11/11 checks passed "
        "(devices, status, pair, diagnostics, qr-uri, host-events, settings, en/pl l10n, cli-builder, seamless-apps, process-supervision)"
    )
