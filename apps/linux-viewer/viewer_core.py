"""Pure Python 3 standard-library core for Quickmote's native Linux GTK4 viewer.

Implements binary stdin video/telemetry framing (``QM2F``/``QM2H``/``QM2M``/``QM2E``),
stdout remote input framing (``QM3P``/``QM3I``/``QM3T``), async input pipe writing,
GStreamer hardware decoder selection, coordinate/keycode/modifier conversions,
EN/PL localization, local shortcuts, CLI argument parsing, and an offline
self-test suite with zero GTK/GStreamer dependency.
"""

from __future__ import annotations

import argparse
from collections import deque
from dataclasses import dataclass
import io
import json
import math
import os
from pathlib import Path
import select
import struct
import sys
import threading
import time
from typing import (
    Any,
    BinaryIO,
    Callable,
    Iterable,
    Mapping,
    MutableMapping,
    Optional,
    Sequence,
    Union,
)


# ---------------------------------------------------------------------------
# Stdin video & telemetry pipe protocol constants (matches quickmote-cli sink.rs)
# ---------------------------------------------------------------------------

PIPE_HEADER_BYTES = 8
PIPE_MAGIC_FRAME = b"QM2F"
PIPE_MAGIC_H264 = b"QM2H"
PIPE_MAGIC_AUDIO = b"QM2A"
PIPE_MAGIC_TELEMETRY = b"QM2M"
PIPE_MAGIC_END_OF_STREAM = b"QM2E"

PIPE_FRAME_SUBHEADER_BYTES = 24
PIPE_H264_SUBHEADER_BYTES = 36
PIPE_AUDIO_SUBHEADER_BYTES = 16
PIPE_AUDIO_CODEC_OPUS = 1
PIPE_H264_FLAG_KEYFRAME = 0x01
PIPE_H264_FLAG_HEVC = 0x02
PIPE_MAX_FRAME_PAYLOAD_BYTES = 64 * 1024 * 1024  # 67_108_864 (64 MiB)
PIPE_MAX_H264_PAYLOAD_BYTES = 16 * 1024 * 1024  # 16_777_216 (16 MiB)
PIPE_MAX_AUDIO_PAYLOAD_BYTES = 4096  # matches quickmote_protocol::MAX_AUDIO_PAYLOAD_BYTES & PipeProtocol.swift
PIPE_MAX_JSON_PAYLOAD_BYTES = 1 * 1024 * 1024  # 1_048_576 (1 MiB)

AUDIO_MIN_SAMPLE_RATE_HZ = 8_000
AUDIO_MAX_SAMPLE_RATE_HZ = 192_000
AUDIO_MIN_CHANNELS = 1
AUDIO_MAX_CHANNELS = 8


def build_audio_playback_caps(sample_rate_hz: int, channels: int) -> str:
    """Builds a GStreamer ``audio/x-opus`` caps string for raw Opus playback."""
    if isinstance(sample_rate_hz, bool) or not isinstance(sample_rate_hz, int):
        raise ValueError(
            f"Audio sample rate must be an integer, got {sample_rate_hz!r}"
        )
    if (
        sample_rate_hz < AUDIO_MIN_SAMPLE_RATE_HZ
        or sample_rate_hz > AUDIO_MAX_SAMPLE_RATE_HZ
    ):
        raise ValueError(
            f"Audio sample rate ({sample_rate_hz} Hz) is outside supported range "
            f"{AUDIO_MIN_SAMPLE_RATE_HZ}..={AUDIO_MAX_SAMPLE_RATE_HZ}"
        )
    if isinstance(channels, bool) or not isinstance(channels, int):
        raise ValueError(
            f"Audio channel count must be an integer, got {channels!r}"
        )
    if channels < AUDIO_MIN_CHANNELS or channels > AUDIO_MAX_CHANNELS:
        raise ValueError(
            f"Audio channel count ({channels}) is outside supported range "
            f"{AUDIO_MIN_CHANNELS}..={AUDIO_MAX_CHANNELS}"
        )
    channel_mapping_family = 0 if channels <= 2 else 1
    return (
        f"audio/x-opus,rate={sample_rate_hz},channels={channels},"
        f"channel-mapping-family={channel_mapping_family}"
    )


class PipeProtocolError(ValueError):
    """Raised when an incoming QM2F/QM2H/QM2M/QM2E pipe packet is malformed."""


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
class EncodedVideoFrame:
    """Compressed Annex-B H.264 or HEVC Access Unit received over ``QM2H``."""

    sequence: int
    width: int
    height: int
    is_keyframe: bool
    is_hevc: bool
    capture_us: int
    encode_us: int
    payload: bytes

    @property
    def kind(self) -> str:
        return "encoded_frame"

    @property
    def codec(self) -> str:
        return "hevc" if self.is_hevc else "h264"


@dataclass(frozen=True)
class DecodedNv12Frame:
    """Decoded semi-planar NV12 video frame ready for zero-copy GTK4 presentation."""

    sequence: int
    width: int
    height: int
    y_stride: int
    uv_stride: int
    uv_offset: int
    data: bytes
    y_offset: int = 0
    colorimetry: Optional[str] = None

    @property
    def kind(self) -> str:
        return "nv12_frame"


RenderableFrame = Union[VideoFrame, DecodedNv12Frame]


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
class AudioPacket:
    """Compressed application audio packet received over ``QM2A``."""

    sequence: int
    sample_rate_hz: int
    channels: int
    codec: int
    payload: bytes

    @property
    def kind(self) -> str:
        return "audio"


@dataclass(frozen=True)
class EndOfStream:
    """Zero-length end-of-stream marker received over ``QM2E``."""

    @property
    def kind(self) -> str:
        return "end_of_stream"


PipePacket = Union[
    VideoFrame, EncodedVideoFrame, AudioPacket, TelemetrySnapshot, EndOfStream
]


