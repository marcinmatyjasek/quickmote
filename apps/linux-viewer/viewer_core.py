"""Pure Python 3 standard-library core for Quickmote's native Linux GTK4 viewer.

Implements binary stdin video/telemetry framing (``QM2F``/``QM2M``/``QM2E``),
stdout remote input framing (``QM3P``/``QM3I``), coordinate/keycode/modifier
conversions, EN/PL localization, local shortcuts, CLI argument parsing, and an
offline self-test suite with zero GTK dependency.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import io
import json
import math
import struct
import threading
from typing import Any, BinaryIO, Mapping, Optional, Sequence, Union


# ---------------------------------------------------------------------------
# Stdin video & telemetry pipe protocol constants (matches quickmote-m2 sink.rs)
# ---------------------------------------------------------------------------

PIPE_HEADER_BYTES = 8
PIPE_MAGIC_FRAME = b"QM2F"
PIPE_MAGIC_TELEMETRY = b"QM2M"
PIPE_MAGIC_END_OF_STREAM = b"QM2E"

PIPE_FRAME_SUBHEADER_BYTES = 24
PIPE_MAX_FRAME_PAYLOAD_BYTES = 64 * 1024 * 1024  # 67_108_864 (64 MiB)
PIPE_MAX_JSON_PAYLOAD_BYTES = 1 * 1024 * 1024  # 1_048_576 (1 MiB)


class PipeProtocolError(ValueError):
    """Raised when an incoming QM2F/QM2M/QM2E pipe packet is malformed."""


@dataclass(frozen=True)
class VideoFrame:
    """Decoded BGRA8 video frame received over ``QM2F``."""

    sequence: int
    width: int
    height: int
    capture_to_decode_us: int
    bgra: bytes

    @property
    def kind(self) -> str:
        return "frame"


@dataclass(frozen=True)
class TelemetrySnapshot:
    """Live telemetry snapshot received over ``QM2M`` UTF-8 JSON."""

    width: int
    height: int
    fps: float
    codec: str
    decoder_backend: str
    hardware_accelerated: bool
    bitrate_kbps: float
    network_path: str
    rtt_ms: float
    dropped_frames: int
    capture_p50_ms: float
    encode_p50_ms: float
    decode_p50_ms: float
    render_p50_ms: float
    status_text: str
    input_enabled: Optional[bool] = None
    input_events_sent: Optional[int] = None
    click_to_display_p50_ms: Optional[float] = None
    encoder_backend: Optional[str] = None
    encoder_hardware_accelerated: Optional[bool] = None
    queue_wait_p50_ms: Optional[float] = None
    network_dropped_frames: Optional[int] = None
    dependency_dropped_frames: Optional[int] = None
    render_skipped_frames: Optional[int] = None
    keyframe_requests: Optional[int] = None
    quality_mode: Optional[str] = None
    content_mode: Optional[str] = None
    passthrough_handoff: Optional[bool] = None
    frame_interval_p95_ms: Optional[float] = None
    frame_interval_p99_ms: Optional[float] = None
    stutter_count_100ms: Optional[int] = None
    source_pause_count_100ms: Optional[int] = None
    nack_requests_sent: Optional[int] = None
    nack_recovered_frames: Optional[int] = None
    fec_recovered_frames: Optional[int] = None

    @property
    def kind(self) -> str:
        return "telemetry"

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> TelemetrySnapshot:
        """Validates and builds a ``TelemetrySnapshot`` from decoded JSON."""
        if not isinstance(data, dict):
            raise PipeProtocolError("QM2M telemetry payload must be a JSON object")

        def req_int(key: str) -> int:
            val = data.get(key)
            if isinstance(val, bool) or not isinstance(val, int) or val < 0:
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a non-negative integer"
                )
            return val

        def req_float(key: str) -> float:
            val = data.get(key)
            if isinstance(val, bool) or not isinstance(val, (int, float)):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a number"
                )
            return float(val)

        def req_str(key: str) -> str:
            val = data.get(key)
            if not isinstance(val, str):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a string"
                )
            return val

        def req_bool(key: str) -> bool:
            val = data.get(key)
            if not isinstance(val, bool):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a boolean"
                )
            return val

        def opt_bool(key: str) -> Optional[bool]:
            val = data.get(key)
            if val is None:
                return None
            if not isinstance(val, bool):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a boolean when present"
                )
            return val

        def opt_int(key: str) -> Optional[int]:
            val = data.get(key)
            if val is None:
                return None
            if isinstance(val, bool) or not isinstance(val, int) or val < 0:
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a non-negative integer"
                )
            return val

        def opt_float(key: str) -> Optional[float]:
            val = data.get(key)
            if val is None:
                return None
            if isinstance(val, bool) or not isinstance(val, (int, float)):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a number"
                )
            return float(val)

        def opt_str(key: str) -> Optional[str]:
            val = data.get(key)
            if val is None:
                return None
            if not isinstance(val, str):
                raise PipeProtocolError(
                    f"QM2M telemetry field '{key}' must be a string when present"
                )
            return val

        return cls(
            width=req_int("width"),
            height=req_int("height"),
            fps=req_float("fps"),
            codec=req_str("codec"),
            decoder_backend=req_str("decoder_backend"),
            hardware_accelerated=req_bool("hardware_accelerated"),
            bitrate_kbps=req_float("bitrate_kbps"),
            network_path=req_str("network_path"),
            rtt_ms=req_float("rtt_ms"),
            dropped_frames=req_int("dropped_frames"),
            capture_p50_ms=req_float("capture_p50_ms"),
            encode_p50_ms=req_float("encode_p50_ms"),
            decode_p50_ms=req_float("decode_p50_ms"),
            render_p50_ms=req_float("render_p50_ms"),
            status_text=req_str("status_text"),
            input_enabled=opt_bool("input_enabled"),
            input_events_sent=opt_int("input_events_sent"),
            click_to_display_p50_ms=opt_float("click_to_display_p50_ms"),
            encoder_backend=opt_str("encoder_backend"),
            encoder_hardware_accelerated=opt_bool("encoder_hardware_accelerated"),
            queue_wait_p50_ms=opt_float("queue_wait_p50_ms"),
            network_dropped_frames=opt_int("network_dropped_frames"),
            dependency_dropped_frames=opt_int("dependency_dropped_frames"),
            render_skipped_frames=opt_int("render_skipped_frames"),
            keyframe_requests=opt_int("keyframe_requests"),
            quality_mode=opt_str("quality_mode"),
            content_mode=opt_str("content_mode"),
            passthrough_handoff=opt_bool("passthrough_handoff"),
            frame_interval_p95_ms=opt_float("frame_interval_p95_ms"),
            frame_interval_p99_ms=opt_float("frame_interval_p99_ms"),
            stutter_count_100ms=opt_int("stutter_count_100ms"),
            source_pause_count_100ms=opt_int("source_pause_count_100ms"),
            nack_requests_sent=opt_int("nack_requests_sent"),
            nack_recovered_frames=opt_int("nack_recovered_frames"),
            fec_recovered_frames=opt_int("fec_recovered_frames"),
        )


@dataclass(frozen=True)
class EndOfStream:
    """Zero-length end-of-stream marker received over ``QM2E``."""

    @property
    def kind(self) -> str:
        return "end_of_stream"


PipePacket = Union[VideoFrame, TelemetrySnapshot, EndOfStream]


def _validate_pipe_header(magic: bytes, payload_len: int) -> None:
    if magic == PIPE_MAGIC_FRAME:
        if payload_len < PIPE_FRAME_SUBHEADER_BYTES:
            raise PipeProtocolError(
                f"QM2F payload length ({payload_len}) is smaller than "
                f"{PIPE_FRAME_SUBHEADER_BYTES}-byte subheader"
            )
        if payload_len > PIPE_MAX_FRAME_PAYLOAD_BYTES:
            raise PipeProtocolError(
                f"QM2F payload length ({payload_len}) exceeds limit "
                f"({PIPE_MAX_FRAME_PAYLOAD_BYTES} bytes)"
            )
    elif magic == PIPE_MAGIC_TELEMETRY:
        if payload_len == 0:
            raise PipeProtocolError("QM2M telemetry payload must not be empty")
        if payload_len > PIPE_MAX_JSON_PAYLOAD_BYTES:
            raise PipeProtocolError(
                f"QM2M telemetry payload length ({payload_len}) exceeds limit "
                f"({PIPE_MAX_JSON_PAYLOAD_BYTES} bytes)"
            )
    elif magic == PIPE_MAGIC_END_OF_STREAM:
        if payload_len != 0:
            raise PipeProtocolError(
                f"QM2E end-of-stream payload length must be 0, got {payload_len}"
            )
    else:
        raise PipeProtocolError(f"Unknown pipe packet magic: {magic!r}")


def _decode_pipe_payload(magic: bytes, payload: bytes) -> PipePacket:
    if magic == PIPE_MAGIC_FRAME:
        if len(payload) < PIPE_FRAME_SUBHEADER_BYTES:
            raise PipeProtocolError("Truncated QM2F frame subheader")
        sequence, width, height, capture_to_decode_us = struct.unpack_from(
            "!QIIQ", payload, 0
        )
        if width == 0 or height == 0:
            raise PipeProtocolError(
                f"QM2F frame dimensions must be non-zero, got {width}x{height}"
            )
        expected_bgra = width * height * 4
        actual_bgra = len(payload) - PIPE_FRAME_SUBHEADER_BYTES
        if actual_bgra != expected_bgra:
            raise PipeProtocolError(
                f"QM2F BGRA8 byte length mismatch for {width}x{height}: "
                f"expected {expected_bgra}, got {actual_bgra}"
            )
        return VideoFrame(
            sequence=sequence,
            width=width,
            height=height,
            capture_to_decode_us=capture_to_decode_us,
            bgra=bytes(payload[PIPE_FRAME_SUBHEADER_BYTES:]),
        )

    if magic == PIPE_MAGIC_TELEMETRY:
        try:
            text = payload.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise PipeProtocolError(f"QM2M payload is not valid UTF-8: {exc}") from exc
        try:
            parsed = json.loads(text)
        except json.JSONDecodeError as exc:
            raise PipeProtocolError(f"QM2M payload is not valid JSON: {exc}") from exc
        return TelemetrySnapshot.from_dict(parsed)

    if magic == PIPE_MAGIC_END_OF_STREAM:
        return EndOfStream()

    raise PipeProtocolError(f"Unknown pipe packet magic: {magic!r}")


def _read_exact(stream: BinaryIO, count: int) -> bytes:
    """Reads exactly ``count`` bytes or returns empty bytes on clean EOF at start."""
    chunks: list[bytes] = []
    remaining = count
    while remaining > 0:
        chunk = stream.read(remaining)
        if not chunk:
            if not chunks:
                return b""
            received = count - remaining
            raise PipeProtocolError(
                f"Truncated pipe stream: expected {count} bytes, got {received}"
            )
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks) if len(chunks) > 1 else chunks[0]


class PipeProtocolDecoder:
    """Incremental and stream decoder for ``QM2F``/``QM2M``/``QM2E`` packets."""

    def __init__(self) -> None:
        self._buffer = bytearray()
        self._pending_magic: Optional[bytes] = None
        self._pending_len: Optional[int] = None

    def has_pending_bytes(self) -> bool:
        """Returns True if partial header or payload bytes are buffered."""
        return bool(self._buffer) or self._pending_magic is not None

    def push(self, chunk: bytes) -> list[PipePacket]:
        """Appends ``chunk`` and decodes all complete packets available."""
        if chunk:
            self._buffer.extend(chunk)

        packets: list[PipePacket] = []
        while True:
            if self._pending_magic is None:
                if len(self._buffer) < PIPE_HEADER_BYTES:
                    break
                header = bytes(self._buffer[:PIPE_HEADER_BYTES])
                del self._buffer[:PIPE_HEADER_BYTES]
                magic = header[:4]
                (payload_len,) = struct.unpack("!I", header[4:8])
                _validate_pipe_header(magic, payload_len)
                self._pending_magic = magic
                self._pending_len = payload_len

            assert self._pending_len is not None
            if len(self._buffer) < self._pending_len:
                break

            payload = bytes(self._buffer[: self._pending_len])
            del self._buffer[: self._pending_len]
            magic = self._pending_magic
            self._pending_magic = None
            self._pending_len = None
            packets.append(_decode_pipe_payload(magic, payload))

        return packets

    @staticmethod
    def read_next_packet(stream: BinaryIO) -> Optional[PipePacket]:
        """Reads and decodes the next packet from ``stream``, or ``None`` on clean EOF."""
        header = _read_exact(stream, PIPE_HEADER_BYTES)
        if not header:
            return None
        magic = header[:4]
        (payload_len,) = struct.unpack("!I", header[4:8])
        _validate_pipe_header(magic, payload_len)

        if payload_len == 0:
            payload = b""
        else:
            payload = _read_exact(stream, payload_len)
            if len(payload) != payload_len:
                raise PipeProtocolError(
                    f"Truncated payload for {magic!r}: expected {payload_len} bytes, "
                    f"got {len(payload)}"
                )

        return _decode_pipe_payload(magic, payload)


# ---------------------------------------------------------------------------
# Stdout remote input pipe protocol constants (matches quickmote-m2 input_pipe.rs)
# ---------------------------------------------------------------------------

PIPE_INPUT_HEADER_BYTES = 8
PIPE_MAGIC_INPUT_POINTER = b"QM3P"
PIPE_MAGIC_INPUT_EVENT = b"QM3I"
PIPE_MAGIC_INPUT_TOUCHPAD = b"QM3T"
PIPE_INPUT_POINTER_PAYLOAD_BYTES = 12
MAX_TOUCHPAD_CONTACTS = 5
PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES = 65_536

MODIFIER_SHIFT = 0x01
MODIFIER_CTRL = 0x02
MODIFIER_ALT = 0x04
MODIFIER_SUPER = 0x08
MODIFIER_ALT_GR = 0x10
MODIFIER_CAPS_LOCK = 0x20

VALID_MOUSE_BUTTONS = frozenset(("left", "right", "middle", "back", "forward"))
VALID_BUTTON_STATES = frozenset(("pressed", "released"))
VALID_KEY_STATES = frozenset(("pressed", "released", "repeat"))

_U8_MAX = 0xFF
_U16_MAX = 0xFFFF
_I32_MIN = -(1 << 31)
_I32_MAX = (1 << 31) - 1
_U64_MAX = (1 << 64) - 1


class InputPipeError(ValueError):
    """Raised when an outgoing QM3P/QM3I input event fails validation."""


def _validate_int_range(value: int, name: str, lo: int, hi: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise InputPipeError(f"Field '{name}' must be an integer")
    if value < lo or value > hi:
        raise InputPipeError(
            f"Field '{name}' ({value}) is outside allowed range {lo}..={hi}"
        )
    return value


def _frame_qm3i_json(payload_obj: dict[str, Any]) -> bytes:
    raw = json.dumps(
        payload_obj, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    if not raw:
        raise InputPipeError("QM3I JSON payload must not be empty")
    if len(raw) > PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES:
        raise InputPipeError(
            f"QM3I JSON payload ({len(raw)} bytes) exceeds limit "
            f"({PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES} bytes)"
        )
    return PIPE_MAGIC_INPUT_EVENT + struct.pack("!I", len(raw)) + raw


class InputPipeEncoder:
    """Encodes stdout ``QM3P`` and ``QM3I`` packets matching ``quickmote-m2``."""

    @staticmethod
    def encode_pointer(x_norm: int, y_norm: int, client_ts_us: int) -> bytes:
        """Encodes a 20-byte big-endian ``QM3P`` absolute pointer packet."""
        x = _validate_int_range(x_norm, "x_norm", 0, _U16_MAX)
        y = _validate_int_range(y_norm, "y_norm", 0, _U16_MAX)
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return (
            PIPE_MAGIC_INPUT_POINTER
            + struct.pack("!IHHQ", PIPE_INPUT_POINTER_PAYLOAD_BYTES, x, y, ts)
        )

    @staticmethod
    def encode_mouse_button(
        button: str,
        state: str,
        x_norm: int,
        y_norm: int,
        client_ts_us: int,
    ) -> bytes:
        """Encodes a ``QM3I`` ``mouse_button`` discrete event packet."""
        if button not in VALID_MOUSE_BUTTONS:
            raise InputPipeError(f"Unsupported mouse button: {button!r}")
        if state not in VALID_BUTTON_STATES:
            raise InputPipeError(f"Unsupported mouse button state: {state!r}")
        x = _validate_int_range(x_norm, "x_norm", 0, _U16_MAX)
        y = _validate_int_range(y_norm, "y_norm", 0, _U16_MAX)
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "mouse_button",
                "button": button,
                "state": state,
                "x_norm": x,
                "y_norm": y,
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_mouse_scroll(dx_120: int, dy_120: int, client_ts_us: int) -> bytes:
        """Encodes a ``QM3I`` ``mouse_scroll`` high-resolution scroll packet."""
        dx = _validate_int_range(dx_120, "dx_120", _I32_MIN, _I32_MAX)
        dy = _validate_int_range(dy_120, "dy_120", _I32_MIN, _I32_MAX)
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "mouse_scroll",
                "dx_120": dx,
                "dy_120": dy,
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_linux_key(
        evdev_code: int,
        state: str,
        modifiers: int,
        characters: Optional[str],
        client_ts_us: int,
    ) -> bytes:
        """Encodes a ``QM3I`` ``linux_key`` discrete keyboard event packet."""
        code = _validate_int_range(evdev_code, "evdev_code", 0, _U16_MAX)
        if state not in VALID_KEY_STATES:
            raise InputPipeError(f"Unsupported key state: {state!r}")
        mods = _validate_int_range(modifiers, "modifiers", 0, _U8_MAX)
        if characters is not None and not isinstance(characters, str):
            raise InputPipeError("Field 'characters' must be a string or None")
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "linux_key",
                "evdev_code": code,
                "state": state,
                "modifiers": mods,
                "characters": characters,
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_unicode_text(text: str, client_ts_us: int) -> bytes:
        """Encodes a ``QM3I`` ``unicode_text`` event preserving UTF-8 diacritics."""
        if not isinstance(text, str) or not text:
            raise InputPipeError("Field 'text' must be a non-empty string")
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "unicode_text",
                "text": text,
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_release_all(client_ts_us: int) -> bytes:
        """Encodes a ``QM3I`` ``release_all`` focus-loss safety release packet."""
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "release_all",
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_touchpad_frame(
        contacts: Sequence[tuple[int, int, int]],
        client_ts_us: int,
    ) -> bytes:
        """Encodes a binary ``QM3T`` multitouch touchpad snapshot matching ``quickmote-m2``."""
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        if len(contacts) > MAX_TOUCHPAD_CONTACTS:
            raise InputPipeError(
                f"QM3T contact count ({len(contacts)}) exceeds limit ({MAX_TOUCHPAD_CONTACTS})"
            )
        seen_slots: set[int] = set()
        body = bytearray(struct.pack("!QB", ts, len(contacts)))
        for slot, x_norm, y_norm in contacts:
            s = _validate_int_range(slot, "slot", 0, MAX_TOUCHPAD_CONTACTS - 1)
            if s in seen_slots:
                raise InputPipeError(f"QM3T touchpad frame contains duplicate slot {s}")
            seen_slots.add(s)
            x = _validate_int_range(x_norm, "x_norm", 0, _U16_MAX)
            y = _validate_int_range(y_norm, "y_norm", 0, _U16_MAX)
            body.extend(struct.pack("!BHH", s, x, y))
        return PIPE_MAGIC_INPUT_TOUCHPAD + struct.pack("!I", len(body)) + bytes(body)


# ---------------------------------------------------------------------------
# GTK4 touchpad gesture -> QM3T synthetic contact synthesizer
# ---------------------------------------------------------------------------

_PINCH_BASE_SPREAD = 0.30
_SWIPE_NORM_DIVISOR = 400.0


def _norm_u16(value: float) -> int:
    clamped = max(0.0, min(1.0, value))
    return max(0, min(_U16_MAX, int(round(clamped * _U16_MAX))))


class TouchpadGestureSynthesizer:
    """Converts GTK4 ``Gdk.TouchpadEvent`` pinch/swipe updates into ``QM3T`` contacts."""

    def __init__(self) -> None:
        self._swipe_fingers = 0
        self._swipe_cum_dx = 0.0
        self._swipe_cum_dy = 0.0
        self._pinch_active = False

    def reset(self) -> None:
        """Resets any active gesture tracking state."""
        self._swipe_fingers = 0
        self._swipe_cum_dx = 0.0
        self._swipe_cum_dy = 0.0
        self._pinch_active = False

    def on_pinch(self, phase: str, scale: float) -> Optional[list[tuple[int, int, int]]]:
        """Handles a touchpad pinch gesture event and returns ``QM3T`` contacts or ``None``."""
        if phase == "begin":
            self._pinch_active = True
            return self._pinch_contacts(_PINCH_BASE_SPREAD)
        if phase == "update":
            if not self._pinch_active:
                self._pinch_active = True
            safe_scale = scale if math.isfinite(scale) and scale > 0.0 else 1.0
            spread = max(0.04, min(0.90, _PINCH_BASE_SPREAD * safe_scale))
            return self._pinch_contacts(spread)
        if phase in ("end", "cancel"):
            was_active = self._pinch_active
            self._pinch_active = False
            return [] if was_active else None
        return None

    def on_swipe(
        self, phase: str, n_fingers: int, dx: float, dy: float
    ) -> Optional[list[tuple[int, int, int]]]:
        """Handles a 3/4-finger touchpad swipe event and returns ``QM3T`` contacts or ``None``."""
        if phase in ("end", "cancel"):
            was_active = self._swipe_fingers > 0
            self._swipe_fingers = 0
            self._swipe_cum_dx = 0.0
            self._swipe_cum_dy = 0.0
            return [] if was_active else None

        clamped_fingers = max(0, min(MAX_TOUCHPAD_CONTACTS, int(n_fingers)))
        if clamped_fingers < 3:
            return None

        if phase == "begin":
            self._swipe_fingers = clamped_fingers
            self._swipe_cum_dx = 0.0
            self._swipe_cum_dy = 0.0
            return self._cluster_contacts(clamped_fingers, 0.5, 0.5)

        if phase == "update":
            if self._swipe_fingers != clamped_fingers:
                self._swipe_fingers = clamped_fingers
                self._swipe_cum_dx = 0.0
                self._swipe_cum_dy = 0.0
            if math.isfinite(dx):
                self._swipe_cum_dx += dx
            if math.isfinite(dy):
                self._swipe_cum_dy += dy
            cx = max(0.10, min(0.90, 0.5 + self._swipe_cum_dx / _SWIPE_NORM_DIVISOR))
            cy = max(0.10, min(0.90, 0.5 + self._swipe_cum_dy / _SWIPE_NORM_DIVISOR))
            return self._cluster_contacts(clamped_fingers, cx, cy)

        return None

    @staticmethod
    def _pinch_contacts(spread: float) -> list[tuple[int, int, int]]:
        half = spread * 0.5
        mid_y = _norm_u16(0.5)
        return [
            (0, _norm_u16(0.5 - half), mid_y),
            (1, _norm_u16(0.5 + half), mid_y),
        ]

    @staticmethod
    def _cluster_contacts(
        n_fingers: int, cx: float, cy: float
    ) -> list[tuple[int, int, int]]:
        spacing = 0.04
        start_x = cx - spacing * (n_fingers - 1) * 0.5
        y_norm = _norm_u16(cy)
        return [
            (slot, _norm_u16(start_x + spacing * slot), y_norm)
            for slot in range(n_fingers)
        ]


# ---------------------------------------------------------------------------
# Coordinate, XKB/evdev, modifier, mouse button, and scroll delta mapping
# ---------------------------------------------------------------------------

XKB_EVDEV_OFFSET = 8
XKB_MAX_HARDWARE_KEYCODE = 767

_GDK_BUTTON_MAP: dict[int, str] = {
    1: "left",
    2: "middle",
    3: "right",
    8: "back",
    9: "forward",
}


def map_view_to_normalized(
    view_x: float,
    view_y: float,
    view_w: float,
    view_h: float,
    video_w: int,
    video_h: int,
) -> tuple[int, int]:
    """Maps pointer coordinates in a view to normalized ``0..=65535`` video coordinates.

    Preserves video aspect ratio (letterboxing and pillarboxing) matching
    ``Gtk.ContentFit.CONTAIN`` and clamps coordinates inside the bars to the
    nearest video edge.
    """
    if view_w <= 0 or view_h <= 0 or video_w <= 0 or video_h <= 0:
        return (0, 0)

    scale = min(view_w / video_w, view_h / video_h)
    rendered_w = video_w * scale
    rendered_h = video_h * scale
    if rendered_w <= 0 or rendered_h <= 0:
        return (0, 0)

    offset_x = (view_w - rendered_w) / 2.0
    offset_y = (view_h - rendered_h) / 2.0

    rel_x = (view_x - offset_x) / rendered_w
    rel_y = (view_y - offset_y) / rendered_h

    rel_x = max(0.0, min(1.0, rel_x))
    rel_y = max(0.0, min(1.0, rel_y))

    x_norm = max(0, min(_U16_MAX, int(round(rel_x * _U16_MAX))))
    y_norm = max(0, min(_U16_MAX, int(round(rel_y * _U16_MAX))))
    return (x_norm, y_norm)


# ---------------------------------------------------------------------------
# Ultrawide viewport (Fit / Fit-Height + Edge-Panning + Left/Center/Right zones)
# ---------------------------------------------------------------------------

VIEW_MODE_FIT = "fit"
VIEW_MODE_FIT_HEIGHT = "fit-height"
_EDGE_PAN_MARGIN_FRACTION = 0.08
_EDGE_PAN_MAX_SPEED_PER_SEC = 0.85


def should_auto_fit_height(
    video_w: int, video_h: int, view_w: float, view_h: float
) -> bool:
    """Returns ``True`` when an ultrawide stream (>= 2.1:1) benefits from Fit-Height mode."""
    if video_w <= 0 or video_h <= 0 or view_w <= 0.0 or view_h <= 0.0:
        return False
    video_aspect = video_w / video_h
    view_aspect = view_w / view_h
    return video_aspect >= 2.1 and video_aspect >= view_aspect * 1.25


@dataclass
class ViewportState:
    """Tracks Fit / Fit-Height view mode and normalized horizontal pan position."""

    mode: str = VIEW_MODE_FIT
    pan_x: float = 0.5

    def toggle_mode(self) -> str:
        """Switches between ``fit`` and ``fit-height`` and returns the new mode."""
        self.mode = (
            VIEW_MODE_FIT_HEIGHT if self.mode == VIEW_MODE_FIT else VIEW_MODE_FIT
        )
        return self.mode

    def set_zone(self, zone: str) -> None:
        """Jumps horizontal pan to ``left`` (0.0), ``center`` (0.5), or ``right`` (1.0)."""
        self.mode = VIEW_MODE_FIT_HEIGHT
        if zone == "left":
            self.pan_x = 0.0
        elif zone == "center":
            self.pan_x = 0.5
        elif zone == "right":
            self.pan_x = 1.0
        else:
            raise ValueError(f"Unsupported viewport zone: {zone!r}")

    def compute_crop(
        self, view_w: float, view_h: float, video_w: int, video_h: int
    ) -> tuple[int, int, int, int]:
        """Computes ``(src_x, src_y, src_w, src_h)`` in source video pixels."""
        if video_w <= 0 or video_h <= 0:
            return (0, 0, 0, 0)
        if self.mode != VIEW_MODE_FIT_HEIGHT or view_w <= 0.0 or view_h <= 0.0:
            return (0, 0, video_w, video_h)

        scale = view_h / float(video_h)
        if video_w * scale <= view_w + 1.0:
            return (0, 0, video_w, video_h)

        src_w = max(1, min(video_w, int(round(view_w / scale))))
        max_x = max(0, video_w - src_w)
        clamped_pan = max(0.0, min(1.0, self.pan_x))
        src_x = max(0, min(max_x, int(round(clamped_pan * max_x))))
        return (src_x, 0, src_w, video_h)

    def can_pan_horizontal(
        self, view_w: float, view_h: float, video_w: int, video_h: int
    ) -> bool:
        """Returns ``True`` when the active viewport shows a horizontal slice of the video."""
        _, _, src_w, _ = self.compute_crop(view_w, view_h, video_w, video_h)
        return self.mode == VIEW_MODE_FIT_HEIGHT and 0 < src_w < video_w

    def edge_pan_step(self, pointer_x: float, view_w: float, dt_s: float) -> bool:
        """Advances ``pan_x`` smoothly when ``pointer_x`` is inside the left/right hot edge."""
        if (
            self.mode != VIEW_MODE_FIT_HEIGHT
            or view_w <= 0.0
            or dt_s <= 0.0
            or not math.isfinite(pointer_x)
        ):
            return False

        margin = view_w * _EDGE_PAN_MARGIN_FRACTION
        if margin <= 0.0:
            return False

        prev = self.pan_x
        if pointer_x < margin:
            intensity = max(0.0, min(1.0, (margin - pointer_x) / margin))
            self.pan_x = max(0.0, self.pan_x - intensity * _EDGE_PAN_MAX_SPEED_PER_SEC * dt_s)
        elif pointer_x > view_w - margin:
            intensity = max(0.0, min(1.0, (pointer_x - (view_w - margin)) / margin))
            self.pan_x = min(1.0, self.pan_x + intensity * _EDGE_PAN_MAX_SPEED_PER_SEC * dt_s)
        else:
            return False

        return abs(self.pan_x - prev) > 1e-6


def bgra_viewport_slice_bounds(
    video_w: int, video_h: int, src_x: int, src_y: int, src_w: int, src_h: int
) -> tuple[int, int, int]:
    """Returns ``(byte_offset, byte_length, row_stride)`` for zero-copy ``Gdk.MemoryTexture``."""
    stride = video_w * 4
    start = (src_y * video_w + src_x) * 4
    end = ((src_y + src_h - 1) * video_w + src_x + src_w) * 4
    return (start, max(0, end - start), stride)


def map_view_to_normalized_viewport(
    view_x: float,
    view_y: float,
    view_w: float,
    view_h: float,
    video_w: int,
    video_h: int,
    viewport: ViewportState,
) -> tuple[int, int]:
    """Maps widget pointer coordinates through ``viewport`` to full-video ``0..=65535`` coords."""
    if view_w <= 0 or view_h <= 0 or video_w <= 0 or video_h <= 0:
        return (0, 0)

    src_x, src_y, src_w, src_h = viewport.compute_crop(view_w, view_h, video_w, video_h)
    if src_w <= 0 or src_h <= 0:
        return (0, 0)

    scale = min(view_w / src_w, view_h / src_h)
    rendered_w = src_w * scale
    rendered_h = src_h * scale
    if rendered_w <= 0 or rendered_h <= 0:
        return (0, 0)

    offset_x = (view_w - rendered_w) / 2.0
    offset_y = (view_h - rendered_h) / 2.0

    local_x = max(0.0, min(1.0, (view_x - offset_x) / rendered_w))
    local_y = max(0.0, min(1.0, (view_y - offset_y) / rendered_h))

    full_x = max(0.0, min(1.0, (src_x + local_x * src_w) / float(video_w)))
    full_y = max(0.0, min(1.0, (src_y + local_y * src_h) / float(video_h)))

    return (_norm_u16(full_x), _norm_u16(full_y))


def xkb_hardware_keycode_to_evdev(hw_keycode: int) -> Optional[int]:
    """Converts a Linux X11/Wayland XKB hardware keycode (``evdev + 8``) to evdev."""
    if isinstance(hw_keycode, bool) or not isinstance(hw_keycode, int):
        return None
    if hw_keycode < XKB_EVDEV_OFFSET or hw_keycode > XKB_MAX_HARDWARE_KEYCODE:
        return None
    return hw_keycode - XKB_EVDEV_OFFSET


def gdk_state_to_modifier_flags(
    shift: bool,
    ctrl: bool,
    alt: bool,
    super_key: bool,
    alt_gr: bool,
    caps_lock: bool = False,
) -> int:
    """Builds a ``quickmote_protocol::ModifierFlags`` bitmask from GDK booleans."""
    flags = 0
    if shift:
        flags |= MODIFIER_SHIFT
    if ctrl:
        flags |= MODIFIER_CTRL
    if alt:
        flags |= MODIFIER_ALT
    if super_key:
        flags |= MODIFIER_SUPER
    if alt_gr:
        flags |= MODIFIER_ALT_GR
    if caps_lock:
        flags |= MODIFIER_CAPS_LOCK
    return flags


def _scale_scroll_axis(delta: float, scale: float) -> int:
    if not math.isfinite(delta) or delta == 0.0:
        return 0
    # GTK4 reports positive dy when scrolling DOWN and positive dx scrolling RIGHT;
    # Quickmote wire & Apple CoreGraphics use positive dy_120 for UP (content down).
    inverted = -delta
    scaled = int(round(inverted * scale))
    if scaled == 0:
        scaled = 1 if inverted > 0.0 else -1
    if scaled < _I32_MIN:
        return _I32_MIN
    if scaled > _I32_MAX:
        return _I32_MAX
    return scaled


def scroll_deltas_to_120(
    dx: float, dy: float, unit: str = "wheel"
) -> tuple[int, int]:
    """Converts GTK4 scroll deltas to Quickmote 1/120th detent units (positive = up).

    Supports both ``unit="wheel"`` (discrete wheel detents, scaled by 120) and
    ``unit="surface"`` (smooth touchpad pixel deltas, scaled by 12 so 10 px = 1 detent).
    Non-zero fine trackpad scrolls preserve their direction as ``+1`` or ``-1``.
    """
    scale = 12.0 if unit == "surface" else 120.0
    return (_scale_scroll_axis(dx, scale), _scale_scroll_axis(dy, scale))


def gdk_button_to_mouse_button(button: int) -> Optional[str]:
    """Maps a GTK4/GDK mouse button number (1/2/3/8/9) to a QM3I button name."""
    if isinstance(button, bool) or not isinstance(button, int):
        return None
    return _GDK_BUTTON_MAP.get(button)


# ---------------------------------------------------------------------------
# EN / PL UI localization (aligned with apps/macos-viewer/Localization.swift)
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Localization:
    """Localized UI labels for Quickmote's native Linux GTK4 viewer."""

    language: str
    window_title: str
    waiting_for_video_stream: str
    stream_ended: str
    stream_error: str
    status: str
    resolution: str
    frame_rate: str
    codec: str
    encoder_backend: str
    decoder_backend: str
    hardware_acceleration: str
    yes: str
    no: str
    bitrate: str
    network_path: str
    rtt: str
    dropped_frames: str
    network_dropped_frames: str
    dependency_dropped_frames: str
    render_skipped_frames: str
    keyframe_requests: str
    recovery_nack_fec: str
    recovery_nack_ok_sent_fec: str
    quality_mode: str
    content_mode: str
    frame_interval: str
    stutters_100ms: str
    delivery_and_source_gaps: str
    passthrough_handoff: str
    capture_latency: str
    encode_latency: str
    decode_latency: str
    render_latency: str
    queue_wait_latency: str
    rendered_frames: str
    diagnostics_title: str
    show_diagnostics: str
    hide_diagnostics: str
    fullscreen: str
    exit_fullscreen: str
    disconnect: str
    input_control: str
    input_active: str
    input_released: str
    input_disabled: str
    input_events_sent: str
    click_to_display_latency: str
    capture_keyboard: str
    release_keyboard: str
    fit_screen: str
    fit_height: str
    zone_left: str
    zone_center: str
    zone_right: str
    shortcut_hint: str

    def yes_no(self, value: bool) -> str:
        """Returns localized Yes/No string."""
        return self.yes if value else self.no

    @classmethod
    def for_language(cls, lang: str) -> Localization:
        """Returns localized strings for ``'en'`` or ``'pl'``."""
        normalized = lang.strip().lower()
        if normalized == "en":
            return _LOCALIZATION_EN
        if normalized == "pl":
            return _LOCALIZATION_PL
        raise ValueError(f"Unsupported language '{lang}' (expected 'en' or 'pl')")


