#!/usr/bin/env python3
"""Native Linux GTK4 viewer for Quickmote (Milestone M5 / Phase 1).

Reads decoded BGRA8 video frames (``QM2F``), compressed Annex-B H.264/HEVC
Access Units (``QM2H``), compressed Opus audio packets (``QM2A``), telemetry
snapshots (``QM2M``), and end-of-stream markers (``QM2E``) from ``stdin``,
decodes ``QM2H`` in-process via GStreamer hardware decoders into NV12, plays
``QM2A`` Opus audio via GStreamer, renders frames via GTK4
``Gdk.MemoryTextureBuilder`` / ``Gdk.MemoryTexture`` + ``Gtk.Picture``, and
optionally captures pointer, scroll, touchpad, and keyboard events to ``stdout``
using async ``QM3P``/``QM3I``/``QM3T`` framing with latest-wins pointer coalescing.
"""

from __future__ import annotations

import ctypes
import ctypes.util
from dataclasses import dataclass
import importlib
import io
import json
import os
from pathlib import Path
import queue
import select
import sys
import threading
import time
from typing import Any, BinaryIO, Callable, Optional, Sequence, TextIO, Union

# Ensure sibling viewer_core.py is importable regardless of working directory.
_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from evdev_touchpad import (  # noqa: E402
    EvdevTouchpadReader,
    SharedTouchpadBroker,
    TouchpadCaptureStatus,
    get_shared_touchpad_broker,
)
from viewer_clipboard import ViewerClipboard  # noqa: E402
from viewer_core import (  # noqa: E402
    AudioPacket,
    DecodedNv12Frame,
    DmabufPresentationPolicy,
    EncodedVideoFrame,
    EndOfStream,
    GameModeState,
    GstDecoderSpec,
    InputPipeEncoder,
    InputPipeError,
    InputPipeWriter,
    LatestFrameMailbox,
    LocalShortcutMatcher,
    Localization,
    PIPE_AUDIO_CODEC_OPUS,
    PipeProtocolDecoder,
    PipeProtocolError,
    PresentationClockTracker,
    RawFdPipeWriter,
    ReconnectOverlayState,
    RenderableFrame,
    TelemetrySnapshot,
    TouchpadGestureSynthesizer,
    VIEW_MODE_FIT,
    VIEW_MODE_FIT_HEIGHT,
    VideoFrame,
    ViewerConfig,
    ViewportState,
    WindowSurfaceIdentity,
    apply_default_gsk_renderer,
    bgra_viewport_slice_bounds,
    build_audio_playback_caps,
    format_diagnostics_overlay,
    format_touchpad_gesture_status,
    gdk_button_to_mouse_button,
    gdk_state_to_modifier_flags,
    map_view_to_normalized_viewport,
    nv12_viewport_crop,
    parse_cli_args,
    parse_gst_colorimetry,
    probe_dmabuf_capabilities,
    run_self_test,
    scroll_deltas_to_120,
    select_gst_decoder_spec,
    should_activate_evdev_touchpad,
    should_auto_fit_height,
    xkb_hardware_keycode_to_evdev,
)


GTK_INSTALL_HINT = (
    "GTK4 Python bindings (PyGObject) are not available in this environment.\n"
    "On Ubuntu/Debian, install them with:\n"
    "  sudo apt install python3-gi gir1.2-gtk-4.0\n"
)

EVDEV_KEY_RIGHTALT = 100
POINTER_MIN_INTERVAL_US = 4_166  # ~240 Hz cap for pointer motion bursts
WAYLAND_SAMPLE_MS = 2
WAYLAND_IDLE_US = 80_000


def monotonic_us() -> int:
    """Returns a monotonic client timestamp in microseconds."""
    return time.monotonic_ns() // 1_000


def unicode_codepoint_to_char(codepoint: int) -> Optional[str]:
    """Converts a GDK Unicode codepoint to a printable character or ``None``."""
    if not isinstance(codepoint, int) or codepoint <= 0x1F or codepoint == 0x7F:
        return None
    if codepoint > 0x10FFFF:
        return None
    ch = chr(codepoint)
    return ch if ch.isprintable() else None


def format_diagnostics_text(
    telemetry: Optional[TelemetrySnapshot],
    loc: Localization,
    rendered_frames: int,
    input_enabled: bool,
    keyboard_captured: bool,
    local_input_events: int,
    touchpad_status: Optional[TouchpadCaptureStatus] = None,
) -> str:
    """Formats the toggleable Diagnostics HUD content in English or Polish."""
    if not input_enabled:
        input_state = loc.input_disabled
    elif keyboard_captured:
        input_state = loc.input_active
    else:
        input_state = loc.input_released

    overlay_text = format_diagnostics_overlay(telemetry, loc.language)
    events_sent = (
        telemetry.input_events_sent
        if telemetry is not None and telemetry.input_events_sent is not None
        else local_input_events
    )
    lines = [
        overlay_text,
        f"{loc.rendered_frames}: {rendered_frames}",
        f"{loc.input_control}: {input_state}",
        f"{loc.input_events_sent}: {events_sent}",
    ]
    if input_enabled and touchpad_status is not None:
        lines.append(
            f"{loc.trackpad_gestures}: {format_touchpad_gesture_status(touchpad_status, loc.language)}"
        )
    lines.append(loc.shortcut_hint)
    return "\n".join(lines)


_GST_CANDIDATE_ELEMENTS: tuple[str, ...] = (
    "appsrc",
    "appsink",
    "capsfilter",
    "h264parse",
    "h265parse",
    "nvh264dec",
    "nvh265dec",
    "cudadownload",
    "vah264dec",
    "vah265dec",
    "vulkanh264dec",
    "vulkanh265dec",
    "vulkandownload",
    "avdec_h264",
    "avdec_h265",
    "videoconvert",
)


class _PyGBoxed(ctypes.Structure):
    _fields_ = [
        ("ob_refcnt", ctypes.c_ssize_t),
        ("ob_type", ctypes.c_void_p),
        ("boxed", ctypes.c_void_p),
    ]


class _GstMetaC(ctypes.Structure):
    _fields_ = [("flags", ctypes.c_int), ("info", ctypes.c_void_p)]


class _GstVideoMetaC(ctypes.Structure):
    _fields_ = [
        ("meta", _GstMetaC),
        ("buffer", ctypes.c_void_p),
        ("flags", ctypes.c_int),
        ("format", ctypes.c_int),
        ("id", ctypes.c_int),
        ("width", ctypes.c_uint),
        ("height", ctypes.c_uint),
        ("n_planes", ctypes.c_uint),
        ("offset", ctypes.c_size_t * 4),
        ("stride", ctypes.c_int * 4),
    ]


_GST_VIDEO_LIB: Any = None
_GST_VIDEO_LIB_LOADED = False
_GST_VIDEO_GI: Any = None
_GST_VIDEO_GI_LOADED = False


def _load_gst_video_gi() -> Any:
    global _GST_VIDEO_GI, _GST_VIDEO_GI_LOADED
    if _GST_VIDEO_GI_LOADED:
        return _GST_VIDEO_GI
    _GST_VIDEO_GI_LOADED = True
    try:
        import gi  # type: ignore[import-not-found]

        gi.require_version("GstVideo", "1.0")
        from gi.repository import GstVideo  # type: ignore[import-not-found]

        _GST_VIDEO_GI = GstVideo
    except Exception:
        _GST_VIDEO_GI = None
    return _GST_VIDEO_GI


def _load_gst_video_lib() -> Any:
    global _GST_VIDEO_LIB, _GST_VIDEO_LIB_LOADED
    if _GST_VIDEO_LIB_LOADED:
        return _GST_VIDEO_LIB
    _GST_VIDEO_LIB_LOADED = True
    try:
        lib_name = ctypes.util.find_library("gstvideo-1.0")
        if not lib_name:
            return None
        lib = ctypes.CDLL(lib_name)
        lib.gst_buffer_get_video_meta.argtypes = [ctypes.c_void_p]
        lib.gst_buffer_get_video_meta.restype = ctypes.POINTER(_GstVideoMetaC)
        _GST_VIDEO_LIB = lib
    except Exception:
        _GST_VIDEO_LIB = None
    return _GST_VIDEO_LIB


def _validate_nv12_meta_layout(
    meta: Any, width: int, height: int, total_bytes: int
) -> Optional[tuple[int, int, int, int]]:
    """Validates NV12 plane offsets and strides from GstVideoMeta."""
    if getattr(meta, "n_planes", 0) < 2:
        return None
    y_offset = int(meta.offset[0])
    y_stride = int(meta.stride[0])
    uv_stride = int(meta.stride[1])
    uv_offset = int(meta.offset[1])
    uv_rows = (height + 1) // 2
    if (
        y_offset >= 0
        and y_stride >= width
        and uv_stride >= width
        and uv_offset >= y_offset + y_stride * height
        and uv_offset + uv_stride * uv_rows <= total_bytes
    ):
        return (y_offset, y_stride, uv_stride, uv_offset)
    return None


def _extract_nv12_layout(
    gst_buffer: Any,
    width: int,
    height: int,
    total_bytes: int,
    gst_video_module: Any = None,
    ctypes_lib: Any = None,
) -> tuple[int, int, int, int]:
    """Extracts ``(y_offset, y_stride, uv_stride, uv_offset)`` from GstVideoMeta or standard NV12 alignment.

    Prefers ``gi.repository.GstVideo.buffer_get_video_meta`` when available, falling back
    to a GIL- and pointer-hash-guarded ctypes lookup, and finally to standard NV12 alignment.
    """
    gv = _load_gst_video_gi() if gst_video_module is None else gst_video_module
    if gv is not None and gv is not False:
        try:
            get_meta = getattr(gv, "buffer_get_video_meta", None)
            if callable(get_meta):
                meta = get_meta(gst_buffer)
                if meta is not None:
                    validated = _validate_nv12_meta_layout(
                        meta, width, height, total_bytes
                    )
                    if validated is not None:
                        return validated
        except Exception:
            pass
    elif getattr(sys, "_is_gil_enabled", lambda: True)():
        lib = _load_gst_video_lib() if ctypes_lib is None else ctypes_lib
        if lib is not None:
            try:
                buf_ptr = _PyGBoxed.from_address(id(gst_buffer)).boxed
                if buf_ptr and buf_ptr == hash(gst_buffer):
                    meta_ptr = lib.gst_buffer_get_video_meta(buf_ptr)
                    if meta_ptr:
                        validated = _validate_nv12_meta_layout(
                            meta_ptr.contents, width, height, total_bytes
                        )
                        if validated is not None:
                            return validated
            except Exception:
                pass

    uv_rows = (height + 1) // 2
    if total_bytes == width * height + width * uv_rows:
        return (0, width, width, width * height)

    aligned_stride = (width + 3) & ~3
    uv_offset = aligned_stride * height
    if uv_offset + aligned_stride * uv_rows <= total_bytes:
        return (0, aligned_stride, aligned_stride, uv_offset)

    return (0, width, width, width * height)


def gdk_supports_nv12(gdk_module: Any) -> bool:
    """Returns ``True`` when GTK4/GDK supports NV12 textures with CICP color states."""
    return (
        hasattr(gdk_module, "MemoryTextureBuilder")
        and hasattr(getattr(gdk_module, "MemoryFormat", None), "G8_B8R8_420")
        and hasattr(gdk_module, "CicpParams")
        and hasattr(gdk_module, "CicpRange")
    )


def build_nv12_color_state(
    gdk_module: Any,
    colorimetry: Optional[str],
    cache: Optional[dict[tuple[int, int, int, bool], Any]] = None,
) -> Any:
    """Builds and caches a ``Gdk.ColorState`` matching GStreamer NV12 caps colorimetry."""
    key = parse_gst_colorimetry(colorimetry)
    if cache is not None and key in cache:
        return cache[key]

    primaries, transfer, matrix, is_full_range = key
    try:
        cicp = gdk_module.CicpParams.new()
        cicp.set_color_primaries(primaries)
        cicp.set_transfer_function(transfer)
        cicp.set_matrix_coefficients(matrix)
        cicp.set_range(
            gdk_module.CicpRange.FULL if is_full_range else gdk_module.CicpRange.NARROW
        )
        color_state = cicp.build_color_state()
    except Exception:
        fallback_key = (1, 1, 1, False)
        if cache is not None and fallback_key in cache:
            color_state = cache[fallback_key]
        else:
            cicp = gdk_module.CicpParams.new()
            cicp.set_color_primaries(1)
            cicp.set_transfer_function(1)
            cicp.set_matrix_coefficients(1)
            cicp.set_range(gdk_module.CicpRange.NARROW)
            color_state = cicp.build_color_state()
            if cache is not None:
                cache[fallback_key] = color_state

    if cache is not None:
        cache[key] = color_state
    return color_state


def build_nv12_texture(
    gdk_module: Any,
    frame: DecodedNv12Frame,
    gbytes: Any,
    crop_w: int,
    crop_h: int,
    y_off: int,
    uv_off: int,
    color_state_cache: Optional[dict[tuple[int, int, int, bool], Any]] = None,
) -> Any:
    """Builds a color-managed NV12 ``Gdk.Texture`` using ``Gdk.MemoryTextureBuilder``."""
    builder = gdk_module.MemoryTextureBuilder.new()
    builder.set_width(crop_w)
    builder.set_height(crop_h)
    builder.set_format(gdk_module.MemoryFormat.G8_B8R8_420)
    builder.set_bytes(gbytes)
    builder.set_offset(0, y_off)
    builder.set_stride_for_plane(0, frame.y_stride)
    builder.set_offset(1, uv_off)
    builder.set_stride_for_plane(1, frame.uv_stride)
    builder.set_color_state(
        build_nv12_color_state(gdk_module, frame.colorimetry, cache=color_state_cache)
    )
    return builder.build()


_WARMUP_PULL_TIMEOUT_NS = 500_000_000
_POST_WARMUP_KEYFRAME_PULL_TIMEOUT_NS = 50_000_000
_POST_WARMUP_DELTA_PULL_TIMEOUT_NS = 12_000_000