def _pipe_body_byte_len(magic: bytes, payload_len: int) -> int:
    if magic == PIPE_MAGIC_AUDIO:
        return PIPE_AUDIO_SUBHEADER_BYTES + payload_len
    return payload_len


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
    elif magic == PIPE_MAGIC_H264:
        if payload_len <= PIPE_H264_SUBHEADER_BYTES:
            raise PipeProtocolError(
                f"QM2H payload length ({payload_len}) must exceed "
                f"{PIPE_H264_SUBHEADER_BYTES}-byte subheader"
            )
        if payload_len > PIPE_MAX_H264_PAYLOAD_BYTES:
            raise PipeProtocolError(
                f"QM2H payload length ({payload_len}) exceeds limit "
                f"({PIPE_MAX_H264_PAYLOAD_BYTES} bytes)"
            )
    elif magic == PIPE_MAGIC_AUDIO:
        if payload_len == 0:
            raise PipeProtocolError("QM2A audio payload must not be empty")
        if payload_len > PIPE_MAX_AUDIO_PAYLOAD_BYTES:
            raise PipeProtocolError(
                f"QM2A audio payload length ({payload_len}) exceeds limit "
                f"({PIPE_MAX_AUDIO_PAYLOAD_BYTES} bytes)"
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

    if magic == PIPE_MAGIC_H264:
        if len(payload) <= PIPE_H264_SUBHEADER_BYTES:
            raise PipeProtocolError("Truncated or empty QM2H Access Unit payload")
        sequence, width, height, flags, capture_us, encode_us = struct.unpack_from(
            "!QIIIQQ", payload, 0
        )
        if width == 0 or height == 0:
            raise PipeProtocolError(
                f"QM2H frame dimensions must be non-zero, got {width}x{height}"
            )
        au_payload = bytes(payload[PIPE_H264_SUBHEADER_BYTES:])
        return EncodedVideoFrame(
            sequence=sequence,
            width=width,
            height=height,
            is_keyframe=bool(flags & PIPE_H264_FLAG_KEYFRAME),
            is_hevc=bool(flags & PIPE_H264_FLAG_HEVC),
            capture_us=capture_us,
            encode_us=encode_us,
            payload=au_payload,
        )

    if magic == PIPE_MAGIC_AUDIO:
        if len(payload) <= PIPE_AUDIO_SUBHEADER_BYTES:
            raise PipeProtocolError("Truncated or empty QM2A audio payload")
        sequence, sample_rate_hz, channels, codec, _reserved = struct.unpack_from(
            "!QIBBH", payload, 0
        )
        if sample_rate_hz == 0 or channels == 0:
            raise PipeProtocolError(
                f"QM2A audio header has invalid sample_rate={sample_rate_hz}, channels={channels}"
            )
        return AudioPacket(
            sequence=sequence,
            sample_rate_hz=sample_rate_hz,
            channels=channels,
            codec=codec,
            payload=bytes(payload[PIPE_AUDIO_SUBHEADER_BYTES:]),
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
                self._pending_len = _pipe_body_byte_len(magic, payload_len)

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

        body_len = _pipe_body_byte_len(magic, payload_len)
        if body_len == 0:
            payload = b""
        else:
            payload = _read_exact(stream, body_len)
            if len(payload) != body_len:
                raise PipeProtocolError(
                    f"Truncated payload for {magic!r}: expected {body_len} bytes, "
                    f"got {len(payload)}"
                )

        return _decode_pipe_payload(magic, payload)


# ---------------------------------------------------------------------------
# Stdout remote input pipe protocol constants (matches quickmote-cli input_pipe.rs)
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
    """Encodes stdout ``QM3P`` and ``QM3I`` packets matching ``quickmote-cli``."""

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
    def encode_app_resize(width: int, height: int, client_ts_us: int) -> bytes:
        """Encodes a ``QM3I`` ``app_resize`` viewport resize packet."""
        w = _validate_int_range(width, "width", 1, _U16_MAX)
        h = _validate_int_range(height, "height", 1, _U16_MAX)
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "app_resize",
                "width": w,
                "height": h,
                "client_ts_us": ts,
            }
        )

    @staticmethod
    def encode_app_close(client_ts_us: int) -> bytes:
        """Encodes a ``QM3I`` ``app_close`` explicit Seamless App close packet."""
        ts = _validate_int_range(client_ts_us, "client_ts_us", 0, _U64_MAX)
        return _frame_qm3i_json(
            {
                "kind": "app_close",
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
        """Encodes a binary ``QM3T`` multitouch touchpad snapshot matching ``quickmote-cli``."""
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

    def on_pinch_frames(
        self, phase: str, scale: float
    ) -> list[list[tuple[int, int, int]]]:
        """Handles a pinch event and returns ordered ``QM3T`` contact frames (with baseline anchor)."""
        if phase == "begin":
            self._pinch_active = True
            return [self._pinch_contacts(_PINCH_BASE_SPREAD)]
        if phase == "update":
            frames: list[list[tuple[int, int, int]]] = []
            if not self._pinch_active:
                self._pinch_active = True
                frames.append(self._pinch_contacts(_PINCH_BASE_SPREAD))
            safe_scale = scale if math.isfinite(scale) and scale > 0.0 else 1.0
            spread = max(0.04, min(0.90, _PINCH_BASE_SPREAD * safe_scale))
            frames.append(self._pinch_contacts(spread))
            return frames
        if phase in ("end", "cancel"):
            was_active = self._pinch_active
            self._pinch_active = False
            return [[]] if was_active else []
        return []

    def on_pinch(self, phase: str, scale: float) -> Optional[list[tuple[int, int, int]]]:
        """Handles a touchpad pinch gesture event and returns ``QM3T`` contacts or ``None``."""
        frames = self.on_pinch_frames(phase, scale)
        return frames[-1] if frames else None

    def on_swipe_frames(
        self, phase: str, n_fingers: int, dx: float, dy: float
    ) -> list[list[tuple[int, int, int]]]:
        """Handles a 3/4-finger swipe event and returns ordered ``QM3T`` frames (with anchor)."""
        if phase in ("end", "cancel"):
            was_active = self._swipe_fingers > 0
            self._swipe_fingers = 0
            self._swipe_cum_dx = 0.0
            self._swipe_cum_dy = 0.0
            return [[]] if was_active else []

        clamped_fingers = max(0, min(MAX_TOUCHPAD_CONTACTS, int(n_fingers)))
        if clamped_fingers < 3:
            return []

        if phase == "begin":
            self._swipe_fingers = clamped_fingers
            self._swipe_cum_dx = 0.0
            self._swipe_cum_dy = 0.0
            return [self._cluster_contacts(clamped_fingers, 0.5, 0.5)]

        if phase == "update":
            frames: list[list[tuple[int, int, int]]] = []
            if self._swipe_fingers != clamped_fingers:
                self._swipe_fingers = clamped_fingers
                self._swipe_cum_dx = 0.0
                self._swipe_cum_dy = 0.0
                frames.append(self._cluster_contacts(clamped_fingers, 0.5, 0.5))
            if math.isfinite(dx):
                self._swipe_cum_dx += dx
            if math.isfinite(dy):
                self._swipe_cum_dy += dy
            cx = max(0.10, min(0.90, 0.5 + self._swipe_cum_dx / _SWIPE_NORM_DIVISOR))
            cy = max(0.10, min(0.90, 0.5 + self._swipe_cum_dy / _SWIPE_NORM_DIVISOR))
            frames.append(self._cluster_contacts(clamped_fingers, cx, cy))
            return frames

        return []

    def on_swipe(
        self, phase: str, n_fingers: int, dx: float, dy: float
    ) -> Optional[list[tuple[int, int, int]]]:
        """Handles a 3/4-finger touchpad swipe event and returns ``QM3T`` contacts or ``None``."""
        frames = self.on_swipe_frames(phase, n_fingers, dx, dy)
        return frames[-1] if frames else None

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


def should_activate_evdev_touchpad(
    *,
    window_active: bool,
    keyboard_captured: bool,
    is_fullscreen: bool,
    pointer_inside: bool,
) -> bool:
    """Returns whether Linux evdev 3/4-finger gesture isolation should be active.

    Mirrors macOS ``TouchpadEventTapPolicy``: requires an active focused viewer with
    input capture enabled, and activates either when fullscreen or while the pointer
    is inside the remote desktop surface.
    """
    return bool(window_active and keyboard_captured and (is_fullscreen or pointer_inside))


def format_touchpad_gesture_status(status: Any, lang: str = "en") -> str:
    """Formats a localized English/Polish summary of Linux touchpad gesture capture status."""
    mode = getattr(status, "mode", "gtk-only")
    device = getattr(status, "device_name", None)
    is_pl = lang.strip().lower() == "pl"

    if mode == "disabled":
        return "Wyłączone w preferencjach" if is_pl else "Off in preferences"
    if mode == "uinput-proxy":
        if is_pl:
            suffix = f" ({device})" if device else ""
            return f"Aktywne (uinput-proxy{suffix})"
        suffix = f" ({device})" if device else ""
        return f"Active (uinput-proxy{suffix})"
    if mode == "grab-fallback":
        if is_pl:
            return "Ograniczone (grab-fallback — brak zapisu do /dev/uinput)"
        return "Limited (grab-fallback — /dev/uinput not writable)"
    if mode == "permission-denied":
        setup_script = Path(__file__).resolve().parents[2] / "scripts/setup-linux-touchpad-udev.sh"
        if not setup_script.is_file():
            return (
                "Opcjonalne gesty trzema i czterema palcami wymagają dodatkowych uprawnień. "
                "Nadal możesz korzystać z myszy i klawiatury."
                if is_pl else
                "Optional three- and four-finger gestures need extra permissions. "
                "You can still use the mouse and keyboard."
            )
        if getattr(status, "in_input_group_pending_relogin", False):
            if is_pl:
                return (
                    "Brak uprawnień w tej sesji (/dev/input — grupa input wymaga ponownego "
                    "logowania; od razu bez wylogowania: sudo ./scripts/setup-linux-touchpad-udev.sh)"
                )
            return (
                "Inactive in current session (/dev/input — input group needs re-login; "
                "apply immediately: sudo ./scripts/setup-linux-touchpad-udev.sh)"
            )
        if is_pl:
            return (
                "Brak uprawnień (/dev/input — uruchom: sudo ./scripts/setup-linux-touchpad-udev.sh "
                "lub sudo usermod -aG input $USER i zaloguj ponownie)"
            )
        return (
            "Permission needed (/dev/input — run: sudo ./scripts/setup-linux-touchpad-udev.sh "
            "or sudo usermod -aG input $USER and re-login)"
        )
    if mode == "no-touchpad":
        if is_pl:
            return "Tylko GTK (nie wykryto fizycznego gładzika)"
        return "GTK only (no physical touchpad detected)"
    if is_pl:
        return "Tylko GTK (2-palcowy pinch/scroll)"
    return "GTK only (2-finger pinch/scroll)"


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


_NVIDIA_GPU_PROBE_PATHS: tuple[str, ...] = (
    "/dev/nvidia0",
    "/dev/nvidiactl",
    "/sys/module/nvidia_drm",
)


def detect_nvidia_gpu(path_exists: Callable[[str], bool] = os.path.exists) -> bool:
    """Returns ``True`` when an NVIDIA Linux GPU device or DRM module is present."""
    for probe in _NVIDIA_GPU_PROBE_PATHS:
        try:
            if path_exists(probe):
                return True
        except OSError:
            continue
    return False


def select_default_gsk_renderer(
    env: Mapping[str, str],
    *,
    platform: str = sys.platform,
    nvidia_detected: Optional[bool] = None,
) -> Optional[str]:
    """Selects a safe default ``GSK_RENDERER`` for the Linux GTK4 viewer.

    On Linux systems with NVIDIA GPUs, GTK4's default Vulkan renderer combined with
    60 Hz ``Gdk.MemoryTexture`` uploads can stall the GTK main thread inside
    ``nvidia_drm`` / ``synchronize_rcu_normal``. Selecting the hardware OpenGL
    renderer (``"gl"``) eliminates those kernel stalls while keeping NVDEC decoding
    and GPU NV12/CICP presentation intact. Any explicit user-provided ``GSK_RENDERER``
    is always preserved.
    """
    existing = env.get("GSK_RENDERER", "").strip()
    if existing:
        return None
    if not platform.startswith("linux"):
        return None
    has_nvidia = detect_nvidia_gpu() if nvidia_detected is None else bool(nvidia_detected)
    return "gl" if has_nvidia else None


def apply_default_gsk_renderer(
    env: MutableMapping[str, str] = os.environ,
    *,
    platform: str = sys.platform,
    nvidia_detected: Optional[bool] = None,
) -> Optional[str]:
    """Applies :func:`select_default_gsk_renderer` into ``env`` before GTK initializes."""
    selected = select_default_gsk_renderer(
        env, platform=platform, nvidia_detected=nvidia_detected
    )
    if selected is not None:
        env["GSK_RENDERER"] = selected
    return selected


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


def nv12_viewport_crop(
    frame: DecodedNv12Frame, src_x: int, src_y: int, src_w: int, src_h: int
) -> tuple[int, int, int, int]:
    """Computes even-aligned ``(crop_w, crop_h, y_offset, uv_offset)`` for zero-copy NV12 crop."""
    if (
        src_x == 0
        and src_y == 0
        and src_w == frame.width
        and src_h == frame.height
    ) or frame.width < 2 or frame.height < 2:
        return (frame.width, frame.height, frame.y_offset, frame.uv_offset)

    x = max(0, min(frame.width - 2, src_x)) & ~1
    y = max(0, min(frame.height - 2, src_y)) & ~1
    w = max(2, min(frame.width - x, src_w)) & ~1
    h = max(2, min(frame.height - y, src_h)) & ~1
    y_offset = frame.y_offset + y * frame.y_stride + x
    uv_offset = frame.uv_offset + (y // 2) * frame.uv_stride + x
    return (w, h, y_offset, uv_offset)


# ---------------------------------------------------------------------------
# Pure-stdlib GStreamer colorimetry -> CICP tuple mapper (for Gdk.CicpParams)
# ---------------------------------------------------------------------------

_GST_COLORIMETRY_PRESETS: dict[str, tuple[int, int, int, bool]] = {
    "bt709": (1, 1, 1, False),
    "bt709-full": (1, 1, 1, True),
    "bt601": (6, 6, 6, False),
    "bt601-full": (6, 6, 6, True),
    "smpte170m": (6, 6, 6, False),
    "smpte170m-full": (6, 6, 6, True),
    "smpte240m": (7, 6, 6, False),
    "bt2020": (9, 14, 9, False),
    "bt2020-10": (9, 14, 9, False),
    "bt2020-12": (9, 15, 9, False),
    "srgb": (1, 13, 1, True),
}

# GStreamer GstVideoColorMatrix enum -> CICP matrix_coefficients (GTK4 supported set)
_GST_MATRIX_TO_CICP: dict[int, int] = {
    3: 1,  # GST_VIDEO_COLOR_MATRIX_BT709 -> BT.709
    4: 6,  # GST_VIDEO_COLOR_MATRIX_BT601 -> SMPTE 170M / BT.601
    5: 6,  # GST_VIDEO_COLOR_MATRIX_SMPTE240M -> closest GTK4-supported BT.601 matrix
    6: 9,  # GST_VIDEO_COLOR_MATRIX_BT2020 -> BT.2020 NCL
}

# GStreamer GstVideoTransferFunction enum -> CICP transfer_function (GTK4 supported set)
_GST_TRANSFER_TO_CICP: dict[int, int] = {
    1: 8,   # GAMMA10 -> linear
    4: 4,   # GAMMA22 -> gamma 2.2
    5: 1,   # BT709 -> BT.709
    6: 6,   # SMPTE240M -> closest GTK4-supported SMPTE 170M transfer
    7: 13,  # SRGB -> sRGB
    8: 5,   # GAMMA28 -> gamma 2.8
    11: 15, # BT2020_12 -> BT.2020 12-bit
    13: 14, # BT2020_10 -> BT.2020 10-bit
    14: 16, # SMPTE2084 -> PQ
    15: 18, # ARIB_STD_B67 -> HLG
    16: 6,  # BT601 -> SMPTE 170M / BT.601
}

# GStreamer GstVideoColorPrimaries enum -> CICP color_primaries (GTK4 supported set)
_GST_PRIMARIES_TO_CICP: dict[int, int] = {
    1: 1,   # BT709
    3: 5,   # BT470BG
    4: 6,   # SMPTE170M
    5: 7,   # SMPTE240M
    7: 9,   # BT2020
    11: 12, # SMPTEEG432 (Display P3)
}


def parse_gst_colorimetry(
    colorimetry_str: Optional[str],
) -> tuple[int, int, int, bool]:
    """Maps a GStreamer caps ``colorimetry`` string to ``(primaries, transfer, matrix, is_full_range)``.

    Defaults to BT.709 narrow ``(1, 1, 1, False)`` when ``colorimetry_str`` is absent,
    empty, or unrecognized. Supports named presets (``bt709``, ``bt601``, ``smpte170m``,
    ``bt2020``, ``srgb``, and ``*-full`` variants) as well as GStreamer's 4-field
    ``range:matrix:transfer:primaries`` numeric representation.
    """
    if not colorimetry_str or not isinstance(colorimetry_str, str):
        return (1, 1, 1, False)

    norm = colorimetry_str.strip().lower()
    if not norm:
        return (1, 1, 1, False)

    preset = _GST_COLORIMETRY_PRESETS.get(norm)
    if preset is not None:
        return preset

    parts = norm.split(":")
    if len(parts) == 4:
        try:
            gst_range, gst_matrix, gst_transfer, gst_primaries = (
                int(p) for p in parts
            )
        except ValueError:
            return (1, 1, 1, False)

        # GST_VIDEO_COLOR_RANGE_0_255 == 1 (full); GST_VIDEO_COLOR_RANGE_16_235 == 2 (narrow)
        is_full_range = gst_range == 1
        matrix = _GST_MATRIX_TO_CICP.get(gst_matrix, 1)
        transfer = _GST_TRANSFER_TO_CICP.get(gst_transfer, 1)
        primaries = _GST_PRIMARIES_TO_CICP.get(gst_primaries, 1)
        return (primaries, transfer, matrix, is_full_range)

    return (1, 1, 1, False)


# ---------------------------------------------------------------------------
# Pure-stdlib GStreamer hardware decoder pipeline selector (zero GI import)
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class GstDecoderSpec:
    """Selected GStreamer video decoder pipeline specification."""

    codec: str
    parser: str
    decoder: str
    backend_name: str
    hardware_accelerated: bool
    needs_cuda_download: bool
    needs_vulkan_download: bool
    needs_videoconvert: bool
    decoder_props: dict[str, Any]


_NVDEC_PROPS: dict[str, Any] = {
    "max-display-delay": 0,
    "discard-corrupted-frames": True,
    "max-errors": -1,
}

_LIBAV_PROPS: dict[str, Any] = {
    "max-threads": 1,
}


def select_gst_decoder_spec(
    codec: str, available_elements: Iterable[str]
) -> Optional[GstDecoderSpec]:
    """Selects the highest-priority GStreamer H.264/HEVC decoder from ``available_elements``.

    Preference order:
    ``nvh264dec``/``nvh265dec`` -> ``vah264dec``/``vah265dec`` ->
    ``vulkanh264dec``/``vulkanh265dec`` -> ``avdec_h264``/``avdec_h265``.
    Returns ``None`` if ``appsrc``, the codec parser, or any supported decoder is missing.
    """
    codec_norm = codec.strip().lower()
    if codec_norm == "h265":
        codec_norm = "hevc"
    if codec_norm not in ("h264", "hevc"):
        return None

    avail = set(available_elements)
    parser = "h264parse" if codec_norm == "h264" else "h265parse"
    if "appsrc" not in avail or parser not in avail:
        return None

    if codec_norm == "h264":
        candidates: list[tuple[str, str, bool, dict[str, Any], bool]] = [
            ("nvh264dec", "nvdec", True, dict(_NVDEC_PROPS), False),
            ("vah264dec", "vaapi", True, {}, False),
            ("vulkanh264dec", "vulkan", True, {}, False),
            ("avdec_h264", "libav", False, dict(_LIBAV_PROPS), True),
        ]
    else:
        candidates = [
            ("nvh265dec", "nvdec", True, dict(_NVDEC_PROPS), False),
            ("vah265dec", "vaapi", True, {}, False),
            ("vulkanh265dec", "vulkan", True, {}, False),
            ("avdec_h265", "libav", False, dict(_LIBAV_PROPS), True),
        ]

    for decoder, backend_name, hw_accel, props, needs_vc in candidates:
        if decoder in avail:
            return GstDecoderSpec(
                codec=codec_norm,
                parser=parser,
                decoder=decoder,
                backend_name=backend_name,
                hardware_accelerated=hw_accel,
                needs_cuda_download=(
                    decoder in ("nvh264dec", "nvh265dec") and "cudadownload" in avail
                ),
                needs_vulkan_download=(
                    decoder in ("vulkanh264dec", "vulkanh265dec")
                    and "vulkandownload" in avail
                ),
                needs_videoconvert=needs_vc,
                decoder_props=props,
            )

    return None


# ---------------------------------------------------------------------------
# Async non-blocking stdout input pipe writer with latest-wins QM3P coalescing
# ---------------------------------------------------------------------------


class RawFdPipeWriter:
    """Unbuffered polling writer over a raw file descriptor.

    Avoids acquiring CPython's ``_io.BufferedWriter`` lock from background
    daemon threads, which otherwise triggers ``_enter_buffered_busy``
    ``SIGABRT`` during interpreter shutdown if the pipe stalls.
    """

    def __init__(self, fd: int, *, poll_timeout_ms: int = 100) -> None:
        self._fd = fd
        self._poll_timeout_ms = max(1, int(poll_timeout_ms))
        self._closed = threading.Event()
        self._chunk_limit = max(1, getattr(select, "PIPE_BUF", 4096))

    def interrupt(self) -> None:
        """Signals any in-progress ``write()`` call to abort promptly."""
        self._closed.set()

    def write(self, data: Union[bytes, bytearray, memoryview]) -> int:
        view = memoryview(data)
        total = len(view)
        if total == 0:
            return 0
        poller = select.poll()
        poller.register(self._fd, select.POLLOUT)
        offset = 0
        while offset < total:
            if self._closed.is_set():
                raise BrokenPipeError("input pipe writer closed")
            events = poller.poll(self._poll_timeout_ms)
            if not events:
                continue
            _, mask = events[0]
            if mask & (select.POLLERR | select.POLLHUP | select.POLLNVAL):
                raise BrokenPipeError("input pipe closed by peer")
            chunk = view[offset : offset + self._chunk_limit]
            try:
                written = os.write(self._fd, chunk)
            except InterruptedError:
                continue
            except BlockingIOError:
                continue
            if written <= 0:
                raise BrokenPipeError("input pipe closed during write")
            offset += written
        return offset

    def flush(self) -> None:
        """No-op because ``os.write`` writes directly to the OS file descriptor."""
        return None


class InputPipeWriter:
    """Async background-thread writer for stdout ``QM3P``/``QM3I``/``QM3T`` packets.

    Coalesces consecutive ``QM3P`` pointer packets (latest-wins) while preserving
    strict ordering ahead of discrete ``QM3I`` and ``QM3T`` packets, and never
    blocks the caller thread on pipe I/O.
    """

    def __init__(self, stream: BinaryIO) -> None:
        self._stream = stream
        self._cond = threading.Condition(threading.Lock())
        self._queue: deque[bytes] = deque()
        self._writing = False
        self._stop_requested = False
        self._closed = False
        self._events_sent = 0
        self._coalesced_pointers = 0
        self._thread = threading.Thread(
            target=self._writer_loop,
            name="quickmote-input-writer",
            daemon=True,
        )
        self._thread.start()

    @property
    def events_sent(self) -> int:
        with self._cond:
            return self._events_sent

    @property
    def coalesced_pointers(self) -> int:
        with self._cond:
            return self._coalesced_pointers

    @property
    def is_closed(self) -> bool:
        with self._cond:
            return self._closed

    def write_packet(self, packet: bytes) -> bool:
        """Enqueues a framed packet without blocking; returns ``False`` if closed."""
        with self._cond:
            if self._closed or self._stop_requested:
                return False
            if (
                packet[:4] == PIPE_MAGIC_INPUT_POINTER
                and self._queue
                and self._queue[-1][:4] == PIPE_MAGIC_INPUT_POINTER
            ):
                self._queue[-1] = packet
                self._coalesced_pointers += 1
            else:
                self._queue.append(packet)
            self._cond.notify()
            return True

    def flush(self, timeout: float = 2.0) -> bool:
        """Waits until all queued packets have been written or the pipe closes."""
        deadline = time.monotonic() + max(0.0, timeout)
        with self._cond:
            while (self._queue or self._writing) and not self._closed:
                remaining = deadline - time.monotonic()
                if remaining <= 0.0:
                    return False
                self._cond.wait(timeout=remaining)
            return True

    def close(self, timeout: float = 2.0) -> None:
        """Flushes queued packets and stops the background writer thread."""
        with self._cond:
            self._stop_requested = True
            self._cond.notify_all()
        self._thread.join(timeout=max(0.0, timeout))
        if self._thread.is_alive():
            interrupt = getattr(self._stream, "interrupt", None)
            if callable(interrupt):
                interrupt()
                self._thread.join(timeout=0.5)
        with self._cond:
            self._closed = True
            self._cond.notify_all()

    def _writer_loop(self) -> None:
        while True:
            with self._cond:
                while not self._queue and not self._stop_requested:
                    self._cond.wait()
                if not self._queue and self._stop_requested:
                    self._closed = True
                    self._cond.notify_all()
                    return
                batch = list(self._queue)
                self._queue.clear()
                self._writing = True

            payload = batch[0] if len(batch) == 1 else b"".join(batch)
            try:
                self._stream.write(payload)
                self._stream.flush()
            except (BrokenPipeError, OSError):
                with self._cond:
                    self._closed = True
                    self._writing = False
                    self._queue.clear()
                    self._cond.notify_all()
                return

            with self._cond:
                self._events_sent += len(batch)
                self._writing = False
                if not self._queue:
                    self._cond.notify_all()


def map_view_to_normalized_viewport(
    view_x: float,
    view_y: float,
    view_w: float,
    view_h: float,
    video_w: int,
    video_h: int,
    viewport: ViewportState,
    *,
    clamp_to_edges: bool = True,
) -> Optional[tuple[int, int]]:
    """Map the displayed image to full-video coordinates.

    Hover and new presses reject unused margins. A drag ending outside the
    picture still needs a button release at the nearest video edge.
    """
    if view_w <= 0 or view_h <= 0 or video_w <= 0 or video_h <= 0:
        return (0, 0) if clamp_to_edges else None

    src_x, src_y, src_w, src_h = viewport.compute_crop(view_w, view_h, video_w, video_h)
    if src_w <= 0 or src_h <= 0:
        return (0, 0) if clamp_to_edges else None

    scale = min(view_w / src_w, view_h / src_h)
    rendered_w = src_w * scale
    rendered_h = src_h * scale
    if rendered_w <= 0 or rendered_h <= 0:
        return (0, 0) if clamp_to_edges else None

    offset_x = (view_w - rendered_w) / 2.0
    offset_y = (view_h - rendered_h) / 2.0

    if not clamp_to_edges and not (
        offset_x <= view_x < offset_x + rendered_w
        and offset_y <= view_y < offset_y + rendered_h
    ):
        return None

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
    session_controls: str
    connected: str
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
    trackpad_gestures: str
    click_to_display_latency: str
    capture_keyboard: str
    release_keyboard: str
    mute_audio: str
    unmute_audio: str
    fit_screen: str
    fit_height: str
    zone_left: str
    zone_center: str
    zone_right: str
    shortcut_hint: str
    reconnecting_banner: str
    cancel_reconnect: str
    host_locked_notice: str
    access_revoked_notice: str
    process_exited_notice: str
    reconnect_cancelled_notice: str
    game_mode_label: str
    game_mode_escape_hint: str
    compact_controls_tooltip: str
    capability_gnome_wayland_notice: str
    capability_macos_notice: str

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
    session_controls="Session controls",
    connected="Connected",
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
    trackpad_gestures="Trackpad gestures",
    click_to_display_latency="Click-to-display (p50)",
    capture_keyboard="Capture Keyboard",
    release_keyboard="Release Keyboard",
    mute_audio="Mute Audio",
    unmute_audio="Unmute Audio",
    fit_screen="Fit Screen",
    fit_height="Fit Height",
    zone_left="Left",
    zone_center="Center",
    zone_right="Right",
    shortcut_hint=(
        "Ctrl+Alt+Shift: F fullscreen · Z fit/zoom · 1/2/3 left/center/right · S diagnostics · K release keyboard · G game mode · Q disconnect"
    ),
    reconnecting_banner="Reconnecting to remote window…",
    cancel_reconnect="Cancel",
    host_locked_notice="Remote host is locked. Unlock it to continue.",
    access_revoked_notice="Access to this host was revoked.",
    process_exited_notice="Remote application exited.",
    reconnect_cancelled_notice="Reconnection cancelled.",
    game_mode_label="Game Mode",
    game_mode_escape_hint="Game Mode active — press Ctrl+Alt+Shift+Esc to release",
    compact_controls_tooltip="Window controls",
    capability_gnome_wayland_notice="GNOME Wayland: physical window capture mode",
    capability_macos_notice="macOS host: Screen Recording and Accessibility required",
)

_LOCALIZATION_PL = Localization(
    language="pl",
    window_title="Podgląd Quickmote",
    session_controls="Opcje sesji",
    connected="Połączono",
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
    trackpad_gestures="Gesty gładzika",
    click_to_display_latency="Opóźnienie klik→obraz (p50)",
    capture_keyboard="Przechwyć klawiaturę",
    release_keyboard="Zwolnij klawiaturę",
    mute_audio="Wycisz dźwięk",
    unmute_audio="Włącz dźwięk",
    fit_screen="Dopasuj ekran",
    fit_height="Pełna wysokość",
    zone_left="Lewa",
    zone_center="Środek",
    zone_right="Prawa",
    shortcut_hint=(
        "Ctrl+Alt+Shift: F pełny ekran · Z dopasuj/powiększ · 1/2/3 lewa/środek/prawa · S diagnostyka · K zwolnij klawiaturę · G tryb gry · Q rozłącz"
    ),
    reconnecting_banner="Ponowne łączenie ze zdalnym oknem…",
    cancel_reconnect="Anuluj",
    host_locked_notice="Zdalny host jest zablokowany. Odblokuj go, aby kontynuować.",
    access_revoked_notice="Dostęp do tego hosta został cofnięty.",
    process_exited_notice="Zdalna aplikacja została zakończona.",
    reconnect_cancelled_notice="Anulowano ponowne łączenie.",
    game_mode_label="Tryb gry",
    game_mode_escape_hint="Tryb gry aktywny — naciśnij Ctrl+Alt+Shift+Esc, aby zwolnić",
    compact_controls_tooltip="Opcje okna",
    capability_gnome_wayland_notice="GNOME Wayland: tryb przechwytywania fizycznych okien",
    capability_macos_notice="Host macOS: wymagane Nagrywanie ekranu i Dostępność",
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

EVDEV_KEY_ESC = 1
EVDEV_KEY_1 = 2
EVDEV_KEY_2 = 3
EVDEV_KEY_3 = 4
EVDEV_KEY_Q = 16
EVDEV_KEY_S = 31
EVDEV_KEY_F = 33
EVDEV_KEY_G = 34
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
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_G): "toggle_game_mode",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_ESC): "release_game_mode",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_Z): "toggle_view_mode",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_1): "pan_zone_left",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_2): "pan_zone_center",
    (DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_3): "pan_zone_right",
}