_LOCALIZATION_EN = Localization(
    language="en",
    window_title="Quickmote Viewer",
    waiting_for_video_stream="Waiting for video stream...",
    stream_ended="Video stream ended",
    stream_error="Stream error",
    status="Status",
    resolution="Resolution",
    frame_rate="Frame rate (FPS)",
    codec="Codec",
    encoder_backend="Encoder",
    decoder_backend="Decoder",
    hardware_acceleration="Hardware acceleration",
    yes="Yes",
    no="No",
    bitrate="Bitrate",
    network_path="Network path",
    rtt="RTT",
    dropped_frames="Dropped frames",
    network_dropped_frames="network",
    dependency_dropped_frames="dependency",
    render_skipped_frames="render skipped",
    keyframe_requests="Keyframe requests",
    recovery_nack_fec="Recovery (NACK / FEC)",
    recovery_nack_ok_sent_fec="Recovery (NACK ok/sent / FEC)",
    quality_mode="Quality mode",
    content_mode="Content mode",
    frame_interval="Frame interval (p95/p99)",
    stutters_100ms="Stutters (>100 ms)",
    delivery_and_source_gaps="Delivery stalls / source gaps (>100 ms)",
    passthrough_handoff="Passthrough handoff",
    capture_latency="Capture latency (p50)",
    encode_latency="Encode latency (p50)",
    decode_latency="Decode latency (p50)",
    render_latency="Render latency (p50)",
    queue_wait_latency="Queue wait (p50)",
    rendered_frames="Rendered frames",
    diagnostics_title="Diagnostics",
    show_diagnostics="Diagnostics",
    hide_diagnostics="Hide Diagnostics",
    fullscreen="Fullscreen",
    exit_fullscreen="Exit Fullscreen",
    disconnect="Disconnect",
    input_control="Input control",
    input_active="Active",
    input_released="Released",
    input_disabled="Disabled (view-only)",
    input_events_sent="Input events sent",
    click_to_display_latency="Click-to-display (p50)",
    capture_keyboard="Capture Keyboard",
    release_keyboard="Release Keyboard",
    fit_screen="Fit Screen",
    fit_height="Fit Height",
    zone_left="Left",
    zone_center="Center",
    zone_right="Right",
    shortcut_hint=(
        "Ctrl+Alt+Shift: F fullscreen · Z fit/zoom · 1/2/3 left/center/right · S diagnostics · K release keyboard · Q disconnect"
    ),
)