@dataclass(frozen=True)
class _GBytesDecodedNv12Frame(DecodedNv12Frame):
    """``DecodedNv12Frame`` carrying pre-built ``GLib.Bytes`` from the decoder thread."""

    glib_bytes: Any = None


@dataclass(frozen=True)
class _GBytesVideoFrame(VideoFrame):
    """``VideoFrame`` carrying pre-built ``GLib.Bytes`` from the decoder thread."""

    glib_bytes: Any = None


def _buffer_to_glib_bytes(glib_module: Any, data: Any) -> Any:
    """Constructs ``GLib.Bytes`` directly from a mapped buffer, falling back to ``bytes`` if needed."""
    try:
        return glib_module.Bytes.new(data)
    except TypeError:
        return glib_module.Bytes.new(bytes(data))


def resolve_frame_glib_bytes(frame: RenderableFrame, glib_module: Any) -> Any:
    """Returns pre-built ``GLib.Bytes`` from *frame* or wraps raw frame bytes when absent."""
    prebaked = getattr(frame, "glib_bytes", None)
    if prebaked is not None:
        return prebaked
    if isinstance(frame, DecodedNv12Frame):
        return glib_module.Bytes.new(frame.data)
    return glib_module.Bytes.new(frame.bgra)


class _AsyncCallbackState:
    """Mutable cancellation token shared between ``GstHardwareDecoder`` and its appsink callback."""

    __slots__ = ("active",)

    def __init__(self) -> None:
        self.active = True


class GstHardwareDecoder:
    """In-process GStreamer hardware/software decoder for ``QM2H`` Annex-B Access Units.

    Decodes H.264 and HEVC Access Units into ``DecodedNv12Frame`` (or ``VideoFrame`` BGRA8
    when ``output_format="BGRA"``). Cleanly resets and waits for the next keyframe on
    codec changes or decode errors without crashing the viewer.

    When *on_frame* is supplied, the first frame on each pipeline warms up synchronously
    so hardware-to-software decoder fallback works reliably; subsequent frames switch
    ``appsink`` to callback-driven ``new-sample`` delivery so dropped/buffered frames
    never stall the pipe-reading thread. The *on_frame* callback must be lightweight and
    must not call back into ``GstHardwareDecoder`` methods.
    """

    def __init__(
        self,
        output_format: str = "NV12",
        gst_module: Any = None,
        glib_module: Any = None,
        on_frame: Optional[Callable[[RenderableFrame], None]] = None,
    ) -> None:
        self._lock = threading.Lock()
        self._closed = False
        self._output_format = output_format.upper()
        self._gst = gst_module
        self._gst_injected = gst_module is not None
        self._gst_initialized = False
        self._glib = glib_module
        self._glib_checked = glib_module is not None
        self._on_frame = on_frame
        self._pipeline: Any = None
        self._appsrc: Any = None
        self._appsink: Any = None
        self._bus: Any = None
        self._active_codec: Optional[str] = None
        self._active_spec: Optional[GstDecoderSpec] = None
        self._awaiting_keyframe: bool = True
        self._frames_decoded_on_pipeline: int = 0
        self._failed_decoders: dict[str, set[str]] = {"h264": set(), "hevc": set()}
        self._async_sink_enabled: bool = False
        self._async_callback_state: Optional[_AsyncCallbackState] = None
        self._async_signal_handler_id: Any = None
        self._async_decode_failed: bool = False
        self._latest_encoded: Optional[EncodedVideoFrame] = None

    @property
    def active_spec(self) -> Optional[GstDecoderSpec]:
        with self._lock:
            return self._active_spec

    @property
    def active_codec(self) -> Optional[str]:
        with self._lock:
            return self._active_codec

    @property
    def awaiting_keyframe(self) -> bool:
        with self._lock:
            return self._awaiting_keyframe

    def _ensure_gst(self) -> Any:
        if self._gst is None:
            import gi  # type: ignore[import-not-found]

            gi.require_version("Gst", "1.0")
            from gi.repository import Gst  # type: ignore[import-not-found]

            self._gst = Gst
        if not self._gst_initialized:
            self._gst.init(None)
            self._gst_initialized = True
        return self._gst

    def _ensure_glib(self) -> Any:
        if self._glib is not None:
            return self._glib
        if self._glib_checked:
            return None
        self._glib_checked = True
        if self._gst_injected:
            return None
        try:
            from gi.repository import GLib  # type: ignore[import-not-found]

            self._glib = GLib
        except Exception:
            self._glib = None
        return self._glib

    def _discover_available_elements(self, gst: Any) -> set[str]:
        available: set[str] = set()
        for name in _GST_CANDIDATE_ELEMENTS:
            if gst.ElementFactory.find(name) is not None:
                available.add(name)
        return available

    def _reset_locked(self) -> None:
        cb_state = self._async_callback_state
        if cb_state is not None:
            cb_state.active = False
        self._async_callback_state = None
        appsink = self._appsink
        handler_id = self._async_signal_handler_id
        self._async_signal_handler_id = None
        self._async_sink_enabled = False
        self._async_decode_failed = False
        self._latest_encoded = None
        pipeline = self._pipeline
        self._pipeline = None
        self._appsrc = None
        self._appsink = None
        self._bus = None
        self._active_codec = None
        self._active_spec = None
        self._awaiting_keyframe = True
        self._frames_decoded_on_pipeline = 0
        if appsink is not None:
            try:
                appsink.set_property("emit-signals", False)
            except Exception:
                pass
            if handler_id is not None:
                disconnect = getattr(appsink, "disconnect", None)
                if callable(disconnect):
                    try:
                        disconnect(handler_id)
                    except Exception:
                        pass
        if pipeline is not None and self._gst is not None:
            try:
                pipeline.set_state(self._gst.State.NULL)
            except Exception:
                pass

    def reset(self) -> None:
        """Tears down the active GStreamer pipeline and waits for the next keyframe."""
        with self._lock:
            self._reset_locked()

    def close(self) -> None:
        """Releases all GStreamer resources and prevents further decoding."""
        with self._lock:
            self._closed = True
            self._reset_locked()

    def _start_pipeline(
        self, codec: str, excluded: Optional[set[str]] = None
    ) -> bool:
        try:
            gst = self._ensure_gst()
        except Exception:
            return False
        self._ensure_glib()

        available = self._discover_available_elements(gst)
        if "appsink" not in available or "capsfilter" not in available:
            return False

        failed = self._failed_decoders.setdefault(codec, set())
        while True:
            skip = failed if excluded is None else (failed | excluded)
            spec = select_gst_decoder_spec(codec, available - skip)
            if spec is None:
                if excluded is None and failed:
                    failed.clear()
                return False

            if self._build_and_play(gst, spec, available):
                self._active_codec = codec
                self._active_spec = spec
                self._frames_decoded_on_pipeline = 0
                return True

            failed.add(spec.decoder)

    def _build_and_play(
        self, gst: Any, spec: GstDecoderSpec, available: set[str]
    ) -> bool:
        pipeline = gst.Pipeline.new(f"quickmote-dec-{spec.codec}")
        if pipeline is None:
            return False

        try:
            appsrc = gst.ElementFactory.make("appsrc", "src")
            parser = gst.ElementFactory.make(spec.parser, "parser")
            decoder = gst.ElementFactory.make(spec.decoder, "decoder")
            capsfilter = gst.ElementFactory.make("capsfilter", "outcaps")
            appsink = gst.ElementFactory.make("appsink", "sink")
            if not all((appsrc, parser, decoder, capsfilter, appsink)):
                return False

            media_type = "h265" if spec.codec == "hevc" else "h264"
            in_caps = gst.Caps.from_string(
                f"video/x-{media_type},stream-format=byte-stream,alignment=au"
            )
            appsrc.set_property("format", gst.Format.TIME)
            appsrc.set_property("is-live", True)
            appsrc.set_property("do-timestamp", True)
            appsrc.set_property("caps", in_caps)

            for prop_name, prop_value in spec.decoder_props.items():
                if decoder.find_property(prop_name) is not None:
                    decoder.set_property(prop_name, prop_value)

            out_caps = gst.Caps.from_string(
                f"video/x-raw,format={self._output_format}"
            )
            capsfilter.set_property("caps", out_caps)

            appsink.set_property("sync", False)
            appsink.set_property("drop", True)
            appsink.set_property("max-buffers", 2)
            appsink.set_property("emit-signals", False)

            chain: list[Any] = [appsrc, parser, decoder]
            if spec.needs_cuda_download:
                cuda_dl = gst.ElementFactory.make("cudadownload", "cudadl")
                if cuda_dl is None:
                    return False
                chain.append(cuda_dl)
            elif spec.needs_vulkan_download:
                vk_dl = gst.ElementFactory.make("vulkandownload", "vkdl")
                if vk_dl is None:
                    return False
                chain.append(vk_dl)

            if spec.needs_videoconvert or self._output_format != "NV12":
                if "videoconvert" not in available:
                    return False
                vc = gst.ElementFactory.make("videoconvert", "vc")
                if vc is None:
                    return False
                chain.append(vc)

            chain.extend((capsfilter, appsink))

            for el in chain:
                pipeline.add(el)
            for prev_el, next_el in zip(chain, chain[1:]):
                if not prev_el.link(next_el):
                    pipeline.set_state(gst.State.NULL)
                    return False

            state_ret = pipeline.set_state(gst.State.PLAYING)
            if state_ret == gst.StateChangeReturn.FAILURE:
                pipeline.set_state(gst.State.NULL)
                return False

            self._pipeline = pipeline
            self._appsrc = appsrc
            self._appsink = appsink
            self._bus = pipeline.get_bus()
            return True
        except Exception:
            try:
                pipeline.set_state(gst.State.NULL)
            except Exception:
                pass
            return False

    def _poll_bus_status(self) -> tuple[bool, bool]:
        """Returns ``(has_fatal_message, is_bus_error)`` from the GStreamer bus."""
        if self._bus is None or self._gst is None:
            return (False, False)
        err_msg = self._bus.pop_filtered(self._gst.MessageType.ERROR)
        if err_msg is not None:
            return (True, True)
        eos_msg = self._bus.pop_filtered(self._gst.MessageType.EOS)
        if eos_msg is not None:
            return (True, False)
        return (False, False)

    def _sample_to_frame(
        self, sample: Any, encoded: EncodedVideoFrame
    ) -> Optional[RenderableFrame]:
        caps = sample.get_caps()
        gst_buffer = sample.get_buffer()
        if caps is None or gst_buffer is None:
            return None

        struct0 = caps.get_structure(0)
        ok_w, width = struct0.get_int("width")
        ok_h, height = struct0.get_int("height")
        if not ok_w or not ok_h or width <= 0 or height <= 0:
            width = encoded.width
            height = encoded.height
        colorimetry: Optional[str] = None
        get_str = getattr(struct0, "get_string", None)
        if callable(get_str):
            raw_colorimetry = get_str("colorimetry")
            if isinstance(raw_colorimetry, str) and raw_colorimetry:
                colorimetry = raw_colorimetry

        glib = self._glib
        mapped, map_info = gst_buffer.map(self._gst.MapFlags.READ)
        if not mapped:
            return None
        try:
            mapped_data = map_info.data
            total_bytes = len(mapped_data)

            if self._output_format == "BGRA":
                expected = width * height * 4
                if total_bytes == expected:
                    if glib is not None:
                        gbytes = _buffer_to_glib_bytes(glib, mapped_data)
                        return _GBytesVideoFrame(
                            sequence=encoded.sequence,
                            width=width,
                            height=height,
                            capture_to_decode_us=encoded.capture_us + encoded.encode_us,
                            bgra=b"",
                            glib_bytes=gbytes,
                        )
                    bgra = bytes(mapped_data)
                elif total_bytes > expected:
                    row_bytes = width * 4
                    stride = total_bytes // height
                    if stride < row_bytes:
                        return None
                    with memoryview(mapped_data) as mv:
                        bgra = b"".join(
                            mv[row * stride : row * stride + row_bytes]
                            for row in range(height)
                        )
                    if glib is not None:
                        gbytes = glib.Bytes.new(bgra)
                        return _GBytesVideoFrame(
                            sequence=encoded.sequence,
                            width=width,
                            height=height,
                            capture_to_decode_us=encoded.capture_us + encoded.encode_us,
                            bgra=b"",
                            glib_bytes=gbytes,
                        )
                else:
                    return None
                return VideoFrame(
                    sequence=encoded.sequence,
                    width=width,
                    height=height,
                    capture_to_decode_us=encoded.capture_us + encoded.encode_us,
                    bgra=bgra,
                )

            y_offset, y_stride, uv_stride, uv_offset = _extract_nv12_layout(
                gst_buffer, width, height, total_bytes
            )
            if glib is not None:
                gbytes = _buffer_to_glib_bytes(glib, mapped_data)
                return _GBytesDecodedNv12Frame(
                    sequence=encoded.sequence,
                    width=width,
                    height=height,
                    y_stride=y_stride,
                    uv_stride=uv_stride,
                    uv_offset=uv_offset,
                    data=b"",
                    y_offset=y_offset,
                    colorimetry=colorimetry,
                    glib_bytes=gbytes,
                )
            raw = bytes(mapped_data)
        finally:
            gst_buffer.unmap(map_info)

        return DecodedNv12Frame(
            sequence=encoded.sequence,
            width=width,
            height=height,
            y_stride=y_stride,
            uv_stride=uv_stride,
            uv_offset=uv_offset,
            data=raw,
            y_offset=y_offset,
            colorimetry=colorimetry,
        )

    def _enable_async_sink_locked(self) -> bool:
        """Switches ``appsink`` to callback-driven ``new-sample`` delivery after warmup."""
        if (
            self._async_sink_enabled
            or self._on_frame is None
            or self._appsink is None
            or self._gst is None
        ):
            return self._async_sink_enabled

        connect = getattr(self._appsink, "connect", None)
        if not callable(connect):
            return False

        gst = self._gst
        on_frame = self._on_frame
        cb_state = _AsyncCallbackState()

        def _on_new_sample(sink: Any) -> Any:
            if not cb_state.active:
                return gst.FlowReturn.OK
            try:
                sample = sink.emit("try-pull-sample", 0)
                if sample is None:
                    return gst.FlowReturn.OK
                while True:
                    newer = sink.emit("try-pull-sample", 0)
                    if newer is None:
                        break
                    sample = newer
                if not cb_state.active:
                    return gst.FlowReturn.OK
                encoded = self._latest_encoded
                if encoded is None:
                    return gst.FlowReturn.OK
                decoded = self._sample_to_frame(sample, encoded)
                if decoded is None:
                    if cb_state.active:
                        self._async_decode_failed = True
                    return gst.FlowReturn.OK
                if cb_state.active:
                    on_frame(decoded)
            except Exception:
                if cb_state.active:
                    self._async_decode_failed = True
            return gst.FlowReturn.OK

        # Drain any sample queued between warmup completion and enabling signals before
        # turning on async emission, avoiding a concurrent pull race with the streaming thread.
        queued_sample = self._appsink.emit("try-pull-sample", 0)
        if queued_sample is not None:
            while True:
                newer = self._appsink.emit("try-pull-sample", 0)
                if newer is None:
                    break
                queued_sample = newer
            encoded = self._latest_encoded
            if encoded is not None:
                decoded = self._sample_to_frame(queued_sample, encoded)
                if decoded is not None:
                    on_frame(decoded)

        handler_id: Optional[int] = None
        try:
            handler_id = connect("new-sample", _on_new_sample)
            self._appsink.set_property("emit-signals", True)
        except Exception:
            cb_state.active = False
            if handler_id is not None:
                disconnect = getattr(self._appsink, "disconnect", None)
                if callable(disconnect):
                    try:
                        disconnect(handler_id)
                    except Exception:
                        pass
            return False

        self._async_callback_state = cb_state
        self._async_signal_handler_id = handler_id
        self._async_sink_enabled = True
        return True

    def decode(self, frame: EncodedVideoFrame) -> Optional[RenderableFrame]:
        """Pushes one ``EncodedVideoFrame`` and returns the latest decoded frame if ready."""
        with self._lock:
            if self._closed:
                return None
            if self._async_decode_failed:
                self._reset_locked()
            codec = frame.codec
            if self._active_codec is not None and self._active_codec != codec:
                self._reset_locked()

            if self._awaiting_keyframe:
                if not frame.is_keyframe:
                    return None
                if self._pipeline is None and not self._start_pipeline(codec):
                    return None

            if self._pipeline is None or self._appsrc is None or self._appsink is None:
                self._awaiting_keyframe = True
                return None

            return self._push_and_pull(
                frame, allow_fallback=frame.is_keyframe, tried_decoders=set()
            )

    def _push_and_pull(
        self,
        frame: EncodedVideoFrame,
        allow_fallback: bool,
        tried_decoders: Optional[set[str]] = None,
    ) -> Optional[RenderableFrame]:
        gst = self._gst
        assert gst is not None
        assert self._appsrc is not None
        assert self._appsink is not None

        if tried_decoders is None:
            tried_decoders = set()

        if (
            self._frames_decoded_on_pipeline > 0
            and self._on_frame is not None
            and not self._async_sink_enabled
        ):
            self._enable_async_sink_locked()

        self._latest_encoded = frame
        buf = gst.Buffer.new_wrapped(frame.payload)
        flow = self._appsrc.emit("push-buffer", buf)
        bus_fatal, is_bus_error = self._poll_bus_status()
        if flow != gst.FlowReturn.OK or bus_fatal:
            return self._handle_decode_failure(
                frame,
                allow_fallback,
                permanent_failure=is_bus_error,
                tried_decoders=tried_decoders,
            )

        if self._async_sink_enabled:
            return None

        if self._frames_decoded_on_pipeline == 0:
            timeout_ns = _WARMUP_PULL_TIMEOUT_NS
        elif frame.is_keyframe:
            timeout_ns = _POST_WARMUP_KEYFRAME_PULL_TIMEOUT_NS
        else:
            timeout_ns = _POST_WARMUP_DELTA_PULL_TIMEOUT_NS
        sample = self._appsink.emit("try-pull-sample", timeout_ns)
        bus_fatal, is_bus_error = self._poll_bus_status()
        if bus_fatal:
            return self._handle_decode_failure(
                frame,
                allow_fallback,
                permanent_failure=is_bus_error,
                tried_decoders=tried_decoders,
            )

        if sample is None:
            if self._frames_decoded_on_pipeline == 0 and allow_fallback:
                return self._handle_decode_failure(
                    frame,
                    allow_fallback=True,
                    permanent_failure=False,
                    tried_decoders=tried_decoders,
                )
            return None

        # Drain any queued frames so the viewer always presents the newest decoded image.
        while True:
            newer = self._appsink.emit("try-pull-sample", 0)
            if newer is None:
                break
            sample = newer

        decoded = self._sample_to_frame(sample, frame)
        if decoded is None:
            self._reset_locked()
            return None

        self._awaiting_keyframe = False
        self._frames_decoded_on_pipeline += 1
        return decoded

    def _handle_decode_failure(
        self,
        frame: EncodedVideoFrame,
        allow_fallback: bool,
        permanent_failure: bool = False,
        tried_decoders: Optional[set[str]] = None,
    ) -> Optional[RenderableFrame]:
        if tried_decoders is None:
            tried_decoders = set()
        can_fallback = (
            allow_fallback
            and self._frames_decoded_on_pipeline == 0
            and self._active_spec is not None
        )
        if self._active_spec is not None:
            tried_decoders.add(self._active_spec.decoder)
            if can_fallback and permanent_failure:
                self._failed_decoders.setdefault(frame.codec, set()).add(
                    self._active_spec.decoder
                )
        self._reset_locked()
        if can_fallback:
            if self._start_pipeline(frame.codec, excluded=tried_decoders):
                return self._push_and_pull(
                    frame, allow_fallback=True, tried_decoders=tried_decoders
                )
            failed = self._failed_decoders.setdefault(frame.codec, set())
            if self._gst is not None:
                available = self._discover_available_elements(self._gst)
                if select_gst_decoder_spec(frame.codec, available - failed) is None:
                    failed.clear()
        return None