# ---------------------------------------------------------------------------
# Seamless Apps: WindowSurfaceIdentity, ReconnectOverlayState, GameModeState,
# PresentationClockTracker, and DmabufPresentationPolicy (100% pure stdlib)
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class WindowSurfaceIdentity:
    """Identifies a desktop or seamless app window stream surface and generation."""

    session_id: str
    window_id: str
    generation: int = 1
    geometry_epoch: int = 0
    is_app_window: bool = False
    device_badge: Optional[str] = None

    def matches_frame(self, window_id: Optional[str], generation: int) -> bool:
        """Returns ``True`` when a frame belongs to this window identity and generation."""
        if window_id is not None and window_id != self.window_id:
            return False
        return int(generation) == self.generation

    def next_generation(self) -> WindowSurfaceIdentity:
        return WindowSurfaceIdentity(
            session_id=self.session_id,
            window_id=self.window_id,
            generation=self.generation + 1,
            geometry_epoch=self.geometry_epoch,
            is_app_window=self.is_app_window,
            device_badge=self.device_badge,
        )

    def with_geometry_epoch(self, epoch: int) -> WindowSurfaceIdentity:
        return WindowSurfaceIdentity(
            session_id=self.session_id,
            window_id=self.window_id,
            generation=self.generation,
            geometry_epoch=int(epoch),
            is_app_window=self.is_app_window,
            device_badge=self.device_badge,
        )