_LOCALIZATION_PL = Localization(
    language="pl",
    window_title="Podgląd Quickmote",
    waiting_for_video_stream="Oczekiwanie na strumień wideo...",
    stream_ended="Strumień wideo zakończony",
    stream_error="Błąd strumienia",
    status="Status",
    resolution="Rozdzielczość",
    frame_rate="Klatki na sekundę (FPS)",
    codec="Kodek",
    encoder_backend="Enkoder",
    decoder_backend="Dekoder",
    hardware_acceleration="Akceleracja sprzętowa",
    yes="Tak",
    no="Nie",
    bitrate="Przepływność",
    network_path="Ścieżka sieciowa",
    rtt="RTT",
    dropped_frames="Pominięte klatki",
    network_dropped_frames="sieć",
    dependency_dropped_frames="zależności",
    render_skipped_frames="pominięte w renderze",
    keyframe_requests="Żądania klatek kluczowych",
    recovery_nack_fec="Odzyskiwanie (NACK / FEC)",
    recovery_nack_ok_sent_fec="Odzyskiwanie (NACK ok/wysł / FEC)",
    quality_mode="Tryb jakości",
    content_mode="Tryb treści",
    frame_interval="Interwał klatek (p95/p99)",
    stutters_100ms="Zacięcia (>100 ms)",
    delivery_and_source_gaps="Zacięcia transmisji / przerwy źródła (>100 ms)",
    passthrough_handoff="Przekazanie passthrough",
    capture_latency="Opóźnienie przechwytywania (p50)",
    encode_latency="Opóźnienie kodowania (p50)",
    decode_latency="Opóźnienie dekodowania (p50)",
    render_latency="Opóźnienie renderowania (p50)",
    queue_wait_latency="Oczekiwanie w kolejce (p50)",
    rendered_frames="Wyrenderowane klatki",
    diagnostics_title="Diagnostyka",
    show_diagnostics="Diagnostyka",
    hide_diagnostics="Ukryj diagnostykę",
    fullscreen="Pełny ekran",
    exit_fullscreen="Wyjdź z pełnego ekranu",
    disconnect="Rozłącz",
    input_control="Sterowanie wejściem",
    input_active="Aktywne",
    input_released="Zwolnione",
    input_disabled="Wyłączone (tylko podgląd)",
    input_events_sent="Wysłane zdarzenia wejścia",
    click_to_display_latency="Opóźnienie klik→obraz (p50)",
    capture_keyboard="Przechwyć klawiaturę",
    release_keyboard="Zwolnij klawiaturę",
    fit_screen="Dopasuj ekran",
    fit_height="Pełna wysokość",
    zone_left="Lewa",
    zone_center="Środek",
    zone_right="Prawa",
    shortcut_hint=(
        "Ctrl+Alt+Shift: F pełny ekran · Z dopasuj/powiększ · 1/2/3 lewa/środek/prawa · S diagnostyka · K zwolnij klawiaturę · Q rozłącz"
    ),
)