_GST_QUEUE_LEAK_DOWNSTREAM = 2
_GST_AUDIO_MAX_QUEUE_BUFFERS = 8
_GST_AUDIO_MAX_QUEUE_TIME_NS = 120_000_000  # ~120 ms bounded playout buffer
_GST_AUDIO_DEFAULT_SINKS: tuple[str, ...] = (
    "autoaudiosink",
    "pulsesink",
    "pipewiresink",
)


def _set_gst_property_if_supported(
    element: Any, prop_name: str, value: Any
) -> bool:
    """Sets a GStreamer element property when supported without raising."""
    find_prop = getattr(element, "find_property", None)
    if callable(find_prop) and find_prop(prop_name) is None:
        return False
    try:
        element.set_property(prop_name, value)
        return True
    except Exception:
        return False


class GstAudioPlayer:
    """Thread-safe in-process GStreamer Opus audio player for ``QM2A`` packets.

    Lazily initializes its GStreamer pipeline on the first valid Opus ``AudioPacket``
    so sessions without audio allocate zero audio resources. Safe to call ``push()``
    from the stdin reader thread and ``set_muted()`` / ``stop()`` from the GTK main
    thread. Gracefully degrades to a silent no-op (logging once to stderr) if
    GStreamer, ``opusdec``, or audio output plugins are unavailable.
    """

    def __init__(
        self,
        *,
        gst_module: Any = None,
        sink_factory: Optional[Union[str, Callable[..., Any]]] = None,
        err_stream: Optional[TextIO] = None,
    ) -> None:
        self._lock = threading.Lock()
        self._gst = gst_module
        self._gst_initialized = False
        self._sink_factory = sink_factory
        self._err_stream = err_stream
        self._pipeline: Any = None
        self._appsrc: Any = None
        self._volume: Any = None
        self._sink: Any = None
        self._bus: Any = None
        self._active_format: Optional[tuple[int, int]] = None
        self._muted: bool = False
        self._stopped: bool = False
        self._disabled: bool = False
        self._logged_failure: bool = False

    @property
    def is_muted(self) -> bool:
        with self._lock:
            return self._muted

    @property
    def is_active(self) -> bool:
        with self._lock:
            return (
                self._pipeline is not None
                and not self._stopped
                and not self._disabled
            )

    @property
    def active_format(self) -> Optional[tuple[int, int]]:
        with self._lock:
            return self._active_format

    @property
    def pipeline(self) -> Any:
        with self._lock:
            return self._pipeline

    @property
    def sink(self) -> Any:
        with self._lock:
            return self._sink

    def set_muted(self, muted: bool) -> bool:
        """Mutes or unmutes playback immediately, persisting across pipeline rebuilds."""
        muted_bool = bool(muted)
        with self._lock:
            self._muted = muted_bool
            if self._volume is not None:
                _set_gst_property_if_supported(self._volume, "mute", muted_bool)
            return self._muted

    def _log_once_locked(self, message: str) -> None:
        if self._logged_failure:
            return
        self._logged_failure = True
        stream = sys.stderr if self._err_stream is None else self._err_stream
        try:
            stream.write(f"Quickmote audio disabled: {message}\n")
            stream.flush()
        except Exception:
            pass

    def _ensure_gst_locked(self) -> Any:
        if self._gst is None:
            import gi  # type: ignore[import-not-found]

            gi.require_version("Gst", "1.0")
            from gi.repository import Gst  # type: ignore[import-not-found]

            try:
                gi.require_version("GstApp", "1.0")
                from gi.repository import GstApp  # noqa: F401  # type: ignore[import-not-found]
            except Exception:
                pass

            self._gst = Gst
        if not self._gst_initialized:
            self._gst.init(None)
            self._gst_initialized = True
        return self._gst

    def _teardown_pipeline_locked(self, *, send_eos: bool) -> None:
        appsrc = self._appsrc
        pipeline = self._pipeline
        self._pipeline = None
        self._appsrc = None
        self._volume = None
        self._sink = None
        self._bus = None
        self._active_format = None
        if send_eos and appsrc is not None:
            try:
                appsrc.emit("end-of-stream")
            except Exception:
                pass
        if pipeline is not None and self._gst is not None:
            try:
                pipeline.set_state(self._gst.State.NULL)
            except Exception:
                pass

    def _disable_locked(self, reason: str) -> None:
        self._teardown_pipeline_locked(send_eos=False)
        self._disabled = True
        self._log_once_locked(reason)

    def _poll_bus_error_locked(self) -> Optional[str]:
        if self._bus is None or self._gst is None:
            return None
        try:
            msg = self._bus.pop_filtered(self._gst.MessageType.ERROR)
        except Exception:
            return None
        if msg is None:
            return None
        parse_error = getattr(msg, "parse_error", None)
        if callable(parse_error):
            try:
                err, debug = parse_error()
                return f"{err} ({debug})" if debug else str(err)
            except Exception:
                pass
        return "GStreamer audio bus error"

    def _make_custom_sink_locked(self, gst: Any) -> Any:
        factory = self._sink_factory
        if isinstance(factory, str):
            return gst.ElementFactory.make(factory, "audiosink")
        if callable(factory):
            try:
                return factory(gst)
            except TypeError:
                return factory()
        return None

    def _configure_sink_sync(self, sink: Any) -> None:
        if _set_gst_property_if_supported(sink, "sync", False):
            return
        # autoaudiosink is a GstBin whose child sink is created dynamically.
        connect = getattr(sink, "connect", None)
        if callable(connect):
            try:
                connect(
                    "element-added",
                    lambda _bin, child: _set_gst_property_if_supported(
                        child, "sync", False
                    ),
                )
            except Exception:
                pass

    def _build_and_play_locked(
        self,
        gst: Any,
        caps_str: str,
        sink: Any,
    ) -> bool:
        pipeline = gst.Pipeline.new("quickmote-audio")
        if pipeline is None:
            return False

        try:
            appsrc = gst.ElementFactory.make("appsrc", "audiosrc")
            queue = gst.ElementFactory.make("queue", "audioqueue")
            opusdec = gst.ElementFactory.make("opusdec", "opusdec")
            audioconvert = gst.ElementFactory.make("audioconvert", "audioconvert")
            audioresample = gst.ElementFactory.make("audioresample", "audioresample")
            volume = gst.ElementFactory.make("volume", "audiovol")
            if not all(
                (appsrc, queue, opusdec, audioconvert, audioresample, volume, sink)
            ):
                return False

            caps = gst.Caps.from_string(caps_str)
            appsrc.set_property("is-live", True)
            appsrc.set_property("format", gst.Format.TIME)
            appsrc.set_property("do-timestamp", True)
            appsrc.set_property("caps", caps)

            _set_gst_property_if_supported(
                queue, "max-size-buffers", _GST_AUDIO_MAX_QUEUE_BUFFERS
            )
            _set_gst_property_if_supported(queue, "max-size-bytes", 0)
            _set_gst_property_if_supported(
                queue, "max-size-time", _GST_AUDIO_MAX_QUEUE_TIME_NS
            )
            _set_gst_property_if_supported(
                queue, "leaky", _GST_QUEUE_LEAK_DOWNSTREAM
            )

            _set_gst_property_if_supported(opusdec, "plc", True)
            _set_gst_property_if_supported(opusdec, "use-inband-fec", True)

            _set_gst_property_if_supported(volume, "mute", self._muted)
            self._configure_sink_sync(sink)

            chain = [
                appsrc,
                queue,
                opusdec,
                audioconvert,
                audioresample,
                volume,
                sink,
            ]
            for el in chain:
                pipeline.add(el)
            for prev_el, next_el in zip(chain, chain[1:]):
                if not prev_el.link(next_el):
                    pipeline.set_state(gst.State.NULL)
                    return False

            state_ret = pipeline.set_state(gst.State.PLAYING)
            if state_ret == gst.StateChangeReturn.FAILURE:
                pipeline.set_state(gst.State.NULL)
                return False

            bus = pipeline.get_bus()
            if bus is not None:
                try:
                    err_msg = bus.pop_filtered(gst.MessageType.ERROR)
                except Exception:
                    err_msg = None
                if err_msg is not None:
                    pipeline.set_state(gst.State.NULL)
                    return False

            self._pipeline = pipeline
            self._appsrc = appsrc
            self._volume = volume
            self._sink = sink
            self._bus = bus
            return True
        except Exception:
            try:
                pipeline.set_state(gst.State.NULL)
            except Exception:
                pass
            return False

    def _start_pipeline_locked(
        self, caps_str: str, fmt: tuple[int, int]
    ) -> bool:
        try:
            gst = self._ensure_gst_locked()
        except Exception as exc:
            self._disable_locked(f"GStreamer unavailable ({exc})")
            return False

        required = (
            "appsrc",
            "queue",
            "opusdec",
            "audioconvert",
            "audioresample",
            "volume",
        )
        for name in required:
            if gst.ElementFactory.find(name) is None:
                self._disable_locked(f"missing required GStreamer plugin '{name}'")
                return False

        if self._sink_factory is not None:
            try:
                custom_sink = self._make_custom_sink_locked(gst)
            except Exception as exc:
                self._disable_locked(f"custom audio sink creation failed ({exc})")
                return False
            if custom_sink is not None and self._build_and_play_locked(
                gst, caps_str, custom_sink
            ):
                self._active_format = fmt
                return True
            self._disable_locked("failed to start custom GStreamer audio sink")
            return False

        for sink_name in _GST_AUDIO_DEFAULT_SINKS:
            if gst.ElementFactory.find(sink_name) is None:
                continue
            sink = gst.ElementFactory.make(sink_name, "audiosink")
            if sink is None:
                continue
            if self._build_and_play_locked(gst, caps_str, sink):
                self._active_format = fmt
                return True

        self._disable_locked(
            "no working GStreamer audio sink available "
            f"(tried {', '.join(_GST_AUDIO_DEFAULT_SINKS)})"
        )
        return False

    def push(self, packet: AudioPacket) -> bool:
        """Pushes one ``QM2A`` Opus audio packet to the GStreamer pipeline."""
        if not isinstance(packet, AudioPacket):
            return False
        if packet.codec != PIPE_AUDIO_CODEC_OPUS or not packet.payload:
            return False
        try:
            caps_str = build_audio_playback_caps(
                packet.sample_rate_hz, packet.channels
            )
        except ValueError:
            return False

        fmt = (packet.sample_rate_hz, packet.channels)
        with self._lock:
            if self._stopped or self._disabled:
                return False
            if self._pipeline is None or self._active_format != fmt:
                self._teardown_pipeline_locked(send_eos=False)
                if not self._start_pipeline_locked(caps_str, fmt):
                    return False

            if self._appsrc is None or self._gst is None:
                return False

            bus_err = self._poll_bus_error_locked()
            if bus_err is not None:
                self._disable_locked(bus_err)
                return False

            try:
                buf = self._gst.Buffer.new_wrapped(packet.payload)
                flow = self._appsrc.emit("push-buffer", buf)
            except Exception as exc:
                self._disable_locked(f"failed to push audio buffer ({exc})")
                return False

            if flow != self._gst.FlowReturn.OK:
                self._disable_locked(f"audio appsrc push-buffer failed ({flow})")
                return False

            bus_err = self._poll_bus_error_locked()
            if bus_err is not None:
                self._disable_locked(bus_err)
                return False

            return True

    def stop(self) -> None:
        """Idempotently tears down the audio pipeline and releases resources."""
        with self._lock:
            self._stopped = True
            self._teardown_pipeline_locked(send_eos=True)