RECONNECT_STATES = (
    "active",
    "dimmed_reconnecting",
    "host_locked",
    "revoked",
    "process_exited",
    "cancelled",
)
TERMINAL_RECONNECT_STATES = frozenset(
    ("host_locked", "revoked", "process_exited", "cancelled")
)
RECONNECT_DIM_BRIGHTNESS = 0.45


@dataclass(frozen=True)
class ReconnectTransition:
    """Result of a ``ReconnectOverlayState`` transition."""

    state: str
    brightness: float
    input_blocked: bool
    emit_release_all: bool
    stop_retries: bool
    cleared_dimming: bool = False
    reason: Optional[str] = None


class ReconnectOverlayState:
    """State machine for cancellable dimmed reconnect on transient disconnects."""

    def __init__(
        self,
        identity: Optional[WindowSurfaceIdentity] = None,
        *,
        dim_brightness: float = RECONNECT_DIM_BRIGHTNESS,
    ) -> None:
        self._identity = identity or WindowSurfaceIdentity(
            session_id="default",
            window_id="primary",
            generation=1,
        )
        self._expected_window_id: str = self._identity.window_id
        self._expected_generation: int = self._identity.generation
        self._dim_brightness = max(0.1, min(0.95, float(dim_brightness)))
        self._state = "active"
        self._attempt = 0
        self._reason: Optional[str] = None

    @property
    def identity(self) -> WindowSurfaceIdentity:
        return self._identity

    @property
    def state(self) -> str:
        return self._state

    @property
    def attempt(self) -> int:
        return self._attempt

    @property
    def reason(self) -> Optional[str]:
        return self._reason

    @property
    def is_dimmed(self) -> bool:
        return self._state != "active"

    @property
    def brightness(self) -> float:
        return 1.0 if self._state == "active" else self._dim_brightness

    @property
    def retry_allowed(self) -> bool:
        return self._state == "dimmed_reconnecting"

    def can_accept_input(self) -> bool:
        """Blocks stale input whenever the surface is not actively streaming."""
        return self._state == "active"

    def expect_restored_identity(self, window_id: str, generation: int) -> None:
        """Sets the exact ``(window_id, generation)`` required to clear dimming."""
        self._expected_window_id = window_id
        self._expected_generation = int(generation)

    def on_disconnect(self, reason: Optional[str] = None) -> ReconnectTransition:
        """Transitions to ``dimmed_reconnecting``, blocks stale input, and emits ``release_all``."""
        if self._state in TERMINAL_RECONNECT_STATES:
            return ReconnectTransition(
                state=self._state,
                brightness=self.brightness,
                input_blocked=True,
                emit_release_all=False,
                stop_retries=True,
                cleared_dimming=False,
                reason=self._reason,
            )
        self._state = "dimmed_reconnecting"
        self._attempt += 1
        self._reason = reason
        return ReconnectTransition(
            state=self._state,
            brightness=self.brightness,
            input_blocked=True,
            emit_release_all=True,
            stop_retries=False,
            cleared_dimming=False,
            reason=reason,
        )

    def on_frame_received(
        self, window_id: Optional[str] = None, generation: Optional[int] = None
    ) -> ReconnectTransition:
        """Restores ``active`` (1.0 brightness) strictly on the first fresh matching frame."""
        if self._state in TERMINAL_RECONNECT_STATES:
            return ReconnectTransition(
                state=self._state,
                brightness=self.brightness,
                input_blocked=True,
                emit_release_all=False,
                stop_retries=True,
                cleared_dimming=False,
                reason=self._reason,
            )
        if self._state != "dimmed_reconnecting":
            return ReconnectTransition(
                state="active",
                brightness=1.0,
                input_blocked=False,
                emit_release_all=False,
                stop_retries=False,
                cleared_dimming=False,
            )

        resolved_win = self._expected_window_id if window_id is None else window_id
        resolved_gen = self._expected_generation if generation is None else int(generation)
        if resolved_win != self._expected_window_id or resolved_gen < self._expected_generation:
            return ReconnectTransition(
                state=self._state,
                brightness=self.brightness,
                input_blocked=True,
                emit_release_all=False,
                stop_retries=False,
                cleared_dimming=False,
                reason=self._reason,
            )

        self._identity = WindowSurfaceIdentity(
            session_id=self._identity.session_id,
            window_id=resolved_win,
            generation=resolved_gen,
            geometry_epoch=self._identity.geometry_epoch,
            is_app_window=self._identity.is_app_window,
            device_badge=self._identity.device_badge,
        )
        self._expected_window_id = resolved_win
        self._expected_generation = resolved_gen
        self._state = "active"
        self._attempt = 0
        self._reason = None
        return ReconnectTransition(
            state="active",
            brightness=1.0,
            input_blocked=False,
            emit_release_all=False,
            stop_retries=False,
            cleared_dimming=True,
        )

    def _enter_terminal(self, state: str, reason: Optional[str] = None) -> ReconnectTransition:
        self._state = state
        self._reason = reason
        return ReconnectTransition(
            state=state,
            brightness=self.brightness,
            input_blocked=True,
            emit_release_all=True,
            stop_retries=True,
            cleared_dimming=False,
            reason=reason,
        )

    def on_host_locked(self, reason: Optional[str] = None) -> ReconnectTransition:
        return self._enter_terminal("host_locked", reason)

    def on_revoked(self, reason: Optional[str] = None) -> ReconnectTransition:
        return self._enter_terminal("revoked", reason)

    def on_process_exited(self, reason: Optional[str] = None) -> ReconnectTransition:
        return self._enter_terminal("process_exited", reason)

    def cancel(self, reason: Optional[str] = None) -> ReconnectTransition:
        return self._enter_terminal("cancelled", reason)