def format_diagnostics_overlay(
    snapshot: Optional[TelemetrySnapshot],
    lang: str = "en",
) -> str:
    """Formats a crisp multi-line diagnostics HUD summary in English or Polish."""
    loc = Localization.for_language(lang)
    if snapshot is None:
        return "\n".join(
            [
                f"{loc.diagnostics_title}",
                f"{loc.status}: {loc.waiting_for_video_stream}",
            ]
        )

    lines = [
        f"{loc.diagnostics_title}",
        f"{loc.status}: {snapshot.status_text}",
        f"{loc.resolution}: {snapshot.width} x {snapshot.height} @ {snapshot.fps:.1f} FPS",
        f"{loc.codec}: {snapshot.codec}",
    ]

    if snapshot.encoder_backend is not None:
        if snapshot.encoder_hardware_accelerated is not None:
            enc_hw = "HW" if snapshot.encoder_hardware_accelerated else "SW"
            lines.append(
                f"{loc.encoder_backend}: {snapshot.encoder_backend} ({enc_hw})"
            )
        else:
            lines.append(f"{loc.encoder_backend}: {snapshot.encoder_backend}")

    dec_hw = "HW" if snapshot.hardware_accelerated else "SW"
    lines.append(f"{loc.decoder_backend}: {snapshot.decoder_backend} ({dec_hw})")
    lines.append(
        f"{loc.hardware_acceleration}: {loc.yes_no(snapshot.hardware_accelerated)}"
    )
    lines.append(f"{loc.bitrate}: {snapshot.bitrate_kbps:.0f} kbps")
    lines.append(f"{loc.network_path}: {snapshot.network_path}")
    lines.append(f"{loc.rtt}: {snapshot.rtt_ms:.2f} ms")
    lines.append(f"{loc.capture_latency}: {snapshot.capture_p50_ms:.2f} ms")
    lines.append(f"{loc.encode_latency}: {snapshot.encode_p50_ms:.2f} ms")
    lines.append(f"{loc.decode_latency}: {snapshot.decode_p50_ms:.2f} ms")
    lines.append(f"{loc.render_latency}: {snapshot.render_p50_ms:.2f} ms")
    if snapshot.queue_wait_p50_ms is not None:
        lines.append(f"{loc.queue_wait_latency}: {snapshot.queue_wait_p50_ms:.2f} ms")
    if (
        snapshot.frame_interval_p95_ms is not None
        and snapshot.frame_interval_p99_ms is not None
    ):
        lines.append(
            f"{loc.frame_interval}: "
            f"{snapshot.frame_interval_p95_ms:.1f} / {snapshot.frame_interval_p99_ms:.1f} ms"
        )
    elif snapshot.frame_interval_p95_ms is not None:
        lines.append(
            f"{loc.frame_interval}: {snapshot.frame_interval_p95_ms:.1f} ms"
        )
    total_gaps = snapshot.stutter_count_100ms
    source_gaps = snapshot.source_pause_count_100ms
    if total_gaps is not None:
        if source_gaps is not None and source_gaps <= total_gaps:
            lines.append(f"{loc.delivery_and_source_gaps}: {total_gaps - source_gaps} / {source_gaps}")
        else:
            lines.append(f"{loc.stutters_100ms}: {total_gaps}")

    drop_parts: list[str] = []
    if snapshot.network_dropped_frames is not None:
        drop_parts.append(
            f"{loc.network_dropped_frames}: {snapshot.network_dropped_frames}"
        )
    if snapshot.dependency_dropped_frames is not None:
        drop_parts.append(
            f"{loc.dependency_dropped_frames}: {snapshot.dependency_dropped_frames}"
        )
    if snapshot.render_skipped_frames is not None:
        drop_parts.append(
            f"{loc.render_skipped_frames}: {snapshot.render_skipped_frames}"
        )
    if drop_parts:
        lines.append(
            f"{loc.dropped_frames}: {snapshot.dropped_frames} ({', '.join(drop_parts)})"
        )
    else:
        lines.append(f"{loc.dropped_frames}: {snapshot.dropped_frames}")

    if snapshot.keyframe_requests is not None:
        lines.append(f"{loc.keyframe_requests}: {snapshot.keyframe_requests}")
    if (
        snapshot.nack_requests_sent is not None
        or snapshot.nack_recovered_frames is not None
        or snapshot.fec_recovered_frames is not None
    ):
        nack_sent = snapshot.nack_requests_sent or 0
        fec = snapshot.fec_recovered_frames or 0
        if snapshot.nack_recovered_frames is not None:
            lines.append(
                f"{loc.recovery_nack_ok_sent_fec}: "
                f"{snapshot.nack_recovered_frames}/{nack_sent} / {fec}"
            )
        else:
            lines.append(f"{loc.recovery_nack_fec}: {nack_sent} / {fec}")
    if snapshot.quality_mode is not None:
        lines.append(f"{loc.quality_mode}: {snapshot.quality_mode}")
    if snapshot.content_mode is not None:
        lines.append(f"{loc.content_mode}: {snapshot.content_mode}")
    if snapshot.passthrough_handoff is not None:
        lines.append(
            f"{loc.passthrough_handoff}: {loc.yes_no(snapshot.passthrough_handoff)}"
        )
    if snapshot.click_to_display_p50_ms is not None:
        lines.append(
            f"{loc.click_to_display_latency}: {snapshot.click_to_display_p50_ms:.2f} ms"
        )

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Local Quickmote shortcuts (non-conflicting Ctrl+Alt+Shift chord by default)
# ---------------------------------------------------------------------------

