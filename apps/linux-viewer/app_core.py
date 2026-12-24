"""Pure Python 3 standard-library core for Quickmote's native Linux GTK4 desktop app.

Provides JSON parsers for the ``quickmote-cli`` MVP CLI surface, ``quickmote://pair``
QR URI parsing, ``QUICKMOTE_HOST_EVENT`` stderr parsing, ``0600`` GUI settings
persistence (disabled in portable mode), complete English/Polish localization,
binary discovery, CLI command construction, and an offline self-test suite with
zero GTK/PyGObject imports.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import ipaddress
import json
import locale
import os
from pathlib import Path
import re
import shutil
import urllib.request
import socket
import subprocess
import tempfile
import time
from typing import Any, Callable, Mapping, NamedTuple, Optional, Sequence, Union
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

    return (
        "SELF_TEST_OK: 9/9 checks passed "
        "(devices, status, pair, diagnostics, qr-uri, host-events, settings, en/pl l10n, cli-builder)"
    )