class GameModeState:
    """Tracks relative-pointer Game Mode, hover/corner-dwell suppression, and emergency release."""

    def __init__(
        self,
        *,
        active: bool = False,
        emergency_release_modifiers: int = DEFAULT_SHORTCUT_MODIFIERS,
        emergency_release_keys: Sequence[int] = (EVDEV_KEY_ESC, EVDEV_KEY_G),
    ) -> None:
        self._active = bool(active)
        self._relative_pointer = bool(active)
        self._emergency_mods = emergency_release_modifiers & _SHORTCUT_MODIFIER_MASK
        self._emergency_keys = frozenset(int(k) for k in emergency_release_keys)

    @property
    def active(self) -> bool:
        return self._active

    @property
    def relative_pointer(self) -> bool:
        return self._relative_pointer

    def enable(self) -> None:
        self._active = True
        self._relative_pointer = True

    def disable(self) -> None:
        self._active = False
        self._relative_pointer = False

    def toggle(self) -> bool:
        if self._active:
            self.disable()
        else:
            self.enable()
        return self._active

    def allows_corner_dwell(self) -> bool:
        """Disables corner-dwell controls while Game Mode is active."""
        return not self._active

    def allows_hover_controls(self) -> bool:
        """Disables hover controls while Game Mode is active."""
        return not self._active

    def check_emergency_release(self, modifiers: int, evdev_code: int) -> bool:
        """Releases Game Mode cleanly when the emergency release chord is pressed."""
        if not self._active:
            return False
        norm_mods = modifiers & _SHORTCUT_MODIFIER_MASK
        if norm_mods == self._emergency_mods and evdev_code in self._emergency_keys:
            self.disable()
            return True
        return False