EVDEV_KEY_1 = 2
EVDEV_KEY_2 = 3
EVDEV_KEY_3 = 4
EVDEV_KEY_Q = 16
EVDEV_KEY_S = 31
EVDEV_KEY_F = 33
EVDEV_KEY_K = 37
EVDEV_KEY_Z = 44

_SHORTCUT_MODIFIER_MASK = (
    MODIFIER_SHIFT | MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SUPER | MODIFIER_ALT_GR
)
DEFAULT_SHORTCUT_MODIFIERS = MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT

DEFAULT_LOCAL_SHORTCUTS: dict[tuple[int, int], str] = {
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_Q): "disconnect",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_F): "toggle_fullscreen",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_S): "toggle_diagnostics",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_K): "toggle_keyboard_capture",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_Z): "toggle_view_mode",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_1): "pan_zone_left",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_2): "pan_zone_center",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_3): "pan_zone_right",
}


class LocalShortcutMatcher:
    """Matches customizable local Quickmote shortcuts without intercepting remote keys."""

    def __init__(
        self, bindings: Optional[Mapping[tuple[int, int], str]] = None
    ) -> None:
        source = DEFAULT_LOCAL_SHORTCUTS if bindings is None else bindings
        self._bindings: dict[tuple[int, int], str] = {
            (mods & _SHORTCUT_MODIFIER_MASK, evdev_code): action
            for (mods, evdev_code), action in source.items()
        }

    def match(self, modifiers: int, evdev_code: int) -> Optional[str]:
        """Returns the matched local action name or ``None``."""
        normalized_mods = modifiers & _SHORTCUT_MODIFIER_MASK
        return self._bindings.get((normalized_mods, evdev_code))