def load_gtk_or_report(
    importer: Callable[[str], Any] = importlib.import_module,
    err_stream: TextIO = sys.stderr,
) -> Any:
    """Imports GTK4/GDK4/GLib/Gio or prints installation guidance and returns exit code 2."""
    try:
        gi = importer("gi")
        gi.require_version("Gtk", "4.0")
        gi.require_version("Gdk", "4.0")
        # PyGObject exposes typelibs via DynamicImporter on `gi.repository.<Namespace>`;
        # importing `gi.repository` alone does not populate `repo.Gtk` attributes.
        gtk = importer("gi.repository.Gtk")
        gdk = importer("gi.repository.Gdk")
        glib = importer("gi.repository.GLib")
        gio = importer("gi.repository.Gio")
        return (gtk, gdk, glib, gio)
    except (ImportError, ValueError, AttributeError) as exc:
        err_stream.write(f"Error: {exc}\n{GTK_INSTALL_HINT}")
        err_stream.flush()
        return 2


def create_blank_cursor(gdk_module: Any, glib_module: Any) -> Any:
    """Creates an invisible cursor preferring native Wayland/X11 ``"none"`` with 1x1 fallback."""
    tex = gdk_module.MemoryTexture.new(
        1,
        1,
        gdk_module.MemoryFormat.B8G8R8A8,
        glib_module.Bytes.new(b"\x00\x00\x00\x00"),
        4,
    )
    fallback = gdk_module.Cursor.new_from_texture(tex, 0, 0, None)
    new_from_name = getattr(gdk_module.Cursor, "new_from_name", None)
    if callable(new_from_name):
        try:
            named = new_from_name("none", fallback)
            if named is not None:
                return named
        except Exception:
            pass
    return fallback


class EarlyPipeReader:
    """Drain stdin while GTK and the first GStreamer pipeline are starting.

    Preserve the compressed stream in order, including delta frames, audio and
    telemetry. Backpressure resumes at 128 chunks (at most 8 MiB queued).
    """

    def __init__(self, fd: int) -> None:
        self._chunks: queue.Queue[Union[bytes, OSError]] = queue.Queue(maxsize=128)
        self._remaining = b""
        self._eof = False
        self._closed = threading.Event()
        self._thread = threading.Thread(
            target=self._pump, args=(fd,), name="quickmote-pipe-pump", daemon=True
        )
        self._thread.start()

    def close(self) -> None:
        self._closed.set()
        try:
            self._chunks.put_nowait(b"")
        except queue.Full:
            pass
        self._thread.join(timeout=1.0)

    def _pump(self, fd: int) -> None:
        # Bound shutdown time even if the CLI keeps stdin open or the decoder
        # has already stopped consuming. Never hold a BufferedReader lock.
        poller = select.poll()
        poller.register(fd, select.POLLIN)
        while not self._closed.is_set():
            try:
                if not poller.poll(100):
                    continue
                chunk = os.read(fd, 65536)
            except OSError as exc:
                chunk = exc
            while not self._closed.is_set():
                try:
                    self._chunks.put(chunk, timeout=0.1)
                    break
                except queue.Full:
                    continue
            if not chunk or isinstance(chunk, OSError):
                return

    def read(self, count: int) -> bytes:
        """Return at most count bytes. PipeProtocolDecoder handles short reads."""
        if self._closed.is_set() or self._eof or count == 0:
            return b""
        if not self._remaining:
            while not self._closed.is_set():
                try:
                    chunk = self._chunks.get(timeout=0.1)
                    break
                except queue.Empty:
                    continue
            else:
                self._eof = True
                return b""
            if self._closed.is_set():
                self._eof = True
                return b""
            if isinstance(chunk, OSError):
                self._eof = True
                raise chunk
            self._remaining = chunk
            self._eof = not chunk
        data, self._remaining = self._remaining[:count], self._remaining[count:]
        return data


def _create_input_output_stream() -> Any:
    """Returns a raw-fd writer for stdout so daemon threads skip BufferedWriter."""
    try:
        fd = sys.stdout.fileno()
    except (AttributeError, OSError, io.UnsupportedOperation):
        return sys.stdout.buffer
    return RawFdPipeWriter(fd)