@dataclass(frozen=True)
class PresentationCadenceSnapshot:
    """Summary of frame presentation cadence for 60/120 Hz verification."""

    sample_count: int
    measured_hz: float
    p50_interval_ms: float
    p95_interval_ms: float
    p99_interval_ms: float
    jitter_ms: float
    missed_vsync_count: int


def _percentile(sorted_vals: Sequence[float], pct: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    idx = (len(sorted_vals) - 1) * max(0.0, min(1.0, pct))
    lo = int(math.floor(idx))
    hi = min(len(sorted_vals) - 1, lo + 1)
    frac = idx - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


class PresentationClockTracker:
    """Tracks ``GdkFrameClock`` / presentation timestamp cadence for 60/120 Hz verification."""

    def __init__(self, max_samples: int = 240) -> None:
        self._max_samples = max(2, int(max_samples))
        self._last_ts_us: Optional[int] = None
        self._intervals_ms: deque[float] = deque(maxlen=self._max_samples)
        self._missed_vsync_count = 0

    def reset(self) -> None:
        self._last_ts_us = None
        self._intervals_ms.clear()
        self._missed_vsync_count = 0

    def record_presentation(
        self, timestamp_us: int, refresh_interval_us: Optional[int] = None
    ) -> None:
        ts = int(timestamp_us)
        if self._last_ts_us is not None and ts > self._last_ts_us:
            delta_us = ts - self._last_ts_us
            self._intervals_ms.append(delta_us / 1000.0)
            if refresh_interval_us is not None and refresh_interval_us > 0:
                if delta_us > int(refresh_interval_us * 1.5):
                    self._missed_vsync_count += 1
        self._last_ts_us = ts

    def snapshot(self) -> PresentationCadenceSnapshot:
        if not self._intervals_ms:
            return PresentationCadenceSnapshot(
                sample_count=0,
                measured_hz=0.0,
                p50_interval_ms=0.0,
                p95_interval_ms=0.0,
                p99_interval_ms=0.0,
                jitter_ms=0.0,
                missed_vsync_count=self._missed_vsync_count,
            )
        ordered = sorted(self._intervals_ms)
        p50 = _percentile(ordered, 0.50)
        p95 = _percentile(ordered, 0.95)
        p99 = _percentile(ordered, 0.99)
        mean_ms = sum(ordered) / len(ordered)
        hz = (1000.0 / mean_ms) if mean_ms > 0.0 else 0.0
        return PresentationCadenceSnapshot(
            sample_count=len(ordered),
            measured_hz=hz,
            p50_interval_ms=p50,
            p95_interval_ms=p95,
            p99_interval_ms=p99,
            jitter_ms=max(0.0, p95 - p50),
            missed_vsync_count=self._missed_vsync_count,
        )

    def matches_target_hz(self, target_hz: float, tolerance_hz: float = 3.0) -> bool:
        snap = self.snapshot()
        if snap.sample_count < 3:
            return False
        return abs(snap.measured_hz - target_hz) <= tolerance_hz


@dataclass(frozen=True)
class DmabufPresentationDecision:
    """Zero-copy DMA-BUF vs ``Gdk.MemoryTextureBuilder`` fallback selection."""

    backend: str  # "dmabuf", "memory-nv12", "memory-bgra"
    use_dmabuf_texture_builder: bool
    use_gtk4paintablesink: bool
    fallback_reason: Optional[str] = None


class DmabufPresentationPolicy:
    """Selects zero-copy DMA-BUF presentation when available, else clean memory fallback."""

    @staticmethod
    def prefer_dmabuf_when_available(
        *,
        has_dmabuf_builder: bool,
        has_gtk4paintablesink: bool = False,
        has_dmabuf_caps: bool = True,
        in_container: bool = False,
        force_memory_fallback: bool = False,
        supports_memory_nv12: bool = True,
    ) -> DmabufPresentationDecision:
        if force_memory_fallback:
            reason = "forced-memory-fallback"
        elif not has_dmabuf_builder:
            reason = "dmabuf-texture-builder-unavailable"
        elif in_container and not has_dmabuf_caps:
            reason = "container-without-dmabuf"
        elif not has_dmabuf_caps:
            reason = "dmabuf-caps-unavailable"
        else:
            return DmabufPresentationDecision(
                backend="dmabuf",
                use_dmabuf_texture_builder=True,
                use_gtk4paintablesink=bool(has_gtk4paintablesink),
                fallback_reason=None,
            )

        return DmabufPresentationDecision(
            backend="memory-nv12" if supports_memory_nv12 else "memory-bgra",
            use_dmabuf_texture_builder=False,
            use_gtk4paintablesink=False,
            fallback_reason=reason,
        )


def probe_dmabuf_capabilities(
    gdk_module: Any, available_gst_elements: Iterable[str] = ()
) -> tuple[bool, bool]:
    """Probes GDK ``DmabufTextureBuilder`` and GStreamer ``gtk4paintablesink`` availability."""
    has_builder = hasattr(gdk_module, "DmabufTextureBuilder")
    has_sink = "gtk4paintablesink" in set(available_gst_elements)
    return (has_builder, has_sink)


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
    app_window: bool = False
    app_resize: bool = False
    window_id: Optional[str] = None
    device_badge: Optional[str] = None
    game_mode: bool = False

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
        "--app-window",
        action="store_true",
        default=False,
        help="Render as a compact Seamless App window.",
    )
    parser.add_argument(
        "--app-resize",
        action="store_true",
        default=False,
        help="Send debounced viewport resize requests for Seamless App windows.",
    )
    parser.add_argument(
        "--window-id",
        default=None,
        help="Remote window identity associated with this viewer surface.",
    )
    parser.add_argument(
        "--device-badge",
        default=None,
        help="Optional remote host badge label shown in compact app window chrome.",
    )
    parser.add_argument(
        "--game-mode",
        action="store_true",
        default=False,
        help="Start with Game Mode enabled (relative pointer and suppressed hover UI).",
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
        app_window=bool(args.app_window),
        app_resize=bool(args.app_resize),
        window_id=args.window_id,
        device_badge=args.device_badge,
        game_mode=bool(args.game_mode),
    )