# ---------------------------------------------------------------------------
# CLI configuration parser
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class ViewerConfig:
    """Parsed CLI options for ``quickmote_linux_viewer.py``."""

    lang: str = "en"
    title: Optional[str] = None
    enable_input: bool = False
    input_mode: str = "auto-translate"
    hide_local_cursor: bool = False
    self_test: bool = False

    def resolved_title(self) -> str:
        """Returns the explicit window title or localized default."""
        if self.title:
            return self.title
        return Localization.for_language(self.lang).window_title


def parse_cli_args(argv: Optional[Sequence[str]] = None) -> ViewerConfig:
    """Parses Linux GTK4 viewer CLI flags."""
    parser = argparse.ArgumentParser(
        prog="quickmote_linux_viewer.py",
        description="Quickmote native Linux GTK4 remote desktop viewer.",
    )
    parser.add_argument(
        "--lang",
        choices=("en", "pl"),
        default="en",
        help="UI language (English or Polish).",
    )
    parser.add_argument(
        "--title",
        default=None,
        help="Optional window title override.",
    )
    parser.add_argument(
        "--enable-input",
        action="store_true",
        default=False,
        help="Capture pointer, scroll, and keyboard input and write QM3P/QM3I packets to stdout.",
    )
    parser.add_argument(
        "--input-mode",
        choices=("auto-translate", "physical"),
        default="auto-translate",
        help="Remote keyboard translation mode hint.",
    )
    parser.add_argument(
        "--hide-local-cursor",
        action="store_true",
        default=False,
        help="Hide local cursor over the video surface (used when host embeds its cursor in video).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        default=False,
        help="Run offline protocol/input/UI-core self-tests without starting GTK4.",
    )
    args = parser.parse_args(argv)
    return ViewerConfig(
        lang=args.lang,
        title=args.title,
        enable_input=bool(args.enable_input),
        input_mode=args.input_mode,
        hide_local_cursor=bool(args.hide_local_cursor),
        self_test=bool(args.self_test),
    )