def _create_gtk_viewer(config: ViewerConfig, stream: Optional[EarlyPipeReader] = None) -> Any:
    apply_default_gsk_renderer()
    loaded = load_gtk_or_report()
    if isinstance(loaded, int):
        return loaded
    Gtk, Gdk, GLib, Gio = loaded

    loc = Localization.for_language(config.lang)
    shortcuts = LocalShortcutMatcher()
    mailbox = LatestFrameMailbox()
    touchpad_synth = TouchpadGestureSynthesizer()
    input_writer = (
        InputPipeWriter(_create_input_output_stream()) if config.enable_input else None
    )
    nv12_supported = gdk_supports_nv12(Gdk)

    class QuickmoteLinuxViewerApp:
        """Native GTK4 viewer window with native title bar, HUD, and QM3 input capture."""

        def __init__(self) -> None:
            self._app = Gtk.Application(
                application_id="dev.quickmote.LinuxViewer",
                flags=Gio.ApplicationFlags.NON_UNIQUE,
            )
            self._app.connect("activate", self._on_activate)

            self._window: Any = None
            self._picture: Any = None
            self._status_label: Any = None
            self._reconnect_box: Any = None
            self._reconnect_label: Any = None
            self._reconnect_cancel_btn: Any = None
            self._game_mode_hint_label: Any = None
            self._game_mode_btn: Any = None
            self._device_badge_label: Any = None
            self._touchpad_notice_box: Any = None
            self._stream_status: Any = None
            self._stream_dot: Any = None
            self._hud_revealer: Any = None
            self._hud_label: Any = None
            self._fullscreen_btn: Any = None
            self._view_mode_btn: Any = None
            self._zone_box: Any = None
            self._hud_btn: Any = None
            self._mute_btn: Any = None
            self._capture_btn: Any = None

            self._identity = WindowSurfaceIdentity(
                session_id=f"session-{os.getpid()}",
                window_id=config.window_id or f"win-{os.getpid()}",
                generation=1,
                geometry_epoch=0,
                is_app_window=config.app_window,
                device_badge=config.device_badge,
            )
            self._reconnect = ReconnectOverlayState(identity=self._identity)
            self._game_mode = GameModeState(active=config.game_mode)
            self._presentation_clock = PresentationClockTracker()
            has_dmabuf_builder, has_gtk4paintablesink = probe_dmabuf_capabilities(Gdk)
            self._presentation_policy = DmabufPresentationPolicy.prefer_dmabuf_when_available(
                has_dmabuf_builder=has_dmabuf_builder,
                has_gtk4paintablesink=has_gtk4paintablesink,
                has_dmabuf_caps=has_dmabuf_builder,
                supports_memory_nv12=nv12_supported,
            )
            self._touchpad_broker = get_shared_touchpad_broker(
                reader_factory=lambda on_contacts: EvdevTouchpadReader(on_contacts=on_contacts)
            )
            self._touchpad_registered = False

            self._video_width = 0
            self._video_height = 0
            self._last_frame: Optional[RenderableFrame] = None
            self._last_frame_gbytes: Any = None
            self._nv12_color_states: dict[tuple[int, int, int, bool], Any] = {}
            self._gst_decoder: Optional[GstHardwareDecoder] = None
            self._gst_decoder_lock = threading.Lock()
            self._audio_player = GstAudioPlayer()
            self._shutdown_requested = False
            self._viewport = ViewportState(mode=VIEW_MODE_FIT, pan_x=0.5)
            self._user_chose_view_mode = False
            # A wide app should open in full, without desktop edge panning.
            self._auto_view_mode_evaluated = config.app_window
            self._pointer_widget_pos: Optional[tuple[float, float]] = None
            self._edge_pan_source_id: Optional[int] = None
            self._edge_pan_last_ts = 0.0
            self._rendered_frames = 0
            self._latest_telemetry: Optional[TelemetrySnapshot] = None
            self._is_fullscreen = False
            self._hud_visible = False
            self._keyboard_captured = bool(config.enable_input)
            self._pressed_evdev_keys: set[int] = set()
            self._last_pointer_norm: Optional[tuple[int, int]] = None
            self._last_pointer_ts_us = 0
            self._pending_pointer_norm: Optional[tuple[int, int]] = None
            self._pointer_flush_source_id: Optional[int] = None
            self._app_resize_enabled = bool(
                config.app_window and config.app_resize and config.enable_input
            )
            self._fitting_first_frame = False
            self._last_observed_picture_size: Optional[tuple[int, int]] = None
            self._last_app_resize_sent: Optional[tuple[int, int]] = None
            self._app_resize_source_id: Optional[int] = None
            self._pointer_sample_source_id: Optional[int] = None
            self._pointer_changed_us = 0
            self._pressed_mouse_buttons: set[str] = set()
            self._local_cursor_hidden = False
            self._blank_cursor: Any = None
            self._shortcuts_inhibited = False
            self._evdev_touchpad: Optional[EvdevTouchpadReader] = None
            self._gesture_group: Any = None
            self._gesture_controllers: list[Any] = []
            self._capture_gestures = False
            self._touchpad_status: Optional[TouchpadCaptureStatus] = (
                TouchpadCaptureStatus(mode="disabled") if config.enable_input else None
            )
            self._legacy_pinch_active = False
            self._last_multi_gesture_ts = 0.0
            self._drain_scheduled = False
            self._drain_lock = threading.Lock()
            self._reader_started = False
            self._reader_thread: Optional[threading.Thread] = None
            self._explicit_detach = False
            self._stream_ended = False
            self._clipboard: Optional[ViewerClipboard] = None

        def run(self) -> int:
            try:
                return int(self._app.run([]))
            finally:
                if self._clipboard is not None:
                    self._clipboard.close()
                self._stop_pointer_timers()
                if self._touchpad_registered:
                    self._touchpad_broker.unregister_window(self._identity.window_id)
                    self._touchpad_registered = False
                if self._evdev_touchpad is not None:
                    self._evdev_touchpad.stop()
                    self._evdev_touchpad = None
                with self._gst_decoder_lock:
                    self._shutdown_requested = True
                    decoder = self._gst_decoder
                if stream is not None:
                    stream.close()
                if self._reader_thread is not None and self._reader_thread.is_alive():
                    self._reader_thread.join(timeout=1.5)
                self._audio_player.stop()
                if decoder is not None:
                    decoder.close()
                if input_writer is not None:
                    input_writer.close(timeout=1.0)

        def _install_css(self) -> None:
            css = b"""
            window.quickmote-window {
                background-color: #0b0d12;
            }
            .quickmote-window .session-status {
                margin-right: 8px;
                font-size: 12px;
            }
            .quickmote-window .session-dot {
                min-width: 7px;
                min-height: 7px;
                background-color: #e8a015;
                border-radius: 50%;
            }
            .quickmote-window .session-dot.streaming { background-color: #18ae78; }
            .quickmote-window headerbar button.active { color: @theme_selected_bg_color; }
            .quickmote-hud {
                background-color: rgba(14, 18, 26, 0.88);
                color: #e9eef7;
                border-radius: 10px;
                padding: 12px 14px;
                margin: 14px;
                font-family: monospace;
                font-size: 12px;
            }
            .quickmote-status {
                color: #dbe3f0;
                background-color: rgba(14, 18, 26, 0.78);
                border-radius: 8px;
                padding: 10px 16px;
                font-size: 14px;
            }
            .quickmote-touchpad-notice {
                color: #f7e6c4;
                background-color: rgba(34, 24, 12, 0.90);
                border: 1px solid rgba(232, 160, 21, 0.45);
                border-radius: 8px;
                padding: 8px 12px;
                margin: 12px;
                font-size: 12px;
            }
            .quickmote-reconnect-banner {
                color: #f1f5fb;
                background-color: rgba(14, 18, 26, 0.92);
                border: 1px solid rgba(255, 255, 255, 0.16);
                border-radius: 10px;
                padding: 12px 18px;
                font-size: 14px;
            }
            .quickmote-device-badge {
                color: #dbe3f0;
                background-color: rgba(255, 255, 255, 0.10);
                border-radius: 6px;
                padding: 2px 8px;
                font-size: 11px;
                margin-right: 6px;
            }
            .quickmote-gamemode-hint {
                color: #e9eef7;
                background-color: rgba(14, 18, 26, 0.85);
                border-radius: 8px;
                padding: 6px 12px;
                margin: 10px;
                font-size: 12px;
            }
            """
            provider = Gtk.CssProvider()
            if hasattr(provider, "load_from_string"):
                provider.load_from_string(css.decode())
            else:
                provider.load_from_data(css)
            display = Gdk.Display.get_default()
            if display is not None:
                Gtk.StyleContext.add_provider_for_display(
                    display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
                )

        def _on_activate(self, _app: Any) -> None:
            self._install_css()

            window = Gtk.ApplicationWindow(application=self._app)
            window.set_title(config.resolved_title())
            window.set_titlebar(self._session_header())
            window.set_default_size(1280, 720)
            window.add_css_class("quickmote-window")
            window.connect("notify::is-active", self._on_window_active_changed)
            window.connect("notify::fullscreened", self._on_window_fullscreened_changed)
            window.connect("notify::default-width", self._on_window_geometry_changed)
            window.connect("notify::default-height", self._on_window_geometry_changed)
            window.connect("notify::maximized", self._on_window_geometry_changed)
            window.connect("map", self._on_window_mapped)
            window.connect("close-request", self._on_close_request)
            self._window = window

            overlay = Gtk.Overlay()
            window.set_child(overlay)

            picture = Gtk.Picture()
            picture.set_can_shrink(True)
            picture.set_hexpand(True)
            picture.set_vexpand(True)
            if hasattr(picture, "set_content_fit"):
                picture.set_content_fit(Gtk.ContentFit.CONTAIN)
            overlay.set_child(picture)
            self._picture = picture

            # Centered waiting/status banner
            status_label = Gtk.Label(label=loc.waiting_for_video_stream)
            status_label.set_halign(Gtk.Align.CENTER)
            status_label.set_valign(Gtk.Align.CENTER)
            status_label.add_css_class("quickmote-status")
            status_label.set_can_target(False)
            overlay.add_overlay(status_label)
            self._status_label = status_label

            # Cancellable dimmed reconnect banner (hidden while streaming)
            reconnect_box = Gtk.Box(spacing=12)
            reconnect_box.set_halign(Gtk.Align.CENTER)
            reconnect_box.set_valign(Gtk.Align.CENTER)
            reconnect_box.add_css_class("quickmote-reconnect-banner")
            reconnect_box.set_visible(False)
            reconnect_label = Gtk.Label(label=loc.reconnecting_banner)
            reconnect_box.append(reconnect_label)
            reconnect_cancel_btn = Gtk.Button(
                label=loc.cancel_reconnect, css_classes=["destructive-action"]
            )
            reconnect_cancel_btn.connect("clicked", lambda _: self._cancel_reconnect())
            reconnect_box.append(reconnect_cancel_btn)
            overlay.add_overlay(reconnect_box)
            self._reconnect_box = reconnect_box
            self._reconnect_label = reconnect_label
            self._reconnect_cancel_btn = reconnect_cancel_btn

            # Unobtrusive Game Mode escape hint (hidden unless Game Mode active)
            gm_hint = Gtk.Label(label=loc.game_mode_escape_hint)
            gm_hint.set_halign(Gtk.Align.CENTER)
            gm_hint.set_valign(Gtk.Align.START)
            gm_hint.add_css_class("quickmote-gamemode-hint")
            gm_hint.set_can_target(False)
            gm_hint.set_visible(self._game_mode.active)
            overlay.add_overlay(gm_hint)
            self._game_mode_hint_label = gm_hint

            # Toggleable Diagnostics HUD panel
            hud_label = Gtk.Label(label="")
            hud_label.set_xalign(0.0)
            hud_label.set_selectable(False)
            hud_label.set_wrap(True)
            hud_label.set_max_width_chars(55)
            hud_label.add_css_class("quickmote-hud")
            self._hud_label = hud_label

            hud_revealer = Gtk.Revealer()
            hud_revealer.set_transition_type(Gtk.RevealerTransitionType.CROSSFADE)
            hud_revealer.set_halign(Gtk.Align.START)
            hud_revealer.set_can_target(False)
            hud_revealer.set_valign(Gtk.Align.START)
            hud_revealer.set_reveal_child(False)
            hud_revealer.set_child(hud_label)
            overlay.add_overlay(hud_revealer)
            self._hud_revealer = hud_revealer

            self._refresh_hud()
            self._attach_controllers(picture, window)

            window.present()
            if not config.app_window and self._clipboard is None:
                wayland = window.get_display().__gtype__.name == "GdkWaylandDisplay"
                self._clipboard = ViewerClipboard.from_environment(
                    window.get_clipboard(), GLib, wayland=wayland
                )
                if wayland and self._clipboard is not None:
                    self._clipboard.window_active(window.is_active())
                    observer = Gtk.EventControllerLegacy()
                    observer.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
                    observer.connect("event", self._on_clipboard_event)
                    window.add_controller(observer)
            if config.enable_input:
                self._watch_gesture_preference()
            if not self._reader_started:
                self._reader_started = True
                reader = threading.Thread(
                    target=self._stdin_reader_loop,
                    name="quickmote-stdin-reader",
                    daemon=True,
                )
                self._reader_thread = reader
                reader.start()

        def _fit_app_window(self, picture: Any, _clock: Any) -> bool:
            window = self._window
            if window is None or window.is_maximized() or window.is_fullscreen():
                return False
            width, height = picture.get_width(), picture.get_height()
            if min(width, height, self._video_width, self._video_height) <= 0:
                return True
            # GTK's default size includes client-side decorations. Use the actual
            # allocation so this works with different title bars, themes and scales.
            outer_w, outer_h = window.get_default_size()
            chrome_w, chrome_h = max(0, outer_w - width), max(0, outer_h - height)
            monitor = window.get_display().get_monitor_at_surface(window.get_surface())
            if monitor is not None:
                geometry = monitor.get_geometry()
                width = min(width, int(geometry.width * 0.95) - chrome_w)
                # Portrait windows can be narrower than the header controls. Grow
                # vertically where possible instead of leaving bars on both sides.
                minimum = window.measure(Gtk.Orientation.HORIZONTAL, -1).minimum - chrome_w
                needed = round(minimum * self._video_height / self._video_width)
                height = min(max(height, needed), int(geometry.height * 0.9) - chrome_h)
            scale = min(max(1, width) / self._video_width, max(1, height) / self._video_height)
            self._fitting_first_frame = True
            try:
                window.set_default_size(
                    max(1, round(self._video_width * scale)) + chrome_w,
                    max(1, round(self._video_height * scale)) + chrome_h,
                )
            finally:
                self._fitting_first_frame = False
            return False

        def _on_window_mapped(self, window: Any) -> None:
            if not self._app_resize_enabled:
                return
            surface = window.get_surface()
            if surface is not None:
                surface.connect("layout", self._on_surface_layout)

        def _on_surface_layout(self, _surface: Any, _width: int, _height: int) -> None:
            self._schedule_app_resize()

        def _on_window_geometry_changed(self, *_args: Any) -> None:
            self._schedule_app_resize()

        def _stop_app_resize_timer(self) -> None:
            if self._app_resize_source_id is not None:
                GLib.source_remove(self._app_resize_source_id)
                self._app_resize_source_id = None

        def _schedule_app_resize(self) -> None:
            if (
                not self._app_resize_enabled
                or self._fitting_first_frame
                or self._rendered_frames <= 0
                or self._picture is None
            ):
                return
            w = int(self._picture.get_width())
            h = int(self._picture.get_height())
            if w < 64 or h < 64:
                return
            if self._last_observed_picture_size == (w, h):
                return
            self._last_observed_picture_size = (w, h)
            self._stop_app_resize_timer()
            self._app_resize_source_id = GLib.timeout_add(160, self._flush_app_resize)

        def _flush_app_resize(self) -> bool:
            self._app_resize_source_id = None
            if (
                not self._app_resize_enabled
                or input_writer is None
                or self._picture is None
                or not self._reconnect.can_accept_input()
            ):
                return False
            w = min(65535, max(64, int(self._picture.get_width())))
            h = min(65535, max(64, int(self._picture.get_height())))
            if self._last_app_resize_sent == (w, h):
                return False
            self._last_app_resize_sent = (w, h)
            input_writer.write_packet(
                InputPipeEncoder.encode_app_resize(w, h, monotonic_us())
            )
            return False

        def _session_header(self) -> Any:
            """Keep local controls outside the remote picture, including its top edge."""
            header = Gtk.HeaderBar()
            if config.app_window:
                header.add_css_class("compact-app-header")
            if config.device_badge:
                badge = Gtk.Label(
                    label=config.device_badge, css_classes=["quickmote-device-badge"]
                )
                header.pack_start(badge)
                self._device_badge_label = badge
            controls = Gtk.Box(spacing=4)
            self._stream_dot = Gtk.Box(valign=Gtk.Align.CENTER, css_classes=["session-dot"])
            controls.append(self._stream_dot)
            self._stream_status = Gtk.Label(
                label=loc.waiting_for_video_stream, css_classes=["session-status"]
            )
            if config.app_window:
                from gi.repository import Pango
                self._stream_status.set_ellipsize(Pango.EllipsizeMode.END)
            controls.append(self._stream_status)
            if config.enable_input:
                self._capture_btn = Gtk.Button(
                    icon_name="input-keyboard-symbolic",
                    focusable=False,
                    tooltip_text=loc.release_keyboard,
                    css_classes=["flat", "active"],
                )
                self._capture_btn.connect("clicked", lambda _: self._toggle_keyboard_capture())
                controls.append(self._capture_btn)
            self._mute_btn = Gtk.Button(
                icon_name="audio-volume-high-symbolic",
                focusable=False,
                tooltip_text=loc.mute_audio,
                css_classes=["flat"],
            )
            self._mute_btn.connect("clicked", lambda _: self._toggle_audio_mute())
            controls.append(self._mute_btn)
            self._hud_btn = Gtk.Button(
                icon_name="power-profile-performance-symbolic",
                focusable=False,
                tooltip_text=loc.show_diagnostics,
                css_classes=["flat"],
            )
            self._hud_btn.connect("clicked", lambda _: self._toggle_diagnostics())
            controls.append(self._hud_btn)

            menu = Gtk.MenuButton(
                icon_name="view-more-horizontal-symbolic",
                tooltip_text=(
                    loc.compact_controls_tooltip if config.app_window else loc.session_controls
                ),
            )
            menu.add_css_class("flat")
            popover = Gtk.Popover()
            actions = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
            popover.set_child(actions)
            menu.set_popover(popover)
            controls.append(menu)
            header.pack_end(controls)

            def menu_action(label: str, callback: Callable[[], None]) -> Any:
                button = Gtk.Button(label=label, css_classes=["flat"])

                def clicked(_: Any) -> None:
                    popover.popdown()
                    callback()

                button.connect("clicked", clicked)
                actions.append(button)
                return button

            self._fullscreen_btn = menu_action(loc.fullscreen, self._toggle_fullscreen)
            self._view_mode_btn = menu_action(loc.fit_height, self._toggle_view_mode)
            self._game_mode_btn = menu_action(loc.game_mode_label, self._toggle_game_mode)
            self._zone_box = Gtk.Box(spacing=4, visible=False)
            for zone, label in (
                ("left", loc.zone_left),
                ("center", loc.zone_center),
                ("right", loc.zone_right),
            ):
                button = Gtk.Button(label=label)
                button.connect("clicked", lambda _, value=zone: self._set_pan_zone(value))
                self._zone_box.append(button)
            actions.append(self._zone_box)
            actions.append(
                Gtk.Label(
                    label=loc.shortcut_hint,
                    wrap=True,
                    max_width_chars=32,
                    css_classes=["dim-label", "caption"],
                )
            )
            actions.append(Gtk.Separator())
            disconnect = menu_action(loc.disconnect, self._disconnect)
            disconnect.set_css_classes(["destructive-action"])
            return header

        def _attach_controllers(self, picture: Any, window: Any) -> None:
            # Pointer motion controller (also controls gesture routing)
            motion = Gtk.EventControllerMotion()
            motion.connect("enter", self._on_pointer_enter)
            motion.connect("motion", self._on_pointer_motion)
            motion.connect("leave", self._on_pointer_leave)
            picture.add_controller(motion)

            # Keyboard controller on the top-level window so shortcuts always work
            key_ctrl = Gtk.EventControllerKey()
            key_ctrl.connect("key-pressed", self._on_key_pressed)
            key_ctrl.connect("key-released", self._on_key_released)
            window.add_controller(key_ctrl)

            if config.enable_input:
                click = Gtk.GestureClick()
                click.set_button(0)  # Listen to all mouse buttons (1/2/3/8/9)
                click.connect("pressed", self._on_mouse_pressed)
                click.connect("released", self._on_mouse_released)
                click.connect("cancel", self._on_mouse_cancelled)
                picture.add_controller(click)

                scroll = Gtk.EventControllerScroll.new(
                    Gtk.EventControllerScrollFlags.BOTH_AXES
                )
                scroll.connect("scroll", self._on_scroll)
                picture.add_controller(scroll)

        def _watch_gesture_preference(self) -> None:
            # A reconnect can inherit an outdated launch value. When the desktop
            # publishes its setting, wait for that value before opening the device.
            name, _, path = os.environ.get("QUICKMOTE_DESKTOP_BUS", "").partition("/")
            bus = self._app.get_dbus_connection()
            if bus is None or not name or not path:
                self._set_gesture_capture(os.environ.get("QUICKMOTE_CAPTURE_GESTURES") != "0")
                return
            group = Gio.DBusActionGroup.get(bus, name, "/" + path)
            self._gesture_group = group
            group.connect("action-added::capture-gestures", self._gesture_preference_changed)
            group.connect("action-state-changed::capture-gestures", self._gesture_preference_changed)
            self._gesture_preference_changed(group, "capture-gestures")

        def _gesture_preference_changed(self, group: Any, action: str, *_args: Any) -> None:
            value = group.get_action_state(action)
            if group is self._gesture_group and value is not None and not self._shutdown_requested:
                self._set_gesture_capture(value.get_boolean())

        def _set_gesture_capture(self, enabled: bool) -> None:
            if not config.enable_input or enabled == self._capture_gestures:
                return
            self._capture_gestures = enabled
            overlay = self._picture.get_parent()
            if not enabled:
                if self._touchpad_registered:
                    self._touchpad_broker.unregister_window(self._identity.window_id)
                    self._touchpad_registered = False
                if self._evdev_touchpad is not None:
                    self._evdev_touchpad.stop()
                    self._evdev_touchpad = None
                for controller in self._gesture_controllers:
                    self._picture.remove_controller(controller)
                self._gesture_controllers.clear()
                if self._touchpad_notice_box is not None:
                    overlay.remove_overlay(self._touchpad_notice_box)
                    self._touchpad_notice_box = None
                self._legacy_pinch_active = False
                self._last_multi_gesture_ts = 0.0
                touchpad_synth.reset()
                if input_writer is not None:
                    input_writer.write_packet(InputPipeEncoder.encode_touchpad_frame([], monotonic_us()))
                self._touchpad_status = TouchpadCaptureStatus(mode="disabled")
            else:
                # Native GTK4 2-finger pinch-to-zoom -> QM3T (CAPTURE phase prevents scroll controller from stealing pinch)
                zoom = Gtk.GestureZoom()
                zoom.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
                zoom.connect("begin", self._on_zoom_begin)
                zoom.connect("scale-changed", self._on_zoom_scale_changed)
                zoom.connect("end", self._on_zoom_end)
                zoom.connect("cancel", self._on_zoom_end)
                self._picture.add_controller(zoom)

                # Native Wayland/X11 3/4-finger swipe & 2-finger pinch -> QM3T in CAPTURE phase
                # Note: PyGObject marshals Gtk.EventControllerLegacy::event's GdkEvent arg as
                # None on some GTK4 builds, so _on_legacy_event reads ctrl.get_current_event().
                legacy = Gtk.EventControllerLegacy()
                legacy.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
                legacy.connect("event", self._on_legacy_event)
                self._picture.add_controller(legacy)
                self._gesture_controllers = [zoom, legacy]

                status = self._touchpad_broker.register_window(
                    self._identity.window_id, self._emit_touchpad_contacts
                )
                self._touchpad_registered = True
                self._touchpad_status = status
                if self._touchpad_broker.active:
                    self._sync_evdev_touchpad()
                elif (
                    self._touchpad_status is not None
                    and self._touchpad_status.mode == "permission-denied"
                ):
                    notice = Gtk.Box(spacing=8)
                    notice.set_halign(Gtk.Align.CENTER)
                    notice.set_valign(Gtk.Align.END)
                    notice.add_css_class("quickmote-touchpad-notice")
                    notice_label = Gtk.Label(
                        label=f"{loc.trackpad_gestures}: "
                        f"{format_touchpad_gesture_status(self._touchpad_status, loc.language)}"
                    )
                    notice_label.set_wrap(True)
                    notice_label.set_max_width_chars(80)
                    notice.append(notice_label)
                    dismiss_btn = Gtk.Button(
                        icon_name="window-close-symbolic",
                        focusable=False,
                        css_classes=["flat"],
                    )
                    dismiss_btn.connect("clicked", lambda _: notice.set_visible(False))
                    notice.append(dismiss_btn)
                    overlay.add_overlay(notice)
                    self._touchpad_notice_box = notice
            self._refresh_hud()

        def _schedule_drain(self) -> None:
            with self._drain_lock:
                if self._drain_scheduled:
                    return
                self._drain_scheduled = True
            GLib.idle_add(self._drain_mailbox)

        def _enqueue_decoded_frame(self, frame: RenderableFrame) -> None:
            mailbox.put_frame(frame)
            self._schedule_drain()

        def _stdin_reader_loop(self) -> None:
            source = stream if stream is not None else sys.stdin.buffer
            gst_decoder: Optional[GstHardwareDecoder] = None
            try:
                while not self._shutdown_requested:
                    packet = PipeProtocolDecoder.read_next_packet(source)
                    if self._shutdown_requested:
                        return
                    if packet is None or isinstance(packet, EndOfStream):
                        self._audio_player.stop()
                        mailbox.mark_ended()
                        self._schedule_drain()
                        return
                    if isinstance(packet, VideoFrame):
                        self._enqueue_decoded_frame(packet)
                    elif isinstance(packet, EncodedVideoFrame):
                        if gst_decoder is None:
                            with self._gst_decoder_lock:
                                if self._shutdown_requested:
                                    return
                                gst_decoder = GstHardwareDecoder(
                                    output_format="NV12" if nv12_supported else "BGRA",
                                    glib_module=GLib,
                                    on_frame=self._enqueue_decoded_frame,
                                )
                                self._gst_decoder = gst_decoder
                        decoded = gst_decoder.decode(packet)
                        if decoded is not None:
                            self._enqueue_decoded_frame(decoded)
                    elif isinstance(packet, AudioPacket):
                        self._audio_player.push(packet)
                    elif isinstance(packet, TelemetrySnapshot):
                        mailbox.put_telemetry(packet)
                        self._schedule_drain()
            except (PipeProtocolError, OSError) as exc:
                if self._shutdown_requested:
                    return
                self._audio_player.stop()
                mailbox.mark_error(str(exc))
                self._schedule_drain()
            finally:
                self._audio_player.stop()
                if gst_decoder is not None:
                    gst_decoder.close()

        _presented = False

        def _present(self, texture: Any) -> None:
            self._picture.set_paintable(texture)
            frame_clock = self._picture.get_frame_clock() if hasattr(self._picture, "get_frame_clock") else None
            ts_us = monotonic_us()
            refresh_us: Optional[int] = None
            if frame_clock is not None:
                try:
                    get_ft = getattr(frame_clock, "get_frame_time", None)
                    if callable(get_ft):
                        ft = int(get_ft())
                        if ft > 0:
                            ts_us = ft
                    get_refresh = getattr(frame_clock, "get_refresh_info", None)
                    if callable(get_refresh):
                        info = get_refresh(ts_us)
                        if isinstance(info, tuple) and info and int(info[0]) > 0:
                            refresh_us = int(info[0])
                except Exception:
                    pass
            self._presentation_clock.record_presentation(ts_us, refresh_interval_us=refresh_us)
            if not self._presented:
                self._presented = True
                print("QUICKMOTE_CLIENT_EVENT presented", file=sys.stderr, flush=True)

        def _render_current_frame(self) -> None:
            if (
                self._picture is None
                or self._last_frame is None
                or self._last_frame_gbytes is None
                or self._video_width <= 0
                or self._video_height <= 0
            ):
                return
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            src_x, src_y, src_w, src_h = self._viewport.compute_crop(
                view_w, view_h, self._video_width, self._video_height
            )
            if isinstance(self._last_frame, DecodedNv12Frame):
                if not nv12_supported:
                    return
                crop_w, crop_h, y_off, uv_off = nv12_viewport_crop(
                    self._last_frame, src_x, src_y, src_w, src_h
                )
                texture = build_nv12_texture(
                    Gdk,
                    self._last_frame,
                    self._last_frame_gbytes,
                    crop_w,
                    crop_h,
                    y_off,
                    uv_off,
                    color_state_cache=self._nv12_color_states,
                )
                self._present(texture)
                return

            if (
                src_x == 0
                and src_y == 0
                and src_w == self._video_width
                and src_h == self._video_height
            ):
                texture = Gdk.MemoryTexture.new(
                    self._video_width,
                    self._video_height,
                    Gdk.MemoryFormat.B8G8R8A8,
                    self._last_frame_gbytes,
                    self._video_width * 4,
                )
            else:
                start, length, stride = bgra_viewport_slice_bounds(
                    self._video_width, self._video_height, src_x, src_y, src_w, src_h
                )
                sub = GLib.Bytes.new_from_bytes(self._last_frame_gbytes, start, length)
                texture = Gdk.MemoryTexture.new(
                    src_w,
                    src_h,
                    Gdk.MemoryFormat.B8G8R8A8,
                    sub,
                    stride,
                )
            self._present(texture)

        def _sync_view_mode_toolbar(self) -> None:
            is_fit_height = self._viewport.mode == VIEW_MODE_FIT_HEIGHT
            if self._view_mode_btn is not None:
                self._view_mode_btn.set_label(
                    loc.fit_screen if is_fit_height else loc.fit_height
                )
            if self._zone_box is not None:
                self._zone_box.set_visible(is_fit_height)

        def _drain_mailbox(self) -> bool:
            with self._drain_lock:
                self._drain_scheduled = False

            frame, telemetry, ended, error = mailbox.take_pending()

            if frame is not None and self._picture is not None:
                self._video_width = frame.width
                self._video_height = frame.height
                self._last_frame = frame
                self._last_frame_gbytes = resolve_frame_glib_bytes(frame, GLib)
                self._rendered_frames += 1
                if config.app_window and self._rendered_frames == 1:
                    # The first frame can precede allocation of the header and borders.
                    self._picture.add_tick_callback(self._fit_app_window)

                if not self._auto_view_mode_evaluated and not self._user_chose_view_mode:
                    view_w = float(self._picture.get_width())
                    view_h = float(self._picture.get_height())
                    if view_w > 0.0 and view_h > 0.0:
                        self._auto_view_mode_evaluated = True
                        if should_auto_fit_height(
                            frame.width, frame.height, view_w, view_h
                        ):
                            self._viewport.mode = VIEW_MODE_FIT_HEIGHT
                            self._viewport.pan_x = 0.5
                            self._sync_view_mode_toolbar()

                self._render_current_frame()
                self._on_fresh_frame_received()
                if self._status_label is not None and self._status_label.get_visible():
                    self._status_label.set_visible(False)
                    self._stream_status.set_label(loc.connected)
                    self._stream_dot.add_css_class("streaming")

            if telemetry is not None:
                self._latest_telemetry = telemetry
                status_lower = telemetry.status_text.strip().lower()
                if status_lower in ("host_locked", "revoked", "process_exited"):
                    self._handle_terminal_state(status_lower)
                    if self._hud_visible:
                        self._refresh_hud()
                    return False
                if "reconnect" in status_lower:
                    self._enter_dimmed_reconnect(reason=telemetry.status_text)
                    if self._hud_visible:
                        self._refresh_hud()
                    return False

            if frame is not None and not ended and error is None:
                # The first frame, reconnect or a resize may change the hit area
                # even if the pointer has not moved. Unchanged positions coalesce.
                self._sync_pointer()

            if self._hud_visible:
                self._refresh_hud()

            if error is not None:
                if config.app_window:
                    self._enter_dimmed_reconnect(reason=f"{loc.stream_error}: {error}")
                    return False
                self._stream_ended = True
                self._app.quit()
                return False

            if ended:
                # Clean QM2E / stdin EOF closes the pipe permanently; exit cleanly so
                # LinuxWindowSink::finish() never deadlocks waiting for the viewer process.
                self._stream_ended = True
                self._app.quit()
                return False

            return False

        def _on_fresh_frame_received(self) -> None:
            tr = self._reconnect.on_frame_received(
                window_id=self._identity.window_id,
                generation=self._reconnect.identity.generation,
            )
            if tr.cleared_dimming:
                self._sync_evdev_touchpad()
                if self._picture is not None:
                    self._picture.set_opacity(tr.brightness)
                if self._reconnect_box is not None:
                    self._reconnect_box.set_visible(False)
                if self._stream_status is not None:
                    self._stream_status.set_label(loc.connected)
                if self._stream_dot is not None:
                    self._stream_dot.add_css_class("streaming")

        def _enter_dimmed_reconnect(self, reason: Optional[str] = None) -> None:
            tr = self._reconnect.on_disconnect(reason=reason)
            if tr.emit_release_all:
                self._emit_release_all()
            self._sync_pointer()
            self._sync_evdev_touchpad()
            if self._picture is not None:
                self._picture.set_opacity(tr.brightness)
            if self._status_label is not None:
                self._status_label.set_visible(False)
            if self._reconnect_label is not None:
                self._reconnect_label.set_label(reason or loc.reconnecting_banner)
            if self._reconnect_cancel_btn is not None:
                self._reconnect_cancel_btn.set_visible(self._reconnect.retry_allowed)
            if self._reconnect_box is not None:
                self._reconnect_box.set_visible(True)
            if self._stream_status is not None:
                self._stream_status.set_label(loc.reconnecting_banner)
            if self._stream_dot is not None:
                self._stream_dot.remove_css_class("streaming")

        def _handle_terminal_state(self, kind: str) -> None:
            if self._clipboard is not None:
                self._clipboard.close()
            if kind == "host_locked":
                tr = self._reconnect.on_host_locked()
                msg = loc.host_locked_notice
            elif kind == "revoked":
                tr = self._reconnect.on_revoked()
                msg = loc.access_revoked_notice
            elif kind == "process_exited":
                tr = self._reconnect.on_process_exited()
                msg = loc.process_exited_notice
            else:
                tr = self._reconnect.cancel()
                msg = loc.reconnect_cancelled_notice
            if tr.emit_release_all:
                self._emit_release_all()
            self._audio_player.stop()
            self._sync_pointer()
            self._sync_evdev_touchpad()
            if kind in ("host_locked", "revoked"):
                # Redact stale screen contents immediately on host lock or access revocation.
                self._last_frame = None
                self._last_frame_gbytes = None
                if self._picture is not None:
                    self._picture.set_paintable(None)
            if self._picture is not None:
                self._picture.set_opacity(tr.brightness)
            if self._reconnect_label is not None:
                self._reconnect_label.set_label(msg)
            if self._reconnect_cancel_btn is not None:
                self._reconnect_cancel_btn.set_visible(False)
            if self._reconnect_box is not None:
                self._reconnect_box.set_visible(True)

        def _cancel_reconnect(self) -> None:
            self._handle_terminal_state("cancelled")
            self._app.quit()

        def _refresh_hud(self) -> None:
            if self._hud_label is None:
                return
            local_events = input_writer.events_sent if input_writer is not None else 0
            text = format_diagnostics_text(
                self._latest_telemetry,
                loc,
                rendered_frames=self._rendered_frames,
                input_enabled=config.enable_input,
                keyboard_captured=self._keyboard_captured,
                local_input_events=local_events,
                touchpad_status=self._touchpad_status,
            )
            self._hud_label.set_label(text)

        def _pointer_target(
            self, *, release_at: Optional[tuple[float, float]] = None
        ) -> Optional[tuple[int, int]]:
            """Use the same hit test for input and embedded cursor visibility."""
            pos = release_at if release_at is not None else self._pointer_widget_pos
            if (
                input_writer is None
                or self._window is None
                or not self._window.is_active()
                or not self._reconnect.can_accept_input()
                or self._picture is None
                or pos is None
                or self._video_width <= 0
                or self._video_height <= 0
            ):
                return None
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            if view_w <= 0.0 or view_h <= 0.0:
                return None
            return map_view_to_normalized_viewport(
                *pos, view_w, view_h, self._video_width, self._video_height, self._viewport,
                clamp_to_edges=release_at is not None,
            )

        def _stop_edge_pan_timer(self) -> None:
            if self._edge_pan_source_id is not None:
                GLib.source_remove(self._edge_pan_source_id)
                self._edge_pan_source_id = None

        def _ensure_edge_pan_timer(self) -> None:
            if self._edge_pan_source_id is None:
                self._edge_pan_last_ts = time.monotonic()
                self._edge_pan_source_id = GLib.timeout_add(16, self._on_edge_pan_tick)

        def _on_edge_pan_tick(self) -> bool:
            if self._pointer_target() is None or not self._game_mode.allows_hover_controls():
                self._edge_pan_source_id = None
                return False
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            if not self._viewport.can_pan_horizontal(
                view_w, view_h, self._video_width, self._video_height
            ):
                self._edge_pan_source_id = None
                return False

            now = time.monotonic()
            dt_s = min(0.05, max(0.001, now - self._edge_pan_last_ts))
            self._edge_pan_last_ts = now

            if not self._viewport.edge_pan_step(self._pointer_widget_pos[0], view_w, dt_s):
                self._edge_pan_source_id = None
                return False

            self._render_current_frame()
            self._sync_pointer()
            return True

        def _get_blank_cursor(self) -> Any:
            if self._blank_cursor is None:
                self._blank_cursor = create_blank_cursor(Gdk, GLib)
            return self._blank_cursor

        def _sync_pointer(self, *, send: bool = True) -> Optional[tuple[int, int]]:
            mapped = self._pointer_target()
            # Releasing keyboard shortcuts does not release the mouse. Keep the
            # local cursor hidden exactly while the host draws a moving cursor.
            hide = config.hide_local_cursor and mapped is not None
            if self._picture is not None and hide != self._local_cursor_hidden:
                self._picture.set_cursor(self._get_blank_cursor() if hide else None)
                self._local_cursor_hidden = hide

            if mapped is None:
                self._stop_pointer_timers()
                self._last_pointer_norm = None
                self._last_pointer_ts_us = 0
            elif send:
                self._send_pointer_norm(mapped)
            return mapped

        def _sync_system_shortcuts_inhibit(self) -> None:
            if self._window is None:
                return
            surface = self._window.get_surface()
            if surface is None:
                return
            # Wayland's keyboard-shortcuts-inhibit protocol already scopes inhibition to
            # when the surface has focus. Never toggle on `is_active`: GNOME Shell's
            # permission prompt briefly deactivates the window, so restoring on focus loss
            # cancels the prompt and traps the viewer in an inactive cursor-blinking state.
            # Request inhibition only while fullscreen or in Game Mode.
            want_inhibit = (
                config.enable_input
                and self._keyboard_captured
                and (self._is_fullscreen or self._game_mode.active)
            )
            if want_inhibit == self._shortcuts_inhibited:
                return
            try:
                if want_inhibit:
                    inhibit = getattr(surface, "inhibit_system_shortcuts", None)
                    if callable(inhibit):
                        inhibit(None)
                        self._shortcuts_inhibited = True
                else:
                    restore = getattr(surface, "restore_system_shortcuts", None)
                    if callable(restore):
                        restore()
                    self._shortcuts_inhibited = False
            except Exception:
                self._shortcuts_inhibited = False

        def _stop_pointer_flush_timer(self) -> None:
            self._pending_pointer_norm = None
            if self._pointer_flush_source_id is not None:
                GLib.source_remove(self._pointer_flush_source_id)
                self._pointer_flush_source_id = None

        def _flush_pending_pointer(self) -> bool:
            self._pointer_flush_source_id = None
            pending = self._pending_pointer_norm
            self._pending_pointer_norm = None
            if (
                input_writer is None or pending is None or pending == self._last_pointer_norm
                or pending != self._pointer_target()
            ):
                return False
            now_us = monotonic_us()
            self._last_pointer_norm = pending
            self._last_pointer_ts_us = now_us
            input_writer.write_packet(
                InputPipeEncoder.encode_pointer(pending[0], pending[1], now_us)
            )
            return False

        def _send_pointer_norm(self, mapped: tuple[int, int]) -> None:
            if input_writer is None or mapped == self._last_pointer_norm:
                # A -> B -> A within the rate limit must not flush B later.
                self._pending_pointer_norm = None
                return
            now_us = monotonic_us()
            delay_us = POINTER_MIN_INTERVAL_US - (now_us - self._last_pointer_ts_us)
            if delay_us > 0:
                self._pending_pointer_norm = mapped
                if self._pointer_flush_source_id is None:
                    self._pointer_flush_source_id = GLib.timeout_add(
                        (delay_us + 999) // 1000, self._flush_pending_pointer
                    )
                return
            self._stop_pointer_flush_timer()
            self._last_pointer_norm = mapped
            self._last_pointer_ts_us = now_us
            input_writer.write_packet(
                InputPipeEncoder.encode_pointer(mapped[0], mapped[1], now_us)
            )

        def _sync_evdev_touchpad(self) -> None:
            if not self._touchpad_registered and self._evdev_touchpad is None:
                return
            window_active = bool(self._window is not None and self._window.is_active())
            pointer_inside = self._pointer_widget_pos is not None
            should_capture = (
                self._reconnect.can_accept_input()
                and should_activate_evdev_touchpad(
                    window_active=window_active,
                    keyboard_captured=self._keyboard_captured,
                    is_fullscreen=self._is_fullscreen,
                    pointer_inside=pointer_inside,
                )
            )
            if self._touchpad_registered:
                self._touchpad_broker.set_window_focused(
                    self._identity.window_id, should_capture
                )
            elif self._evdev_touchpad is not None:
                self._evdev_touchpad.set_window_active(should_capture)

        def _stop_pointer_timers(self) -> None:
            self._stop_edge_pan_timer()
            self._stop_pointer_flush_timer()
            if self._pointer_sample_source_id is not None:
                GLib.source_remove(self._pointer_sample_source_id)
                self._pointer_sample_source_id = None

        def _wayland_pointer_position(self, device: Any) -> Optional[tuple[float, float]]:
            # The Wayland seat tracks the most recent protocol coordinates even
            # when GTK compresses motion callbacks while rendering a frame.
            surface, sx, sy = device.get_surface_at_position()
            if surface is None or self._window is None or surface != self._window.get_surface():
                return None
            tx, ty = self._window.get_surface_transform()
            wx, wy = sx - tx, sy - ty
            if self._window.pick(wx, wy, Gtk.PickFlags.DEFAULT) != self._picture:
                return None
            return self._window.translate_coordinates(self._picture, wx, wy)

        def _sample_wayland_pointer(self, device: Any) -> bool:
            if (
                self._pointer_target() is None
                or monotonic_us() - self._pointer_changed_us >= WAYLAND_IDLE_US
            ):
                self._pointer_sample_source_id = None
                return False
            pos = self._wayland_pointer_position(device)
            if pos is None:
                self._on_pointer_leave(None)
                return False
            if pos != self._pointer_widget_pos:
                self._track_pointer(*pos)
            return self._pointer_sample_source_id is not None

        def _on_pointer_enter(self, _ctrl: Any, x: float, y: float) -> None:
            self._track_pointer(x, y)

        def _on_pointer_motion(self, ctrl: Any, x: float, y: float) -> None:
            device = None
            if (
                input_writer is not None and ctrl is not None
                and self._window.get_display().__gtype__.name == "GdkWaylandDisplay"
            ):
                device = ctrl.get_current_event_device()
                if device is not None and device.get_source() != Gdk.InputSource.MOUSE:
                    device = None
            if device is not None:
                # A queued GTK event may be older than a sample already sent.
                pos = self._wayland_pointer_position(device)
                if pos is None:
                    self._on_pointer_leave(ctrl)
                    return
                x, y = pos
            active = self._track_pointer(x, y)
            if active and device is not None and self._pointer_sample_source_id is None:
                self._pointer_sample_source_id = GLib.timeout_add(
                    WAYLAND_SAMPLE_MS, self._sample_wayland_pointer, device
                )

        def _track_pointer(self, x: float, y: float) -> bool:
            was_outside = self._pointer_widget_pos is None
            if self._pointer_widget_pos != (x, y):
                self._pointer_changed_us = monotonic_us()
            self._pointer_widget_pos = (float(x), float(y))
            if was_outside:
                self._sync_evdev_touchpad()
            if self._sync_pointer() is None:
                return False

            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            if (
                self._game_mode.allows_hover_controls()
                and self._viewport.can_pan_horizontal(
                    view_w, view_h, self._video_width, self._video_height
                )
                and (x < view_w * 0.08 or x > view_w * 0.92)
            ):
                self._ensure_edge_pan_timer()
            else:
                self._stop_edge_pan_timer()
            return True

        def _on_pointer_leave(self, _ctrl: Any) -> None:
            self._pointer_widget_pos = None
            self._sync_pointer()
            self._sync_evdev_touchpad()

        def _emit_mouse_button(
            self, gesture: Any, state: str, x: float, y: float
        ) -> None:
            if input_writer is None:
                return
            button_name = gdk_button_to_mouse_button(int(gesture.get_current_button()))
            if button_name is None:
                return
            release = state == "released"
            if release:
                if button_name not in self._pressed_mouse_buttons:
                    return
                self._pressed_mouse_buttons.remove(button_name)
            elif (
                button_name in ("right", "left")
                and (time.monotonic() - self._last_multi_gesture_ts) < 0.12
            ):
                # Suppress spurious taps from staggered multi-finger landings.
                return
            # A release after leave must not re-enter the picture or re-hide the cursor.
            if self._pointer_widget_pos is not None or not release:
                entering = self._pointer_widget_pos is None
                self._pointer_widget_pos = (float(x), float(y))
                if entering:
                    self._sync_evdev_touchpad()
            mapped = self._sync_pointer(send=False)
            now_us = monotonic_us()
            if mapped is None:
                if not release:
                    return
                mapped = self._pointer_target(release_at=(x, y))
                if mapped is None:
                    self._emit_release_all()
                    return
            else:
                self._stop_pointer_flush_timer()
                self._last_pointer_norm = mapped
                self._last_pointer_ts_us = now_us
            if not release:
                self._pressed_mouse_buttons.add(button_name)
            input_writer.write_packet(
                InputPipeEncoder.encode_mouse_button(
                    button_name, state, mapped[0], mapped[1], now_us
                )
            )

        def _on_mouse_pressed(
            self, gesture: Any, _n_press: int, x: float, y: float
        ) -> None:
            self._emit_mouse_button(gesture, "pressed", x, y)

        def _on_mouse_released(
            self, gesture: Any, _n_press: int, x: float, y: float
        ) -> None:
            self._emit_mouse_button(gesture, "released", x, y)

        def _on_mouse_cancelled(self, _gesture: Any, _sequence: Any) -> None:
            if self._pressed_mouse_buttons:
                self._emit_release_all()

        def _on_scroll(self, ctrl: Any, dx: float, dy: float) -> bool:
            if input_writer is None or self._pointer_target() is None:
                return False
            unit = "wheel"
            get_unit = getattr(ctrl, "get_unit", None)
            surface_unit = getattr(getattr(Gdk, "ScrollUnit", None), "SURFACE", None)
            if callable(get_unit) and surface_unit is not None:
                try:
                    if get_unit() == surface_unit:
                        unit = "surface"
                except Exception:
                    unit = "wheel"
            dx_120, dy_120 = scroll_deltas_to_120(float(dx), float(dy), unit=unit)
            if dx_120 == 0 and dy_120 == 0:
                return False
            input_writer.write_packet(
                InputPipeEncoder.encode_mouse_scroll(dx_120, dy_120, monotonic_us())
            )
            return True

        def _emit_touchpad_contacts(
            self, contacts: Optional[list[tuple[int, int, int]]]
        ) -> bool:
            if (
                not self._capture_gestures
                or input_writer is None
                or contacts is None
                or (contacts and not self._reconnect.can_accept_input())
            ):
                return False
            if len(contacts) >= 3:
                self._last_multi_gesture_ts = time.monotonic()
            try:
                pkt = InputPipeEncoder.encode_touchpad_frame(contacts, monotonic_us())
            except InputPipeError:
                return False
            input_writer.write_packet(pkt)
            return True

        def _emit_touchpad_frame_sequence(
            self, frames: Sequence[list[tuple[int, int, int]]]
        ) -> bool:
            emitted = False
            for contacts in frames:
                if self._emit_touchpad_contacts(contacts):
                    emitted = True
            return emitted

        def _on_zoom_begin(self, gesture: Any, _sequence: Any) -> None:
            if not self._keyboard_captured or self._legacy_pinch_active:
                return
            set_state = getattr(gesture, "set_state", None)
            claimed = getattr(getattr(Gtk, "EventSequenceState", None), "CLAIMED", None)
            if callable(set_state) and claimed is not None:
                try:
                    set_state(claimed)
                except Exception:
                    pass
            self._emit_touchpad_frame_sequence(touchpad_synth.on_pinch_frames("begin", 1.0))

        def _on_zoom_scale_changed(self, _gesture: Any, scale: float) -> None:
            if not self._keyboard_captured or self._legacy_pinch_active:
                return
            self._emit_touchpad_frame_sequence(
                touchpad_synth.on_pinch_frames("update", float(scale))
            )

        def _on_zoom_end(self, _gesture: Any, _sequence: Any) -> None:
            if self._legacy_pinch_active:
                return
            self._emit_touchpad_frame_sequence(touchpad_synth.on_pinch_frames("end", 1.0))

        def _touchpad_phase_name(self, phase: Any) -> str:
            if phase == Gdk.TouchpadGesturePhase.BEGIN:
                return "begin"
            if phase == Gdk.TouchpadGesturePhase.UPDATE:
                return "update"
            if phase == Gdk.TouchpadGesturePhase.END:
                return "end"
            if phase == Gdk.TouchpadGesturePhase.CANCEL:
                return "cancel"
            return ""

        def _on_legacy_event(self, ctrl: Any, event: Any) -> bool:
            if input_writer is None or not self._keyboard_captured:
                return False
            ev = event if event is not None else ctrl.get_current_event()
            if ev is None:
                return False
            ev_type = ev.get_event_type()
            if ev_type == Gdk.EventType.TOUCHPAD_SWIPE:
                phase = self._touchpad_phase_name(ev.get_gesture_phase())
                n_fingers = int(ev.get_n_fingers())
                dx, dy = ev.get_deltas()
                frames = touchpad_synth.on_swipe_frames(phase, n_fingers, float(dx), float(dy))
                return self._emit_touchpad_frame_sequence(frames)
            if ev_type == Gdk.EventType.TOUCHPAD_PINCH:
                n_fingers = int(ev.get_n_fingers())
                if n_fingers != 2:
                    return False
                phase = self._touchpad_phase_name(ev.get_gesture_phase())
                scale = float(ev.get_pinch_scale())
                if phase in ("begin", "update"):
                    self._legacy_pinch_active = True
                elif phase in ("end", "cancel"):
                    self._legacy_pinch_active = False
                frames = touchpad_synth.on_pinch_frames(phase, scale)
                return self._emit_touchpad_frame_sequence(frames)
            return False

        def _gdk_modifiers(self, state: Any) -> int:
            mod5 = getattr(Gdk.ModifierType, "MOD5_MASK", 0)
            alt_gr = bool(state & mod5) or (
                EVDEV_KEY_RIGHTALT in self._pressed_evdev_keys
            )
            return gdk_state_to_modifier_flags(
                shift=bool(state & Gdk.ModifierType.SHIFT_MASK),
                ctrl=bool(state & Gdk.ModifierType.CONTROL_MASK),
                alt=bool(state & Gdk.ModifierType.ALT_MASK),
                super_key=bool(state & Gdk.ModifierType.SUPER_MASK),
                alt_gr=alt_gr,
                caps_lock=bool(state & Gdk.ModifierType.LOCK_MASK),
            )

        def _handle_local_action(self, action: str) -> None:
            if action == "disconnect":
                self._disconnect()
            elif action == "toggle_fullscreen":
                self._toggle_fullscreen()
            elif action == "toggle_diagnostics":
                self._toggle_diagnostics()
            elif action == "toggle_keyboard_capture":
                self._toggle_keyboard_capture()
            elif action == "toggle_game_mode":
                self._toggle_game_mode()
            elif action == "release_game_mode":
                self._release_game_mode()
            elif action == "toggle_view_mode":
                self._toggle_view_mode()
            elif action == "pan_zone_left":
                self._set_pan_zone("left")
            elif action == "pan_zone_center":
                self._set_pan_zone("center")
            elif action == "pan_zone_right":
                self._set_pan_zone("right")

        def _toggle_game_mode(self) -> None:
            active = self._game_mode.toggle()
            if not active:
                self._emit_release_all()
            if self._game_mode_hint_label is not None:
                self._game_mode_hint_label.set_visible(active)
            self._sync_pointer()
            self._sync_system_shortcuts_inhibit()

        def _release_game_mode(self) -> None:
            if self._game_mode.active:
                self._game_mode.disable()
                self._emit_release_all()
                if self._game_mode_hint_label is not None:
                    self._game_mode_hint_label.set_visible(False)
                self._sync_pointer()
                self._sync_system_shortcuts_inhibit()

        def _on_key_pressed(
            self, _ctrl: Any, keyval: int, keycode: int, state: Any
        ) -> bool:
            evdev_code = xkb_hardware_keycode_to_evdev(int(keycode))
            if evdev_code is None:
                return False

            modifiers = self._gdk_modifiers(state)
            if self._game_mode.check_emergency_release(modifiers, evdev_code):
                self._emit_release_all()
                if self._game_mode_hint_label is not None:
                    self._game_mode_hint_label.set_visible(False)
                self._sync_pointer()
                return True

            local_action = shortcuts.match(modifiers, evdev_code)
            if local_action is not None:
                self._handle_local_action(local_action)
                return True

            if (
                input_writer is None
                or not self._keyboard_captured
                or not self._reconnect.can_accept_input()
            ):
                return False

            key_state = "repeat" if evdev_code in self._pressed_evdev_keys else "pressed"
            self._pressed_evdev_keys.add(evdev_code)
            characters = unicode_codepoint_to_char(int(Gdk.keyval_to_unicode(keyval)))
            try:
                packet = InputPipeEncoder.encode_linux_key(
                    evdev_code=evdev_code,
                    state=key_state,
                    modifiers=modifiers,
                    characters=characters,
                    client_ts_us=monotonic_us(),
                )
            except InputPipeError:
                return False
            input_writer.write_packet(packet)
            return True

        def _on_key_released(
            self, _ctrl: Any, keyval: int, keycode: int, state: Any
        ) -> None:
            evdev_code = xkb_hardware_keycode_to_evdev(int(keycode))
            if evdev_code is None:
                return
            was_pressed = evdev_code in self._pressed_evdev_keys
            self._pressed_evdev_keys.discard(evdev_code)

            if input_writer is None or (not self._keyboard_captured and not was_pressed):
                return

            modifiers = self._gdk_modifiers(state)
            characters = unicode_codepoint_to_char(int(Gdk.keyval_to_unicode(keyval)))
            try:
                packet = InputPipeEncoder.encode_linux_key(
                    evdev_code=evdev_code,
                    state="released",
                    modifiers=modifiers,
                    characters=characters,
                    client_ts_us=monotonic_us(),
                )
            except InputPipeError:
                return
            input_writer.write_packet(packet)

        def _emit_release_all(self) -> None:
            self._stop_pointer_timers()
            self._pressed_mouse_buttons.clear()
            self._legacy_pinch_active = False
            touchpad_synth.reset()
            self._pressed_evdev_keys.clear()
            if input_writer is not None:
                now_us = monotonic_us()
                if self._capture_gestures:
                    input_writer.write_packet(InputPipeEncoder.encode_touchpad_frame([], now_us))
                input_writer.write_packet(
                    InputPipeEncoder.encode_release_all(now_us)
                )

        def _on_clipboard_event(self, ctrl: Any, event: Any) -> bool:
            if self._clipboard is None or self._clipboard.input_seen:
                return False
            ev = event if event is not None else ctrl.get_current_event()
            if ev is not None and ev.get_event_type() in (
                Gdk.EventType.BUTTON_PRESS, Gdk.EventType.KEY_PRESS, Gdk.EventType.TOUCH_BEGIN,
            ):
                self._clipboard.input_serial_available()
            return False

        def _on_window_active_changed(self, window: Any, _pspec: Any) -> None:
            is_active = bool(window.is_active())
            if self._clipboard is not None:
                self._clipboard.window_active(is_active)
            if not is_active:
                self._emit_release_all()
            self._sync_evdev_touchpad()
            self._sync_pointer()

        def _on_window_fullscreened_changed(self, window: Any, _pspec: Any) -> None:
            is_fs = bool(window.is_fullscreen())
            if is_fs != self._is_fullscreen:
                self._is_fullscreen = is_fs
                if self._fullscreen_btn is not None:
                    self._fullscreen_btn.set_label(
                        loc.exit_fullscreen if is_fs else loc.fullscreen
                    )
            self._sync_evdev_touchpad()
            self._sync_system_shortcuts_inhibit()
            self._schedule_app_resize()

        def _on_close_request(self, _window: Any) -> bool:
            self._stop_app_resize_timer()
            self._gesture_group = None
            self._audio_player.stop()
            if self._shortcuts_inhibited and self._window is not None:
                surface = self._window.get_surface()
                restore = getattr(surface, "restore_system_shortcuts", None) if surface else None
                if callable(restore):
                    try:
                        restore()
                    except Exception:
                        pass
                self._shortcuts_inhibited = False
            if self._touchpad_registered:
                self._touchpad_broker.unregister_window(self._identity.window_id)
                self._touchpad_registered = False
            if self._evdev_touchpad is not None:
                self._evdev_touchpad.stop()
                self._evdev_touchpad = None
            self._emit_release_all()
            if (
                config.app_window
                and not self._explicit_detach
                and not self._stream_ended
                and input_writer is not None
            ):
                input_writer.write_packet(InputPipeEncoder.encode_app_close(monotonic_us()))
                input_writer.flush(timeout=0.5)
            return False

        def _toggle_view_mode(self) -> None:
            self._user_chose_view_mode = True
            self._viewport.toggle_mode()
            self._stop_edge_pan_timer()
            self._sync_view_mode_toolbar()
            self._render_current_frame()
            self._sync_pointer()

        def _set_pan_zone(self, zone: str) -> None:
            self._user_chose_view_mode = True
            self._viewport.set_zone(zone)
            self._stop_edge_pan_timer()
            self._sync_view_mode_toolbar()
            self._render_current_frame()
            self._sync_pointer()

        def _toggle_fullscreen(self) -> None:
            if self._window is None:
                return
            if self._is_fullscreen:
                self._window.unfullscreen()
                self._is_fullscreen = False
                if self._fullscreen_btn is not None:
                    self._fullscreen_btn.set_label(loc.fullscreen)
            else:
                self._window.fullscreen()
                self._is_fullscreen = True
                if self._fullscreen_btn is not None:
                    self._fullscreen_btn.set_label(loc.exit_fullscreen)
            self._sync_evdev_touchpad()
            self._sync_system_shortcuts_inhibit()

        def _toggle_audio_mute(self) -> None:
            muted = self._audio_player.set_muted(not self._audio_player.is_muted)
            if self._mute_btn is not None:
                self._mute_btn.set_icon_name(
                    "audio-volume-muted-symbolic"
                    if muted
                    else "audio-volume-high-symbolic"
                )
                self._mute_btn.set_css_classes(
                    ["flat", "active"] if muted else ["flat"]
                )
                self._mute_btn.set_tooltip_text(
                    loc.unmute_audio if muted else loc.mute_audio
                )

        def _toggle_diagnostics(self) -> None:
            self._hud_visible = not self._hud_visible
            if self._hud_revealer is not None:
                self._hud_revealer.set_reveal_child(self._hud_visible)
            if self._hud_btn is not None:
                self._hud_btn.set_css_classes(["flat", "active"] if self._hud_visible else ["flat"])
                self._hud_btn.set_tooltip_text(
                    loc.hide_diagnostics if self._hud_visible else loc.show_diagnostics
                )
            if self._hud_visible:
                self._refresh_hud()

        def _toggle_keyboard_capture(self) -> None:
            if not config.enable_input:
                return
            self._keyboard_captured = not self._keyboard_captured
            if not self._keyboard_captured:
                self._emit_release_all()
            self._sync_evdev_touchpad()
            self._sync_pointer()
            self._sync_system_shortcuts_inhibit()
            if self._capture_btn is not None:
                self._capture_btn.set_css_classes(
                    ["flat", "active"] if self._keyboard_captured else ["flat"]
                )
                self._capture_btn.set_tooltip_text(
                    loc.release_keyboard if self._keyboard_captured else loc.capture_keyboard
                )
            if self._hud_visible:
                self._refresh_hud()

        def _disconnect(self) -> None:
            self._explicit_detach = True
            self._audio_player.stop()
            self._emit_release_all()
            self._app.quit()

    return QuickmoteLinuxViewerApp()


def main(argv: Optional[Sequence[str]] = None) -> int:
    """CLI entrypoint for Quickmote's native Linux GTK4 viewer."""
    config = parse_cli_args(argv)
    if config.self_test:
        summary = run_self_test()
        print("SELF_TEST_OK")
        print(json.dumps(summary, separators=(",", ":")))
        return 0
    stream = EarlyPipeReader(sys.stdin.fileno())
    try:
        app = _create_gtk_viewer(config, stream)
        return app if isinstance(app, int) else app.run()
    finally:
        stream.close()


if __name__ == "__main__":
    raise SystemExit(main())