# ---------------------------------------------------------------------------
# Thread-safe latest-frame mailbox for GTK4 UI presentation
# ---------------------------------------------------------------------------


class LatestFrameMailbox:
    """Single-slot thread-safe mailbox so the UI always renders the newest frame."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._frame: Optional[RenderableFrame] = None
        self._telemetry: Optional[TelemetrySnapshot] = None
        self._ended: bool = False
        self._error: Optional[str] = None
        self._dropped_ui_frames: int = 0

    @property
    def dropped_ui_frames(self) -> int:
        with self._lock:
            return self._dropped_ui_frames

    def put_frame(self, frame: RenderableFrame) -> None:
        with self._lock:
            if self._frame is not None:
                self._dropped_ui_frames += 1
            self._frame = frame
            self._ended = False
            self._error = None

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
        Optional[RenderableFrame], Optional[TelemetrySnapshot], bool, Optional[str]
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

    # 1b. QM2H compressed H.264/HEVC round-trip & GStreamer decoder spec selection
    h264_au = b"\x00\x00\x00\x01\x67\x64\x00\x1f\x00\x00\x00\x01\x65\x88\x84"
    hevc_au = b"\x00\x00\x00\x01\x40\x01\x0c\x01\x00\x00\x00\x01\x26\x01\xaf"
    qm2h_h264_body = (
        struct.pack("!QIIIQQ", 101, 1920, 1080, PIPE_H264_FLAG_KEYFRAME, 1200, 2300)
        + h264_au
    )
    qm2h_hevc_body = (
        struct.pack(
            "!QIIIQQ",
            102,
            5120,
            1440,
            PIPE_H264_FLAG_KEYFRAME | PIPE_H264_FLAG_HEVC,
            1500,
            3100,
        )
        + hevc_au
    )
    qm2h_wire = (
        PIPE_MAGIC_H264
        + struct.pack("!I", len(qm2h_h264_body))
        + qm2h_h264_body
        + PIPE_MAGIC_H264
        + struct.pack("!I", len(qm2h_hevc_body))
        + qm2h_hevc_body
    )
    dec_h = PipeProtocolDecoder()
    decoded_h: list[PipePacket] = []
    for i in range(0, len(qm2h_wire), 11):
        decoded_h.extend(dec_h.push(qm2h_wire[i : i + 11]))
    assert len(decoded_h) == 2
    assert isinstance(decoded_h[0], EncodedVideoFrame)
    assert decoded_h[0].is_keyframe and not decoded_h[0].is_hevc
    assert decoded_h[0].payload == h264_au
    assert isinstance(decoded_h[1], EncodedVideoFrame)
    assert decoded_h[1].is_keyframe and decoded_h[1].is_hevc
    assert decoded_h[1].payload == hevc_au
    h_stream = io.BytesIO(qm2h_wire)
    assert PipeProtocolDecoder.read_next_packet(h_stream) == decoded_h[0]
    assert PipeProtocolDecoder.read_next_packet(h_stream) == decoded_h[1]
    assert PipeProtocolDecoder.read_next_packet(h_stream) is None
    spec_nv = select_gst_decoder_spec(
        "hevc", {"appsrc", "h265parse", "nvh265dec", "cudadownload", "avdec_h265"}
    )
    assert spec_nv is not None and spec_nv.decoder == "nvh265dec"
    assert spec_nv.needs_cuda_download and spec_nv.decoder_props["max-display-delay"] == 0
    assert parse_gst_colorimetry(None) == (1, 1, 1, False)
    assert parse_gst_colorimetry("bt601") == (6, 6, 6, False)
    assert parse_gst_colorimetry("1:3:5:1") == (1, 1, 1, True)
    assert (
        build_audio_playback_caps(48_000, 2)
        == "audio/x-opus,rate=48000,channels=2,channel-mapping-family=0"
    )
    assert (
        build_audio_playback_caps(48_000, 6)
        == "audio/x-opus,rate=48000,channels=6,channel-mapping-family=1"
    )
    checks.append("pipe_protocol_qm2h_and_gst_selector")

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
    assert en.mute_audio == "Mute Audio" and en.unmute_audio == "Unmute Audio"
    assert pl.mute_audio == "Wycisz dźwięk" and pl.unmute_audio == "Włącz dźwięk"
    checks.append("localization_en_pl")

    # 6. Local shortcuts & latest-frame mailbox
    matcher = LocalShortcutMatcher()
    assert matcher.match(DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_Q) == "disconnect"
    assert matcher.match(MODIFIER_CTRL, 46) is None
    mailbox = LatestFrameMailbox()
    mailbox.put_frame(decoded_inc[0])
    nv12_sample = DecodedNv12Frame(2, 4, 4, 4, 4, 16, bytes(24))
    mailbox.put_frame(nv12_sample)
    assert mailbox.dropped_ui_frames == 1
    assert mailbox.take_pending()[0] == nv12_sample
    buf_out = io.BytesIO()
    async_writer = InputPipeWriter(buf_out)
    assert async_writer.write_packet(ptr)
    assert async_writer.write_packet(btn)
    assert async_writer.flush(timeout=2.0)
    async_writer.close(timeout=2.0)
    assert buf_out.getvalue() == ptr + btn
    checks.append("shortcuts_mailbox_and_async_input_writer")

    # 7. Seamless Apps reconnect overlay, Game Mode, presentation cadence & DMA-BUF policy
    surf = WindowSurfaceIdentity("sess-self", "win-1", generation=1, is_app_window=True)
    rec = ReconnectOverlayState(identity=surf)
    assert rec.on_disconnect("eof").emit_release_all
    assert rec.is_dimmed and not rec.can_accept_input()
    rec.expect_restored_identity("win-1", 2)
    assert not rec.on_frame_received("win-1", 1).cleared_dimming
    assert rec.on_frame_received("win-1", 2).cleared_dimming
    assert not rec.is_dimmed and rec.brightness == 1.0
    gm = GameModeState()
    gm.enable()
    assert not gm.allows_hover_controls()
    assert gm.check_emergency_release(DEFAULT_SHORTCUT_MODIFIERS, EVDEV_KEY_ESC)
    assert not gm.active
    clock = PresentationClockTracker()
    for idx in range(10):
        clock.record_presentation(1_000_000 + idx * 16_667, refresh_interval_us=16_667)
    assert clock.matches_target_hz(60.0)
    assert DmabufPresentationPolicy.prefer_dmabuf_when_available(
        has_dmabuf_builder=False, supports_memory_nv12=True
    ).backend == "memory-nv12"
    checks.append("seamless_apps_reconnect_gamemode_cadence_dmabuf")

    return {
        "status": "ok",
        "checks_passed": len(checks),
        "checks": checks,
    }