# ---------------------------------------------------------------------------
# Thread-safe latest-frame mailbox for GTK4 UI presentation
# ---------------------------------------------------------------------------


class LatestFrameMailbox:
    """Single-slot thread-safe mailbox so the UI always renders the newest frame."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._frame: Optional[VideoFrame] = None
        self._telemetry: Optional[TelemetrySnapshot] = None
        self._ended: bool = False
        self._error: Optional[str] = None
        self._dropped_ui_frames: int = 0

    @property
    def dropped_ui_frames(self) -> int:
        with self._lock:
            return self._dropped_ui_frames

    def put_frame(self, frame: VideoFrame) -> None:
        with self._lock:
            if self._frame is not None:
                self._dropped_ui_frames += 1
            self._frame = frame

    def put_telemetry(self, telemetry: TelemetrySnapshot) -> None:
        with self._lock:
            self._telemetry = telemetry

    def mark_ended(self) -> None:
        with self._lock:
            self._ended = True

    def mark_error(self, message: str) -> None:
        with self._lock:
            self._error = message

    def take_pending(
        self,
    ) -> tuple[
        Optional[VideoFrame], Optional[TelemetrySnapshot], bool, Optional[str]
    ]:
        with self._lock:
            frame = self._frame
            telemetry = self._telemetry
            ended = self._ended
            error = self._error
            self._frame = None
            self._telemetry = None
            return (frame, telemetry, ended, error)


# ---------------------------------------------------------------------------
# Offline self-test suite (zero GTK dependency)
# ---------------------------------------------------------------------------


def run_self_test() -> dict[str, Any]:
    """Verifies pipe decoding, input encoding, mappings, localization, and shortcuts."""
    checks: list[str] = []

    # 1. Pipe protocol round-trip (QM2F + QM2M + QM2E)
    bgra = bytes((10, 20, 30, 255)) * 4  # 2x2 BGRA8
    qm2f_payload = struct.pack("!QIIQ", 99, 2, 2, 4321) + bgra
    qm2f = PIPE_MAGIC_FRAME + struct.pack("!I", len(qm2f_payload)) + qm2f_payload
    telemetry_json = json.dumps(
        {
            "width": 1920,
            "height": 1080,
            "fps": 60.0,
            "codec": "hevc",
            "decoder_backend": "vaapi",
            "hardware_accelerated": True,
            "bitrate_kbps": 15000.0,
            "network_path": "tailscale-direct",
            "rtt_ms": 3.5,
            "dropped_frames": 0,
            "capture_p50_ms": 1.2,
            "encode_p50_ms": 2.3,
            "decode_p50_ms": 1.1,
            "render_p50_ms": 0.7,
            "status_text": "Streaming",
            "input_enabled": True,
            "input_events_sent": 5,
            "click_to_display_p50_ms": 11.4,
        },
        separators=(",", ":"),
    ).encode("utf-8")
    qm2m = (
        PIPE_MAGIC_TELEMETRY
        + struct.pack("!I", len(telemetry_json))
        + telemetry_json
    )
    qm2e = PIPE_MAGIC_END_OF_STREAM + struct.pack("!I", 0)

    wire = qm2f + qm2m + qm2e
    dec = PipeProtocolDecoder()
    decoded_inc: list[PipePacket] = []
    for i in range(0, len(wire), 7):
        decoded_inc.extend(dec.push(wire[i : i + 7]))
    assert len(decoded_inc) == 3
    assert isinstance(decoded_inc[0], VideoFrame) and decoded_inc[0].bgra == bgra
    assert isinstance(decoded_inc[1], TelemetrySnapshot) and decoded_inc[1].fps == 60.0
    assert isinstance(decoded_inc[2], EndOfStream)

    stream = io.BytesIO(wire)
    assert isinstance(PipeProtocolDecoder.read_next_packet(stream), VideoFrame)
    assert isinstance(PipeProtocolDecoder.read_next_packet(stream), TelemetrySnapshot)
    assert isinstance(PipeProtocolDecoder.read_next_packet(stream), EndOfStream)
    assert PipeProtocolDecoder.read_next_packet(stream) is None
    checks.append("pipe_protocol_qm2f_qm2m_qm2e")

    # 2. Input pipe encoding (QM3P + QM3I with Polish diacritics)
    ptr = InputPipeEncoder.encode_pointer(32768, 16384, 1000)
    assert len(ptr) == 20 and ptr[:4] == PIPE_MAGIC_INPUT_POINTER
    btn = InputPipeEncoder.encode_mouse_button("left", "pressed", 100, 200, 1001)
    assert btn[:4] == PIPE_MAGIC_INPUT_EVENT
    scr = InputPipeEncoder.encode_mouse_scroll(0, -120, 1002)
    assert scr[:4] == PIPE_MAGIC_INPUT_EVENT
    key_pkt = InputPipeEncoder.encode_linux_key(
        30, "pressed", MODIFIER_ALT_GR, "ą", 1003
    )
    assert json.loads(key_pkt[8:].decode("utf-8"))["kind"] == "linux_key"
    polish = "zażółć gęślą jaźń"
    uni = InputPipeEncoder.encode_unicode_text(polish, 1004)
    assert polish in uni[8:].decode("utf-8")
    rel = InputPipeEncoder.encode_release_all(1005)
    assert json.loads(rel[8:].decode("utf-8"))["kind"] == "release_all"
    tp = InputPipeEncoder.encode_touchpad_frame([(0, 16384, 32768), (1, 49152, 32768)], 1006)
    assert tp[:4] == PIPE_MAGIC_INPUT_TOUCHPAD and len(tp) == 8 + 9 + 10
    synth = TouchpadGestureSynthesizer()
    assert len(synth.on_swipe("begin", 4, 0.0, 0.0) or []) == 4
    assert synth.on_swipe("end", 4, 0.0, 0.0) == []
    checks.append("input_pipe_qm3p_qm3i_qm3t")

    # 3. Coordinate mapping (fit, letterbox, pillarbox, ultrawide fit-height viewport)
    assert map_view_to_normalized(960, 540, 1920, 1080, 1920, 1080) == (32768, 32768)
    assert map_view_to_normalized(800, 100, 1600, 1100, 1600, 900) == (32768, 0)
    assert map_view_to_normalized(100, 300, 1000, 600, 800, 600) == (0, 32768)
    vp = ViewportState(mode=VIEW_MODE_FIT_HEIGHT, pan_x=0.5)
    assert vp.compute_crop(1280, 800, 3840, 1080) == (1056, 0, 1728, 1080)
    assert map_view_to_normalized_viewport(640, 400, 1280, 800, 3840, 1080, vp) == (32768, 32768)
    checks.append("coordinate_mapping")

    # 4. XKB -> evdev, GDK modifiers, scroll deltas, mouse buttons
    assert xkb_hardware_keycode_to_evdev(38) == 30
    assert xkb_hardware_keycode_to_evdev(7) is None
    assert gdk_state_to_modifier_flags(True, True, False, False, True, True) == 0x33
    assert scroll_deltas_to_120(0.001, -1.0) == (-1, 120)
    assert scroll_deltas_to_120(0.0, 10.0, unit="surface") == (0, -120)
    assert gdk_button_to_mouse_button(3) == "right"
    checks.append("keycode_modifier_scroll_mapping")

    # 5. EN/PL localization
    en = Localization.for_language("en")
    pl = Localization.for_language("pl")
    assert en.window_title == "Quickmote Viewer"
    assert pl.window_title == "Podgląd Quickmote"
    checks.append("localization_en_pl")

    # 6. Local shortcuts & latest-frame mailbox
    matcher = LocalShortcutMatcher()
    assert matcher.match(DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_Q) == "disconnect"
    assert matcher.match(MODIFIER_CTRL, 46) is None
    mailbox = LatestFrameMailbox()
    mailbox.put_frame(decoded_inc[0])
    mailbox.put_frame(decoded_inc[0])
    assert mailbox.dropped_ui_frames == 1
    assert mailbox.take_pending()[0] == decoded_inc[0]
    checks.append("shortcuts_and_mailbox")

    return {
        "status": "ok",
        "checks_passed": len(checks),
        "checks": checks,
    }



