//! Linux isolated single-app kiosk capture (`Xvfb` + `weston --shell=kiosk` + `ximagesrc`).
//!
//! Spawns a dedicated virtual X11 display via `Xvfb` hosting a nested `weston --backend=x11
//! --shell=kiosk --xwayland` compositor so a single application renders in complete isolation from
//! the host GNOME/KDE desktop (zero dock, zero top bar, zero background windows, and zero physical
//! desktop interference).
//!
//! Video frames are captured from the isolated X11 display via a single-process Python GStreamer
//! `ximagesrc` bridge with automatic hardware-to-software encoder fallback (`nvh265enc` ->
//! `nvh264enc` -> `vah264enc`/`vaapih264enc` -> `x264enc`), streaming `QMEH`-framed Access Units
//! over `stdout` and accepting live `KEYFRAME` / `BITRATE <kbps>` / `RESIZE <w> <h>` / `STOP` commands on
//! `stdin`.

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::frame::{CaptureError, CaptureSourceInfo};
use crate::wayland_encoded::{
    classify_unexpected_bridge_eof_with_name, read_next_qmeh_frame, BitrateTrigger,
    DirectEncoderKind, DirectEncoderPreference, DirectVideoCodec, EncodedAudioPacket,
    EncodedCaptureFrame, EncodedFrameSource,
};

/// Minimum permitted isolated kiosk width and height in pixels.
pub const MIN_ISOLATED_KIOSK_DIMENSION: u32 = 64;

/// Maximum dynamic viewport. Xvfb reserves this space once, while Weston and
/// the encoder use only the current app area at the top left.
pub const MAX_KIOSK_VIEWPORT: (u32, u32) = (2560, 1600);

/// Default startup timeout in seconds when waiting for the `READY_ENCODED` handshake.
pub const DEFAULT_ISOLATED_START_TIMEOUT_SECS: u64 = 15;

/// Four-byte wire framing magic identifying a Quickmote encoded audio packet (`"QMEA"`).
pub const ENCODED_AUDIO_MAGIC: &[u8; 4] = b"QMEA";

/// Fixed binary header size in bytes following the `"QMEA"` magic:
/// `payload_len (u32 BE) + sample_rate_hz (u32 BE) + channels (u8) + codec (u8) + reserved (u16 BE)`.
pub const ENCODED_AUDIO_HEADER_BYTES: usize = 12;

/// Codec identifier for Opus inside `"QMEA"` packets.
pub const ENCODED_AUDIO_CODEC_OPUS: u8 = 1;

/// Maximum permitted `"QMEA"` encoded audio packet payload size in bytes.
pub const MAX_ENCODED_AUDIO_BYTES: u32 = 4096;

const AUDIO_CHANNEL_CAPACITY: usize = 32;

#[cfg(target_os = "linux")]
const XVFB_STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(target_os = "linux")]
const WESTON_STARTUP_TIMEOUT: Duration = Duration::from_secs(4);
#[cfg(target_os = "linux")]
const STDOUT_READER_CAPACITY_BYTES: usize = 256 * 1024;

#[cfg(target_os = "linux")]
static SESSION_SOCKET_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Embedded Python `gi` (`Gst`) bridge script capturing an isolated X11 display via `ximagesrc`,
/// encoding via NVENC / VA-API / x264, emitting a `READY_ENCODED` control line on `stderr`, and
/// streaming binary `QMEH`-framed Access Units on `stdout`.
pub const X11_ENCODED_BRIDGE_SCRIPT: &str = r#"
import collections
import ctypes as ct
import os
import re
import signal
import struct
import subprocess
import sys
import threading
import time

MAX_ENCODED_FRAME_BYTES = 16 * 1024 * 1024
ENCODED_FRAME_MAGIC = b"QMEH"
ENCODED_FRAME_FLAG_KEYFRAME = 0x01
ENCODED_FRAME_FLAG_HEVC = 0x02
ENCODED_AUDIO_MAGIC = b"QMEA"
ENCODED_AUDIO_CODEC_OPUS = 1
MAX_ENCODED_AUDIO_BYTES = 4096
H264_MAX_HARDWARE_DIMENSION = 4096


def emit_error(code, message):
    clean = str(message).replace("\n", " ").replace("\r", " ").strip()
    sys.stderr.write(f"ERROR code={code} msg={clean}\n")
    sys.stderr.flush()


try:
    import gi

    gi.require_version("Gst", "1.0")
    from gi.repository import Gst
except Exception as exc:
    emit_error(
        "encoder_unavailable",
        f"PyGObject Gst 1.0 introspection unavailable: {exc}",
    )
    sys.exit(1)

try:
    gi.require_version("GstApp", "1.0")
    from gi.repository import GstApp  # noqa: F401
except Exception:
    GstApp = None

try:
    gi.require_version("GstVideo", "1.0")
    from gi.repository import GstVideo
except Exception:
    GstVideo = None


def has_element(name):
    return Gst.ElementFactory.find(name) is not None


def set_prop_if_supported(elem, name, value):
    if elem.find_property(name) is None:
        return False
    try:
        elem.set_property(name, value)
        return True
    except Exception:
        return False


def set_enum_candidates(elem, name, candidates):
    if elem.find_property(name) is None:
        return False
    for cand in candidates:
        try:
            elem.set_property(name, cand)
            return True
        except Exception:
            continue
    return False


def nvenc_vbv_kbits(bitrate_kbps, fps):
    return max(200, min(1200, (bitrate_kbps * 2) // max(1, fps)))


def nvenc_max_bitrate_kbps(bitrate_kbps):
    return max(bitrate_kbps, (bitrate_kbps * 5) // 4)


def configure_nvenc(enc, bitrate_kbps, gop_size, fps):
    vbv_kbits = nvenc_vbv_kbits(bitrate_kbps, fps)
    max_bitrate_kbps = nvenc_max_bitrate_kbps(bitrate_kbps)
    set_enum_candidates(
        enc,
        "preset",
        ["low-latency-hq", "p4", "p3", "hq", "low-latency", "p2", "low-latency-hp"],
    )
    set_prop_if_supported(enc, "zerolatency", True)
    set_enum_candidates(enc, "rc-mode", ["cbr-ld-hq", "cbr-hq", "cbr", "vbr"])
    set_prop_if_supported(enc, "bitrate", bitrate_kbps)
    set_prop_if_supported(enc, "max-bitrate", max_bitrate_kbps)
    set_prop_if_supported(enc, "vbv-buffer-size", vbv_kbits)
    set_prop_if_supported(enc, "gop-size", gop_size)
    set_prop_if_supported(enc, "bframes", 0)
    set_prop_if_supported(enc, "rc-lookahead", 0)
    set_prop_if_supported(enc, "spatial-aq", True)
    set_prop_if_supported(enc, "aq-strength", 8)
    set_prop_if_supported(enc, "temporal-aq", False)
    set_prop_if_supported(enc, "aud", False)
    set_prop_if_supported(enc, "repeat-sequence-header", True)


def apply_live_bitrate(enc, kind, new_bitrate_kbps, fps):
    if enc is None or new_bitrate_kbps <= 0:
        return False
    changed = set_prop_if_supported(enc, "bitrate", int(new_bitrate_kbps))
    if kind in ("nvenc", "nvenc-cuda"):
        set_prop_if_supported(
            enc, "max-bitrate", nvenc_max_bitrate_kbps(int(new_bitrate_kbps))
        )
        set_prop_if_supported(
            enc, "vbv-buffer-size", nvenc_vbv_kbits(int(new_bitrate_kbps), fps)
        )
    return changed


def candidate_pipelines(encoder_pref, width, height):
    needs_hevc = (
        width > H264_MAX_HARDWARE_DIMENSION or height > H264_MAX_HARDWARE_DIMENSION
    )
    prefer_hevc = os.environ.get("QUICKMOTE_PREFER_HEVC", "1").strip() != "0"

    candidates = []

    def add_nvenc_hevc():
        if (prefer_hevc or needs_hevc) and has_element("nvh265enc") and has_element("h265parse"):
            candidates.append(("nvenc", "hevc"))

    def add_nvenc_h264():
        if has_element("nvh264enc") and has_element("h264parse"):
            candidates.append(("nvenc", "h264"))

    def add_vaapi_hevc():
        if (
            needs_hevc
            and (has_element("vah265enc") or has_element("vaapih265enc"))
            and has_element("h265parse")
        ):
            candidates.append(("vaapi", "hevc"))

    def add_vaapi_h264():
        if (has_element("vah264enc") or has_element("vaapih264enc")) and has_element(
            "h264parse"
        ):
            candidates.append(("vaapi", "h264"))

    def add_x264():
        if has_element("x264enc") and has_element("h264parse"):
            candidates.append(("x264", "h264"))

    if encoder_pref == "nvenc":
        add_nvenc_hevc()
        if not needs_hevc or not candidates:
            add_nvenc_h264()
    elif encoder_pref == "vaapi":
        add_vaapi_hevc()
        add_vaapi_h264()
    elif encoder_pref == "x264":
        add_x264()
    else:
        add_nvenc_hevc()
        if not needs_hevc:
            add_nvenc_h264()
        add_vaapi_hevc()
        add_vaapi_h264()
        add_x264()

    return candidates


def parse_weston_app_view_sizes(scene_graph):
    views = []
    cur = None
    for line in scene_graph.splitlines():
        if "View " in line:
            role_match = re.search(r"\brole\s+([^\s,]+)", line)
            role = role_match.group(1) if role_match else ""
            cur = {"role": role, "mapped": True, "w": None, "h": None}
            views.append(cur)
        elif cur is not None:
            stripped = line.strip()
            if "not mapped" in stripped:
                cur["mapped"] = False
            elif stripped.startswith("width:"):
                size_match = re.search(r"width:\s*(\d+),\s*height:\s*(\d+)", stripped)
                if size_match:
                    cur["w"] = int(size_match.group(1))
                    cur["h"] = int(size_match.group(2))
    return [
        (v["w"], v["h"])
        for v in views
        if v["mapped"]
        and v["w"] is not None
        and v["h"] is not None
        and v["role"] not in ("wl_pointer-cursor", "kiosk-shell-background")
    ]


def weston_app_views_fit(wayland_display, xdg_runtime_dir, max_w, max_h):
    if not wayland_display or not xdg_runtime_dir:
        return None
    env = {
        "WAYLAND_DISPLAY": wayland_display,
        "XDG_RUNTIME_DIR": xdg_runtime_dir,
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
    }
    try:
        proc = subprocess.run(
            ["weston-debug", "scene-graph"],
            env=env,
            capture_output=True,
            text=True,
            timeout=1.5,
            check=False,
        )
    except Exception:
        return None
    if proc.returncode != 0:
        return None
    sizes = parse_weston_app_view_sizes(proc.stdout)
    return all(w <= max_w and h <= max_h for w, h in sizes)


def resize_weston(display_name, current, target, should_abort=None):
    # This is the private Xvfb, never the user's DISPLAY. Its only top-level
    # window of the active size is the nested Weston output, not the app itself.
    x = ct.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = ct.c_void_p
    x.XDefaultRootWindow.restype = ct.c_ulong
    x.XResizeWindow.argtypes = [ct.c_void_p, ct.c_ulong, ct.c_uint, ct.c_uint]
    x.XSync.argtypes = [ct.c_void_p, ct.c_int]
    display = ct.c_void_p(x.XOpenDisplay(display_name.encode()))
    if not display:
        raise RuntimeError("private X display unavailable")
    children = ct.POINTER(ct.c_ulong)()
    root, parent, count = ct.c_ulong(), ct.c_ulong(), ct.c_uint()

    def geometry(window):
        x_pos, y_pos = ct.c_int(), ct.c_int()
        width, height, border, depth = (ct.c_uint() for _ in range(4))
        if x.XGetGeometry(display, window, ct.byref(root), ct.byref(x_pos), ct.byref(y_pos),
                          ct.byref(width), ct.byref(height), ct.byref(border), ct.byref(depth)):
            if x_pos.value == y_pos.value == 0:
                return width.value, height.value

    try:
        if not x.XQueryTree(display, ct.c_ulong(x.XDefaultRootWindow(display)),
                            ct.byref(root), ct.byref(parent), ct.byref(children), ct.byref(count)):
            raise RuntimeError("could not enumerate private output")
        windows = [ct.c_ulong(children[i]) for i in range(count.value)]
        matches = [w for w in windows if geometry(w) == current]
        if len(matches) != 1:
            raise RuntimeError("no unique Weston output")
        win = matches[0]
        # Weston kiosk-shell centers multi-surface apps (e.g. Firefox/Zen with
        # wl_subsurface) at negative offsets when an axis shrinks before all
        # subsurfaces commit. Pre-shrink by 2px, wait for views to fit, then
        # grow to target so kiosk-shell always re-anchors the view at (0, 0).
        shrink_w = target[0] < current[0]
        shrink_h = target[1] < current[1]
        if shrink_w or shrink_h:
            pre_w = max(62, target[0] - 2) if shrink_w else target[0]
            pre_h = max(62, target[1] - 2) if shrink_h else target[1]
            x.XResizeWindow(display, win, pre_w, pre_h)
            x.XSync(display, 0)
            wayland_display = os.environ.get("QUICKMOTE_KIOSK_WAYLAND_DISPLAY", "")
            xdg_runtime_dir = os.environ.get("QUICKMOTE_KIOSK_XDG_RUNTIME_DIR", "")
            deadline = time.monotonic() + 0.5
            while time.monotonic() < deadline:
                if should_abort is not None and should_abort():
                    break
                fits = weston_app_views_fit(wayland_display, xdg_runtime_dir, pre_w, pre_h)
                if fits is True:
                    break
                if fits is None:
                    time.sleep(0.12)
                    break
                time.sleep(0.01)
        x.XResizeWindow(display, win, target[0], target[1])
        x.XSync(display, 0)
        if geometry(win) != target:
            raise RuntimeError("Weston output size unchanged")
    finally:
        if children:
            x.XFree(children)
        x.XCloseDisplay(display)


def set_viewport(src, caps, kind, width, height):
    # ximagesrc uses inclusive end coordinates. Never scale the unused Xvfb area.
    src.set_property("endx", width - 1)
    src.set_property("endy", height - 1)
    fmt = "I420" if kind == "x264" else "NV12"
    caps.set_property("caps", Gst.Caps.from_string(
        f"video/x-raw,format={fmt},width={width},height={height}"
    ))


def build_x11_pipeline(
    kind,
    codec,
    display_name,
    width,
    height,
    fps,
    bitrate_kbps,
    gop_size,
    show_cursor,
):
    pipeline = Gst.Pipeline.new(f"quickmote-x11-isolated-{kind}-{codec}")
    if pipeline is None:
        raise RuntimeError("failed to allocate Gst.Pipeline")

    src = Gst.ElementFactory.make("ximagesrc", "src")
    if src is None:
        raise RuntimeError("failed to create ximagesrc element")
    src.set_property("display-name", display_name)
    set_prop_if_supported(src, "use-damage", False)
    set_prop_if_supported(src, "show-pointer", bool(show_cursor))
    set_prop_if_supported(src, "do-timestamp", True)

    rate_caps = Gst.ElementFactory.make("capsfilter", "rate_caps")
    pre_enc_q = Gst.ElementFactory.make("queue", "pre_enc_q")
    vconv = Gst.ElementFactory.make("videoconvert", "vconv")
    raw_caps = Gst.ElementFactory.make("capsfilter", "raw_caps")
    if rate_caps is None or pre_enc_q is None or vconv is None or raw_caps is None:
        raise RuntimeError("failed to create capture conversion elements")

    rate_caps.set_property(
        "caps", Gst.Caps.from_string(f"video/x-raw,framerate={fps}/1")
    )
    set_prop_if_supported(pre_enc_q, "max-size-buffers", 1)
    set_prop_if_supported(pre_enc_q, "max-size-bytes", 0)
    set_prop_if_supported(pre_enc_q, "max-size-time", 0)
    set_enum_candidates(pre_enc_q, "leaky", [2, "downstream"])
    set_prop_if_supported(vconv, "n-threads", 4)

    elements = [src, rate_caps, pre_enc_q, vconv]
    if has_element("videoscale"):
        vscale = Gst.ElementFactory.make("videoscale", "vscale")
        if vscale is not None:
            set_prop_if_supported(vscale, "n-threads", 4)
            set_enum_candidates(
                vscale, "method", ["lanczos", 3, "bicubic", 2, "bilinear", 1]
            )
            elements.append(vscale)

    is_hevc = codec == "hevc"
    set_viewport(src, raw_caps, kind, width, height)
    elements.append(raw_caps)

    if kind == "nvenc":
        enc_name = "nvh265enc" if is_hevc else "nvh264enc"
        enc = Gst.ElementFactory.make(enc_name, "enc")
        if enc is None:
            raise RuntimeError(f"failed to create {enc_name} element")
        configure_nvenc(enc, bitrate_kbps, gop_size, fps)
    elif kind == "vaapi":
        va_new = "vah265enc" if is_hevc else "vah264enc"
        va_old = "vaapih265enc" if is_hevc else "vaapih264enc"
        if has_element(va_new):
            enc = Gst.ElementFactory.make(va_new, "enc")
            if enc is None:
                raise RuntimeError(f"failed to create {va_new} element")
            set_enum_candidates(enc, "rate-control", ["cbr", "vbr"])
            set_prop_if_supported(enc, "bitrate", bitrate_kbps)
            set_prop_if_supported(enc, "key-int-max", gop_size)
            set_prop_if_supported(enc, "b-frames", 0)
        else:
            enc = Gst.ElementFactory.make(va_old, "enc")
            if enc is None:
                raise RuntimeError(f"failed to create {va_old} element")
            set_enum_candidates(enc, "rate-control", ["cbr", "vbr"])
            set_prop_if_supported(enc, "bitrate", bitrate_kbps)
            set_prop_if_supported(enc, "keyframe-period", gop_size)
            set_prop_if_supported(enc, "max-bframes", 0)
    elif kind == "x264":
        enc = Gst.ElementFactory.make("x264enc", "enc")
        if enc is None:
            raise RuntimeError("failed to create x264enc element")
        set_enum_candidates(enc, "tune", ["zerolatency"])
        set_enum_candidates(enc, "speed-preset", ["ultrafast", "superfast"])
        set_prop_if_supported(enc, "bitrate", bitrate_kbps)
        set_prop_if_supported(enc, "key-int-max", gop_size)
        set_prop_if_supported(enc, "bframes", 0)
        set_prop_if_supported(enc, "byte-stream", True)
    else:
        raise RuntimeError(f"unsupported encoder kind: {kind}")

    parser_name = "h265parse" if is_hevc else "h264parse"
    parser_caps_str = (
        "video/x-h265,stream-format=byte-stream,alignment=au"
        if is_hevc
        else "video/x-h264,stream-format=byte-stream,alignment=au"
    )
    parser = Gst.ElementFactory.make(parser_name, "parser")
    encoded_caps = Gst.ElementFactory.make("capsfilter", "encoded_caps")
    sink = Gst.ElementFactory.make("appsink", "sink")
    if parser is None or encoded_caps is None or sink is None:
        raise RuntimeError(f"failed to create {parser_name}/appsink elements")

    set_prop_if_supported(parser, "config-interval", -1)
    encoded_caps.set_property("caps", Gst.Caps.from_string(parser_caps_str))
    set_prop_if_supported(sink, "emit-signals", False)
    set_prop_if_supported(sink, "sync", False)
    set_prop_if_supported(sink, "max-buffers", 8)
    set_prop_if_supported(sink, "drop", False)

    elements.extend([enc, parser, encoded_caps, sink])

    for elem in elements:
        if not pipeline.add(elem):
            raise RuntimeError(f"failed adding GStreamer element {elem.get_name()}")
    for prev_elem, next_elem in zip(elements, elements[1:]):
        if not prev_elem.link(next_elem):
            raise RuntimeError(
                f"failed linking {prev_elem.get_name()} -> {next_elem.get_name()}"
            )

    return pipeline, src, enc, sink


def start_best_x11_pipeline(
    candidates,
    display_name,
    width,
    height,
    fps,
    bitrate_kbps,
    gop_size,
    show_cursor,
):
    errors = []
    total = len(candidates)
    for idx, (kind, codec) in enumerate(candidates):
        pipeline = None
        try:
            pipeline, src, enc, sink = build_x11_pipeline(
                kind,
                codec,
                display_name,
                width,
                height,
                fps,
                bitrate_kbps,
                gop_size,
                show_cursor,
            )
            ret = pipeline.set_state(Gst.State.PLAYING)
            if ret == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError(f"{kind}/{codec} rejected transition to PLAYING")
            state_ret, state, _pending = pipeline.get_state(5 * Gst.SECOND)
            if state_ret == Gst.StateChangeReturn.FAILURE:
                bus = pipeline.get_bus()
                msg = (
                    bus.pop_filtered(Gst.MessageType.ERROR)
                    if bus is not None
                    else None
                )
                if msg is not None:
                    err, _dbg = msg.parse_error()
                    raise RuntimeError(f"{kind}/{codec} bus error: {err}")
                raise RuntimeError(f"{kind}/{codec} failed to reach PLAYING ({state})")
            return kind, codec, pipeline, src, enc, sink
        except Exception as exc:
            errors.append(f"{kind}/{codec}: {exc}")
            if idx + 1 < total:
                sys.stderr.write(f"PIPELINE_FALLBACK {kind}/{codec}: {exc}\n")
                sys.stderr.flush()
            if pipeline is not None:
                try:
                    pipeline.set_state(Gst.State.NULL)
                except Exception:
                    pass
    raise RuntimeError("; ".join(errors) if errors else "no GStreamer encoder available")


def build_audio_pipeline(backend, sink_name):
    pipeline = Gst.Pipeline.new(f"quickmote-x11-audio-{backend}")
    if pipeline is None:
        raise RuntimeError("failed to allocate audio Gst.Pipeline")

    if backend == "pulse":
        src = Gst.ElementFactory.make("pulsesrc", "asrc")
        if src is None:
            raise RuntimeError("failed to create pulsesrc element")
        src.set_property("device", f"{sink_name}.monitor")
        set_prop_if_supported(src, "buffer-time", 20000)
        set_prop_if_supported(src, "latency-time", 10000)
    elif backend == "pipewire":
        src = Gst.ElementFactory.make("pipewiresrc", "asrc")
        if src is None:
            raise RuntimeError("failed to create pipewiresrc element")
        set_prop_if_supported(src, "target-object", sink_name)
        stream_props = Gst.Structure.new_from_string("p,stream.capture.sink=true")
        if stream_props is not None:
            set_prop_if_supported(src, "stream-properties", stream_props)
    else:
        raise RuntimeError(f"unsupported audio backend: {backend}")

    audio_caps = Gst.ElementFactory.make("capsfilter", "acaps")
    aconv = Gst.ElementFactory.make("audioconvert", "aconv")
    aresample = Gst.ElementFactory.make("audioresample", "aresample")
    opus = Gst.ElementFactory.make("opusenc", "aenc")
    asink = Gst.ElementFactory.make("appsink", "audiosink")
    if (
        audio_caps is None
        or aconv is None
        or aresample is None
        or opus is None
        or asink is None
    ):
        raise RuntimeError("failed to create audio conversion/opus/appsink elements")

    audio_caps.set_property(
        "caps", Gst.Caps.from_string("audio/x-raw,rate=48000,channels=2")
    )
    set_enum_candidates(opus, "audio-type", ["generic", 2048])
    set_prop_if_supported(opus, "bitrate", 96000)
    set_enum_candidates(opus, "frame-size", ["20", 20])
    set_prop_if_supported(opus, "inband-fec", True)
    set_prop_if_supported(asink, "emit-signals", False)
    set_prop_if_supported(asink, "sync", False)
    set_prop_if_supported(asink, "drop", True)
    set_prop_if_supported(asink, "max-buffers", 8)

    elements = [src, audio_caps, aconv, aresample, opus, asink]
    for elem in elements:
        if not pipeline.add(elem):
            raise RuntimeError(f"failed adding audio element {elem.get_name()}")
    for prev_elem, next_elem in zip(elements, elements[1:]):
        if not prev_elem.link(next_elem):
            raise RuntimeError(
                f"failed linking audio {prev_elem.get_name()} -> {next_elem.get_name()}"
            )
    return pipeline, asink


def start_best_audio_pipeline(sink_name):
    for req in ("audioconvert", "audioresample", "opusenc", "appsink"):
        if not has_element(req):
            raise RuntimeError(f"missing required audio GStreamer element: {req}")

    backends = []
    if has_element("pulsesrc"):
        backends.append("pulse")
    if has_element("pipewiresrc"):
        backends.append("pipewire")
    if not backends:
        raise RuntimeError("neither pulsesrc nor pipewiresrc GStreamer element is available")

    errors = []
    for backend in backends:
        pipeline = None
        try:
            pipeline, asink = build_audio_pipeline(backend, sink_name)
            ret = pipeline.set_state(Gst.State.PLAYING)
            if ret == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError(f"{backend} rejected transition to PLAYING")
            state_ret, state, _pending = pipeline.get_state(3 * Gst.SECOND)
            if state_ret == Gst.StateChangeReturn.FAILURE:
                bus = pipeline.get_bus()
                msg = (
                    bus.pop_filtered(Gst.MessageType.ERROR)
                    if bus is not None
                    else None
                )
                if msg is not None:
                    err, _dbg = msg.parse_error()
                    raise RuntimeError(f"{backend} bus error: {err}")
                raise RuntimeError(f"{backend} failed to reach PLAYING ({state})")
            return backend, pipeline, asink
        except Exception as exc:
            errors.append(f"{backend}: {exc}")
            if pipeline is not None:
                try:
                    pipeline.set_state(Gst.State.NULL)
                except Exception:
                    pass
    raise RuntimeError("; ".join(errors))


def make_force_key_unit_event():
    if GstVideo is not None and hasattr(
        GstVideo, "video_event_new_upstream_force_key_unit"
    ):
        try:
            return GstVideo.video_event_new_upstream_force_key_unit(
                Gst.CLOCK_TIME_NONE, True, 0
            )
        except Exception:
            pass
    struct_fku = Gst.Structure.new_from_string(
        "GstForceKeyUnit, all-headers=(boolean)true, count=(uint)0"
    )
    if struct_fku is None:
        struct_fku = Gst.Structure.new_empty("GstForceKeyUnit")
    return Gst.Event.new_custom(Gst.EventType.CUSTOM_UPSTREAM, struct_fku)


def main():
    if len(sys.argv) != 9:
        emit_error(
            "invalid_config",
            "expected 8 arguments to X11 isolated encoded bridge",
        )
        return 2

    display_name = sys.argv[1]
    encoder_pref = sys.argv[2]
    width = int(sys.argv[3])
    height = int(sys.argv[4])
    fps = int(sys.argv[5])
    bitrate_kbps = int(sys.argv[6])
    gop_size = int(sys.argv[7])
    show_cursor = sys.argv[8].lower() in ("1", "true", "yes")

    Gst.init(None)

    for core_elem in ("ximagesrc", "videoconvert", "appsink"):
        if not has_element(core_elem):
            emit_error(
                "encoder_unavailable",
                f"missing required GStreamer element: {core_elem}",
            )
            return 1

    candidates = candidate_pipelines(encoder_pref, width, height)
    if not candidates:
        emit_error(
            "encoder_unavailable",
            f"no GStreamer encoder plugin available for preference '{encoder_pref}'",
        )
        return 1

    stop_event = threading.Event()
    pipeline_lock = threading.Lock()
    active_refs = {"enc": None, "appsink": None, "kind": None}

    def handle_term(_signum, _frame):
        stop_event.set()

    signal.signal(signal.SIGTERM, handle_term)
    signal.signal(signal.SIGINT, handle_term)

    try:
        active_kind, active_codec, pipeline, src_elem, enc_elem, appsink = (
            start_best_x11_pipeline(
                candidates,
                display_name,
                width,
                height,
                fps,
                bitrate_kbps,
                gop_size,
                show_cursor,
            )
        )
    except Exception as exc:
        emit_error("encoder_unavailable", f"failed starting ximagesrc pipeline: {exc}")
        return 1

    with pipeline_lock:
        active_refs["enc"] = enc_elem
        active_refs["appsink"] = appsink
        active_refs["kind"] = active_kind

    frame_arrivals_by_pts = collections.OrderedDict()
    last_arrival_ns = [None]
    arrivals_lock = threading.Lock()
    src_pad = src_elem.get_static_pad("src")
    if src_pad is not None:

        def on_src_buffer(_pad, info):
            now = time.monotonic_ns()
            buf_in = info.get_buffer()
            pts = buf_in.pts if buf_in is not None else Gst.CLOCK_TIME_NONE
            with arrivals_lock:
                last_arrival_ns[0] = now
                if pts != Gst.CLOCK_TIME_NONE:
                    frame_arrivals_by_pts[pts] = now
                    while len(frame_arrivals_by_pts) > 32:
                        frame_arrivals_by_pts.popitem(last=False)
            return Gst.PadProbeReturn.OK

        src_pad.add_probe(Gst.PadProbeType.BUFFER, on_src_buffer)

    pending_resize = None

    def stdin_control_loop():
        nonlocal pending_resize
        try:
            for raw_line in sys.stdin:
                cmd = raw_line.strip().upper()
                if cmd == "KEYFRAME":
                    try:
                        with pipeline_lock:
                            cur_enc = active_refs["enc"]
                            cur_sink = active_refs["appsink"]
                        if cur_enc is None and cur_sink is None:
                            continue
                        ev = make_force_key_unit_event()
                        pushed = False
                        if cur_sink is not None:
                            sink_pad = cur_sink.get_static_pad("sink")
                            if sink_pad is not None:
                                pushed = bool(sink_pad.push_event(ev))
                        if not pushed and cur_enc is not None:
                            enc_src_pad = cur_enc.get_static_pad("src")
                            if enc_src_pad is not None:
                                enc_src_pad.send_event(make_force_key_unit_event())
                    except Exception as exc:
                        sys.stderr.write(f"WARN keyframe_request_failed: {exc}\n")
                        sys.stderr.flush()
                elif cmd.startswith("BITRATE "):
                    try:
                        new_kbps = int(cmd.split(None, 1)[1].strip())
                        if new_kbps > 0:
                            with pipeline_lock:
                                cur_enc = active_refs["enc"]
                                cur_kind = active_refs["kind"]
                            apply_live_bitrate(cur_enc, cur_kind, new_kbps, fps)
                    except Exception as exc:
                        sys.stderr.write(f"WARN bitrate_update_failed: {exc}\n")
                        sys.stderr.flush()
                elif cmd.startswith("RESIZE "):
                    with pipeline_lock:
                        pending_resize = tuple(map(int, cmd.split()[1:]))
                elif cmd == "STOP":
                    stop_event.set()
                    break
        except Exception:
            pass
        finally:
            stop_event.set()

    ctrl_thread = threading.Thread(target=stdin_control_loop, daemon=True)
    ctrl_thread.start()

    sys.stderr.write(
        f"READY_ENCODED encoder={active_kind} codec={active_codec} "
        f"width={width} height={height} fps={fps} display={display_name}\n"
    )
    sys.stderr.flush()

    out = sys.stdout.buffer
    stdout_lock = threading.Lock()
    pull_timeout_ns = 100 * Gst.MSECOND
    gst_bus = pipeline.get_bus()
    exit_code = 0

    audio_sink_name = os.environ.get("QUICKMOTE_KIOSK_AUDIO_SINK", "").strip()
    audio_pipeline_ref = {"pipeline": None}
    audio_pipeline_lock = threading.Lock()
    audio_thread = None

    def audio_capture_loop():
        audio_pipeline = None
        try:
            _backend, audio_pipeline, audiosink = start_best_audio_pipeline(
                audio_sink_name
            )
            with audio_pipeline_lock:
                audio_pipeline_ref["pipeline"] = audio_pipeline
            if stop_event.is_set():
                return
            audio_bus = audio_pipeline.get_bus()
            while not stop_event.is_set():
                if hasattr(audiosink, "try_pull_sample"):
                    sample = audiosink.try_pull_sample(pull_timeout_ns)
                else:
                    sample = audiosink.emit("try-pull-sample", pull_timeout_ns)
                if sample is None:
                    if audio_bus is not None:
                        msg = audio_bus.pop_filtered(
                            Gst.MessageType.ERROR | Gst.MessageType.EOS
                        )
                        if msg is not None:
                            if msg.type == Gst.MessageType.ERROR:
                                err, _dbg = msg.parse_error()
                                sys.stderr.write(f"WARN audio_gst_error: {err}\n")
                                sys.stderr.flush()
                            break
                    continue

                buf = sample.get_buffer()
                if buf is None:
                    continue
                ok, map_info = buf.map(Gst.MapFlags.READ)
                if not ok:
                    continue
                try:
                    audio_payload = bytes(map_info.data)
                finally:
                    buf.unmap(map_info)

                if not audio_payload or len(audio_payload) > MAX_ENCODED_AUDIO_BYTES:
                    continue

                audio_header = struct.pack(
                    ">4sIIBBH",
                    ENCODED_AUDIO_MAGIC,
                    len(audio_payload),
                    48000,
                    2,
                    ENCODED_AUDIO_CODEC_OPUS,
                    0,
                )
                try:
                    with stdout_lock:
                        out.write(audio_header)
                        out.write(audio_payload)
                        out.flush()
                except (BrokenPipeError, OSError):
                    break
        except Exception as exc:
            sys.stderr.write(f"WARN audio_capture_unavailable: {exc}\n")
            sys.stderr.flush()
        finally:
            with audio_pipeline_lock:
                audio_pipeline_ref["pipeline"] = None
            if audio_pipeline is not None:
                try:
                    audio_pipeline.set_state(Gst.State.NULL)
                except Exception:
                    pass

    if audio_sink_name:
        audio_thread = threading.Thread(target=audio_capture_loop, daemon=True)
        audio_thread.start()

    def restart_capture(size):
        set_viewport(src_elem, pipeline.get_by_name("raw_caps"), active_kind, *size)
        if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            return False
        status, state, _ = pipeline.get_state(3 * Gst.SECOND)
        return status != Gst.StateChangeReturn.FAILURE and state == Gst.State.PLAYING

    def resize_interrupted():
        if stop_event.is_set():
            return True
        with pipeline_lock:
            return pending_resize is not None

    try:
        while not stop_event.is_set():
            with pipeline_lock:
                target, pending_resize = pending_resize, None
            current = (width, height)
            if target and target != current:
                # Restart just the encoder pipeline. The same Weston clients,
                # XTest connection, codec and frame sequence survive the change.
                pipeline.set_state(Gst.State.NULL)
                try:
                    resize_weston(
                        display_name,
                        current,
                        target,
                        should_abort=resize_interrupted,
                    )
                except Exception as exc:
                    sys.stderr.write(f"WARN resize failed: {exc}\n")
                    target = current
                if not restart_capture(target):
                    pipeline.set_state(Gst.State.NULL)
                    if target != current:
                        resize_weston(display_name, target, current)
                    if not restart_capture(current):
                        raise RuntimeError("failed to restore capture after resize")
                    target = current
                width, height = target
                # The marker travels ahead of the first new frame on the same
                # pipe. A separate stderr acknowledgement races the decoder.
                with stdout_lock:
                    out.write(struct.pack("<4sHH", b"QMSZ", width, height))
                    out.flush()
            if hasattr(appsink, "try_pull_sample"):
                sample = appsink.try_pull_sample(pull_timeout_ns)
            else:
                sample = appsink.emit("try-pull-sample", pull_timeout_ns)

            if sample is None:
                if gst_bus is not None:
                    msg = gst_bus.pop_filtered(
                        Gst.MessageType.ERROR | Gst.MessageType.EOS
                    )
                    if msg is not None:
                        if msg.type == Gst.MessageType.ERROR:
                            err, _dbg = msg.parse_error()
                            sys.stderr.write(f"GST_ERROR {err}\n")
                            sys.stderr.flush()
                            exit_code = 1
                        break
                continue

            buf = sample.get_buffer()
            if buf is None:
                continue

            now_ns = time.monotonic_ns()
            is_keyframe = not buf.has_flags(Gst.BufferFlags.DELTA_UNIT)
            flags = ENCODED_FRAME_FLAG_KEYFRAME if is_keyframe else 0
            if active_codec == "hevc":
                flags |= ENCODED_FRAME_FLAG_HEVC

            capture_us = 0
            encode_us = 0
            out_pts = buf.pts
            with arrivals_lock:
                if out_pts != Gst.CLOCK_TIME_NONE and out_pts in frame_arrivals_by_pts:
                    arrival_ns = frame_arrivals_by_pts.pop(out_pts)
                    stale_pts = [k for k in frame_arrivals_by_pts if k < out_pts]
                    for k in stale_pts:
                        frame_arrivals_by_pts.pop(k, None)
                else:
                    arrival_ns = last_arrival_ns[0]
            if arrival_ns is not None and now_ns >= arrival_ns:
                delta_us = (now_ns - arrival_ns) // 1000
                if delta_us < 5_000_000:
                    encode_us = int(delta_us)

            ok, map_info = buf.map(Gst.MapFlags.READ)
            if not ok:
                continue
            try:
                payload = bytes(map_info.data)
            finally:
                buf.unmap(map_info)

            if not payload or len(payload) > MAX_ENCODED_FRAME_BYTES:
                continue

            header = struct.pack(
                "<4sIQQI",
                ENCODED_FRAME_MAGIC,
                flags,
                capture_us,
                encode_us,
                len(payload),
            )
            try:
                with stdout_lock:
                    out.write(header)
                    out.write(payload)
                    out.flush()
            except (BrokenPipeError, OSError):
                break
    finally:
        stop_event.set()
        with pipeline_lock:
            active_refs["enc"] = None
            active_refs["appsink"] = None
        try:
            pipeline.set_state(Gst.State.NULL)
        except Exception:
            pass
        with audio_pipeline_lock:
            ap = audio_pipeline_ref["pipeline"]
            audio_pipeline_ref["pipeline"] = None
        if ap is not None:
            try:
                ap.set_state(Gst.State.NULL)
            except Exception:
                pass
        if audio_thread is not None:
            audio_thread.join(timeout=1.0)

    return exit_code


if __name__ == "__main__":
    sys.exit(main())
"#;

/// Configuration for Linux isolated single-app kiosk video capture and encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedKioskConfig {
    /// Virtual display width in pixels (must be even and at least 64; default `1280`).
    pub width: u32,
    /// Virtual display height in pixels (must be even and at least 64; default `800`).
    pub height: u32,
    /// Target capture and encode frame rate in frames per second (must be > 0; default `60`).
    pub fps: u32,
    /// Preferred GStreamer encoder selection strategy (default [`DirectEncoderPreference::Auto`]).
    pub encoder_preference: DirectEncoderPreference,
    /// Target video encoder bitrate in kilobits per second (must be > 0; default `12_000`).
    pub bitrate_kbps: u32,
    /// Keyframe interval (GOP size) in frames (must be > 0; default `120`).
    pub gop_size: u32,
    /// Whether to render the X11 mouse cursor into captured frames (default `false`).
    pub show_cursor: bool,
    /// Optional hard limit on total frames emitted before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Handshake timeout in seconds waiting for `READY_ENCODED` (`0` defaults to `15`).
    pub start_timeout_secs: u64,
}

impl Default for IsolatedKioskConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            fps: 60,
            encoder_preference: DirectEncoderPreference::Auto,
            bitrate_kbps: 12_000,
            gop_size: 120,
            show_cursor: false,
            max_frames: None,
            start_timeout_secs: DEFAULT_ISOLATED_START_TIMEOUT_SECS,
        }
    }
}

impl IsolatedKioskConfig {
    /// Validates dimensions, frame rate, bitrate, and GOP size.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::InvalidConfig`] if `width` or `height` is less than
    /// [`MIN_ISOLATED_KIOSK_DIMENSION`] (64) or odd, or if `fps`, `bitrate_kbps`, or `gop_size` is
    /// zero.
    pub fn validate(&self) -> Result<(), CaptureError> {
        validate_kiosk_dimensions(self.width, self.height)?;
        if self.fps == 0 {
            return Err(CaptureError::InvalidConfig(
                "isolated kiosk capture fps must be greater than zero".into(),
            ));
        }
        if self.bitrate_kbps == 0 {
            return Err(CaptureError::InvalidConfig(
                "isolated kiosk capture bitrate_kbps must be greater than zero".into(),
            ));
        }
        if self.gop_size == 0 {
            return Err(CaptureError::InvalidConfig(
                "isolated kiosk capture gop_size must be greater than zero".into(),
            ));
        }
        Ok(())
    }
}

fn validate_kiosk_dimensions(width: u32, height: u32) -> Result<(), CaptureError> {
    if width < MIN_ISOLATED_KIOSK_DIMENSION || height < MIN_ISOLATED_KIOSK_DIMENSION {
        return Err(CaptureError::InvalidConfig(format!(
            "isolated kiosk dimensions {width}x{height} must be at least {MIN_ISOLATED_KIOSK_DIMENSION}x{MIN_ISOLATED_KIOSK_DIMENSION}"
        )));
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(CaptureError::InvalidConfig(format!(
            "isolated kiosk dimensions {width}x{height} must be even for 4:2:0 encoding"
        )));
    }
    Ok(())
}

// The input and video workers stop independently. Xlib treats a broken display
// connection as fatal, so keep Xvfb alive through the last XCloseDisplay.
struct VirtualDisplay(#[cfg(target_os = "linux")] Child);

#[cfg(target_os = "linux")]
impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        terminate_and_reap(&mut self.0, Duration::from_millis(500));
    }
}

#[cfg(target_os = "linux")]
struct SpawnedApp {
    child: Child,
    own_process_group: bool,
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
enum AudioVirtualSinkBackend {
    PipeWire { node_id: u32 },
    PulseAudio { module_id: u32 },
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct AudioVirtualSink {
    sink_name: String,
    host_runtime_dir: Option<PathBuf>,
    backend: AudioVirtualSinkBackend,
}

#[cfg(target_os = "linux")]
impl AudioVirtualSink {
    fn create(sink_name: String, host_runtime_dir: Option<PathBuf>) -> Option<Self> {
        use std::process::{Command, Stdio};

        if command_exists_on_path("pw-cli") {
            let props = build_pw_cli_null_sink_props(&sink_name);
            let mut create_cmd = Command::new("pw-cli");
            if let Some(ref host_dir) = host_runtime_dir {
                create_cmd.env("XDG_RUNTIME_DIR", host_dir);
            }
            let create_ok = create_cmd
                .args(["create-node", "adapter", &props])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .is_ok_and(|out| out.status.success());
            if create_ok {
                for attempt in 0..5 {
                    let mut ls_cmd = Command::new("pw-cli");
                    if let Some(ref host_dir) = host_runtime_dir {
                        ls_cmd.env("XDG_RUNTIME_DIR", host_dir);
                    }
                    if let Ok(ls_out) = ls_cmd
                        .args(["ls", "Node"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .output()
                    {
                        if ls_out.status.success() {
                            let stdout = String::from_utf8_lossy(&ls_out.stdout);
                            if let Some(node_id) = parse_pw_cli_node_id(&stdout, &sink_name) {
                                return Some(Self {
                                    sink_name,
                                    host_runtime_dir,
                                    backend: AudioVirtualSinkBackend::PipeWire { node_id },
                                });
                            }
                        }
                    }
                    if attempt < 4 {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }

        if command_exists_on_path("pactl") {
            let mut load_cmd = Command::new("pactl");
            if let Some(ref host_dir) = host_runtime_dir {
                load_cmd.env("XDG_RUNTIME_DIR", host_dir);
            }
            if let Ok(out) = load_cmd
                .args([
                    "load-module",
                    "module-null-sink",
                    &format!("sink_name={sink_name}"),
                    "sink_properties=device.description=Quickmote-App",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Some(module_id) = parse_pactl_loaded_module_id(&stdout) {
                        return Some(Self {
                            sink_name,
                            host_runtime_dir,
                            backend: AudioVirtualSinkBackend::PulseAudio { module_id },
                        });
                    }
                }
            }
        }

        None
    }
}

#[cfg(target_os = "linux")]
impl Drop for AudioVirtualSink {
    fn drop(&mut self) {
        use std::process::{Command, Stdio};

        match self.backend {
            AudioVirtualSinkBackend::PipeWire { node_id } => {
                let mut cmd = Command::new("pw-cli");
                if let Some(ref host_dir) = self.host_runtime_dir {
                    cmd.env("XDG_RUNTIME_DIR", host_dir);
                }
                let _ = cmd
                    .args(["destroy", &node_id.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            AudioVirtualSinkBackend::PulseAudio { module_id } => {
                let mut cmd = Command::new("pactl");
                if let Some(ref host_dir) = self.host_runtime_dir {
                    cmd.env("XDG_RUNTIME_DIR", host_dir);
                }
                let _ = cmd
                    .args(["unload-module", &module_id.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

/// Live isolated Linux single-app kiosk session backed by `Xvfb` and `weston --shell=kiosk`.
///
/// Dropping this handle cleanly terminates any spawned applications, `weston`, and `Xvfb` (reaping
/// every child process so zero zombies remain) and removes the Wayland socket and lock files.
pub struct IsolatedKioskSession {
    x11_display: String,
    wayland_socket: String,
    xdg_runtime_dir: PathBuf,
    host_runtime_dir: Option<PathBuf>,
    host_wayland_socket: Option<PathBuf>,
    viewport: Arc<Mutex<(u32, u32)>>,
    xvfb: Arc<VirtualDisplay>,
    #[cfg(target_os = "linux")]
    session_seq: u64,
    #[cfg(target_os = "linux")]
    next_app_idx: usize,
    #[cfg(target_os = "linux")]
    weston: Option<Child>,
    #[cfg(target_os = "linux")]
    spawned_apps: Vec<SpawnedApp>,
    #[cfg(target_os = "linux")]
    systemd_scopes: Vec<String>,
    #[cfg(target_os = "linux")]
    extra_cleanup_dirs: Vec<PathBuf>,
    #[cfg(target_os = "linux")]
    audio_sink: Option<AudioVirtualSink>,
}

impl fmt::Debug for IsolatedKioskSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsolatedKioskSession")
            .field("x11_display", &self.x11_display)
            .field("wayland_socket", &self.wayland_socket)
            .field("xdg_runtime_dir", &self.xdg_runtime_dir)
            .field("host_runtime_dir", &self.host_runtime_dir)
            .field("host_wayland_socket", &self.host_wayland_socket)
            .field("viewport", &self.viewport)
            .finish()
    }
}

// libweston's compositor layout is versioned. Only load a module built for
// this Weston from Quickmote's own installation prefix.
#[cfg(target_os = "linux")]
fn cursor_module() -> Option<&'static Path> {
    static MODULE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    MODULE
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let bin = exe.parent()?;
            if bin.file_name()? != "bin" {
                return None;
            }
            let dir = bin.parent()?.join("lib/quickmote");
            if !dir.is_dir() {
                return None;
            }
            let version = std::process::Command::new("weston")
                .arg("--version")
                .output()
                .ok()?;
            if !version.status.success() {
                return None;
            }
            let version = std::str::from_utf8(&version.stdout)
                .ok()?
                .trim()
                .strip_prefix("weston ")?;
            let major = version.split_once('.')?.0.parse::<u32>().ok()?;
            let module = dir.join(format!("local-cursor-{major}.so"));
            module.is_file().then_some(module)
        })
        .as_deref()
}

impl IsolatedKioskSession {
    /// Whether this host can omit even app-provided Wayland cursors from the video.
    #[must_use]
    pub fn supports_local_cursor() -> bool {
        #[cfg(target_os = "linux")]
        {
            cursor_module().is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Returns `true` on Linux when the kiosk executables are present on `PATH`.
    /// Always returns `false` on non-Linux platforms.
    #[must_use]
    pub fn is_available() -> bool {
        #[cfg(not(target_os = "linux"))]
        {
            false
        }

        #[cfg(target_os = "linux")]
        {
            command_exists_on_path("Xvfb")
                && command_exists_on_path("weston")
                && command_exists_on_path("dbus-run-session")
                && command_exists_on_path("python3")
        }
    }

    /// Starts an isolated `Xvfb` + `weston --backend=x11 --shell=kiosk --xwayland` display at
    /// `width` x `height`.
    ///
    /// # Errors
    ///
    /// - On non-Linux platforms, immediately returns [`CaptureError::UnsupportedPlatform`].
    /// - On Linux, returns [`CaptureError::InvalidConfig`] for invalid dimensions,
    ///   [`CaptureError::BackendUnavailable`] if `Xvfb` or `weston` cannot start,
    ///   or [`CaptureError::Io`] on filesystem setup failures.
    pub fn start(width: u32, height: u32) -> Result<Self, CaptureError> {
        Self::start_with_client_cursor(width, height, Self::supports_local_cursor())
    }

    /// Starts a kiosk with the cursor mode agreed during session negotiation.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::start`], including a missing compositor
    /// module if the viewer was promised a cursor-free stream.
    pub fn start_with_client_cursor(
        width: u32,
        height: u32,
        client_cursor: bool,
    ) -> Result<Self, CaptureError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (width, height, client_cursor);
            Err(CaptureError::UnsupportedPlatform(
                "Linux isolated single-app kiosk capture is only supported on Linux".into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::start_linux(width, height, client_cursor)
        }
    }

    #[cfg(target_os = "linux")]
    fn start_linux(width: u32, height: u32, client_cursor: bool) -> Result<Self, CaptureError> {
        use std::fs::DirBuilder;
        use std::os::unix::fs::DirBuilderExt;
        use std::process::{Command, Stdio};

        validate_kiosk_dimensions(width, height)?;

        // Let the server reserve its own number and signal readiness. An existing
        // socket alone could belong to a different concurrently starting session.
        let mut xvfb = VirtualDisplay(
            Command::new("Xvfb")
                .args([
                    "-displayfd",
                    "1",
                    "-screen",
                    "0",
                    &format!(
                        "{}x{}x24",
                        width.max(MAX_KIOSK_VIEWPORT.0),
                        height.max(MAX_KIOSK_VIEWPORT.1)
                    ),
                    "-nolisten",
                    "tcp",
                    "-noreset",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| {
                    CaptureError::BackendUnavailable(format!("failed to spawn Xvfb: {err}"))
                })?,
        );
        let stdout = xvfb.0.stdout.take().expect("piped Xvfb display number");
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            let mut line = String::new();
            if BufReader::new(stdout).read_line(&mut line).is_ok() {
                if let Ok(number) = line.trim().parse::<u32>() {
                    let _ = ready_tx.send(number);
                }
            }
        });
        let display_num = ready_rx.recv_timeout(XVFB_STARTUP_TIMEOUT).map_err(|_| {
            CaptureError::BackendUnavailable("Xvfb did not report a ready display".into())
        })?;
        let x11_display = format!(":{display_num}");
        let seq = SESSION_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
        let session_dir_name = format!("qm-app-{}-{seq}", std::process::id());
        let host_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir());
        let wayland_socket =
            allocate_wayland_socket_name(host_runtime_dir.as_deref(), std::process::id(), seq);
        let xdg_runtime_dir = host_runtime_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
            .join(&session_dir_name);
        // Never reuse or remove a pre-existing runtime directory.
        DirBuilder::new()
            .mode(0o700)
            .create(&xdg_runtime_dir)
            .map_err(|err| {
                CaptureError::Io(format!("failed to create private runtime directory: {err}"))
            })?;

        // Best-effort silent virtual audio sink so isolated apps never play on host speakers
        // and audio can be captured independently of host desktop audio.
        let audio_sink = AudioVirtualSink::create(
            isolated_audio_sink_name(std::process::id(), seq),
            host_runtime_dir.clone(),
        );
        if audio_sink.is_some() {
            if let Some(ref host_dir) = host_runtime_dir {
                link_user_audio_runtime(host_dir, &xdg_runtime_dir);
            }
        }

        // Confined Snap apps only permit Wayland sockets matching
        // `/run/user/<uid>/wayland-<N>` directly in the user's runtime directory.
        // Bind Weston there and symlink into the private runtime directory so native,
        // Flatpak, and Snap clients all connect to this isolated compositor without
        // exposing the host desktop's `wayland-0` or X11 display.
        let host_wayland_socket = host_runtime_dir
            .as_ref()
            .map(|host_dir| host_dir.join(&wayland_socket));
        let weston_socket_arg = match host_wayland_socket.as_ref() {
            Some(path) => path.to_string_lossy().into_owned(),
            None => wayland_socket.clone(),
        };

        let mut session = Self {
            x11_display: x11_display.clone(),
            wayland_socket: wayland_socket.clone(),
            xdg_runtime_dir: xdg_runtime_dir.clone(),
            host_runtime_dir: host_runtime_dir.clone(),
            host_wayland_socket: host_wayland_socket.clone(),
            viewport: Arc::new(Mutex::new((width, height))),
            xvfb: Arc::new(xvfb),
            session_seq: seq,
            next_app_idx: 0,
            weston: None,
            spawned_apps: Vec::new(),
            systemd_scopes: Vec::new(),
            extra_cleanup_dirs: Vec::new(),
            audio_sink,
        };

        let cursor_mod = if client_cursor {
            Some(cursor_module().ok_or_else(|| {
                CaptureError::BackendUnavailable("Missing Weston local cursor module".into())
            })?)
        } else {
            None
        };
        let wayland_socket_path = host_wayland_socket
            .clone()
            .unwrap_or_else(|| xdg_runtime_dir.join(&wayland_socket));

        // Always use Weston's Pixman (`wl_shm`) renderer on `Xvfb`.
        // `Xvfb` has no DRI3/DRM device, so Weston's `gl-renderer.so` falls back to
        // software `llvmpipe` while still advertising `zwp_linux_dmabuf_v1` without a
        // DRM rendering device. Hardware Vulkan/EGL clients (such as Zed's `gpui_wgpu`)
        // then submit hardware GPU DMA-BUFs that `llvmpipe` reads via CPU `mmap`
        // without GPU fence synchronization, causing severe diagonal tearing, partial
        // frames, and black-screen flickering on every repaint.
        let weston_args = build_weston_kiosk_args(width, height, &weston_socket_arg, cursor_mod);
        let mut weston = Command::new("weston")
            .args(&weston_args)
            .env("DISPLAY", &x11_display)
            .env("XDG_RUNTIME_DIR", &xdg_runtime_dir)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                CaptureError::BackendUnavailable(format!("failed to spawn weston kiosk: {err}"))
            })?;

        let weston_deadline = Instant::now() + WESTON_STARTUP_TIMEOUT;
        loop {
            if std::os::unix::net::UnixStream::connect(&wayland_socket_path).is_ok() {
                break;
            }
            match weston.try_wait() {
                Ok(Some(status)) => {
                    return Err(CaptureError::BackendUnavailable(format!(
                        "weston kiosk exited prematurely ({status})"
                    )));
                }
                Ok(None) => {}
                Err(err) => {
                    terminate_and_reap(&mut weston, Duration::from_millis(200));
                    return Err(CaptureError::Io(format!(
                        "failed polling weston kiosk status: {err}"
                    )));
                }
            }
            if Instant::now() >= weston_deadline {
                terminate_and_reap(&mut weston, Duration::from_millis(300));
                return Err(CaptureError::BackendUnavailable(format!(
                    "timed out waiting {}s for weston Wayland socket {}",
                    WESTON_STARTUP_TIMEOUT.as_secs(),
                    wayland_socket_path.display()
                )));
            }
            thread::sleep(Duration::from_millis(25));
        }

        if let Some(ref host_sock) = host_wayland_socket {
            std::os::unix::fs::symlink(host_sock, xdg_runtime_dir.join(&wayland_socket)).map_err(
                |err| {
                    terminate_and_reap(&mut weston, Duration::from_millis(300));
                    CaptureError::Io(format!(
                        "failed to link isolated Wayland socket into runtime dir: {err}"
                    ))
                },
            )?;
        }

        session.weston = Some(weston);
        Ok(session)
    }

    /// Retains the X server until an external input connection has closed.
    pub fn display_guard(&self) -> Arc<dyn Send + Sync> {
        self.xvfb.clone()
    }

    /// Returns the isolated X11 display name (e.g., `":90"`).
    #[must_use]
    pub fn x11_display(&self) -> &str {
        &self.x11_display
    }

    /// Returns the isolated Weston Wayland socket name (e.g., `"wayland-100"`).
    #[must_use]
    pub fn wayland_socket(&self) -> &str {
        &self.wayland_socket
    }

    /// Allocates an unused `wayland-<N>` socket name in the `100..=899` range so confined Snap
    /// apps (whose AppArmor `wayland` plug permits `/run/user/<uid>/wayland-[0-9]*`) can connect
    /// without ever colliding with physical desktop compositors (`wayland-0`..`wayland-99`).
    #[must_use]
    pub fn allocate_wayland_socket_name(
        host_runtime_dir: Option<&Path>,
        pid: u32,
        seq: u64,
    ) -> String {
        allocate_wayland_socket_name(host_runtime_dir, pid, seq)
    }

    /// Returns `true` when `program` + `args` launch a Snap package (directly via `/snap/bin/...`,
    /// `snap run ...`, or wrapped in `env VAR=VAL ...`).
    #[must_use]
    pub fn is_snap_invocation(program: &str, args: &[String]) -> bool {
        is_snap_invocation(program, args)
    }

    /// Resolves the Snap systemd scope tag (`snap.<pkg>.<app>`) for Snap invocations so `snapd`
    /// accepts the cgroup when running inside an isolated `dbus-run-session`.
    #[must_use]
    pub fn snap_scope_tag(program: &str, args: &[String]) -> Option<String> {
        snap_scope_tag(program, args)
    }

    /// Returns the `XDG_RUNTIME_DIR` containing [`Self::wayland_socket`].
    #[must_use]
    pub fn xdg_runtime_dir(&self) -> &Path {
        &self.xdg_runtime_dir
    }

    /// Returns the per-session silent virtual audio sink name when available on Linux.
    #[must_use]
    pub fn audio_sink_name(&self) -> Option<&str> {
        #[cfg(target_os = "linux")]
        {
            self.audio_sink.as_ref().map(|s| s.sink_name.as_str())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Returns the isolated display width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.viewport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
    }

    /// Returns the isolated display height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.viewport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    /// Live input bounds, committed only after the capture bridge accepts a resize.
    #[must_use]
    pub fn viewport(&self) -> Arc<Mutex<(u32, u32)>> {
        Arc::clone(&self.viewport)
    }

    /// Builds the isolated launch command, argument vector, and environment variable overrides for
    /// running `program` inside the nested Weston kiosk session.
    ///
    /// - Always injects Wayland-first environment variables (`WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`,
    ///   `GDK_BACKEND=wayland,x11`, `QT_QPA_PLATFORM=wayland;xcb`, `MOZ_ENABLE_WAYLAND=1`,
    ///   `ELECTRON_OZONE_PLATFORM_HINT=wayland`, `NIXOS_OZONE_WL=1`).
    /// - For Flatpak invocations (`flatpak run ...` or `.../flatpak run ...`), injects
    ///   `--die-with-parent`, `--socket=wayland`, and `--env=...` Wayland overrides directly
    ///   after `"run"` when not already present.
    /// - For recognized Electron/Chromium, Firefox, Zed, and terminal applications, injects
    ///   isolation and foreground-stay flags.
    #[must_use]
    pub fn build_isolated_app_command(
        program: &str,
        args: &[String],
        wayland_socket: &str,
        xdg_runtime_dir: &Path,
    ) -> (String, Vec<String>, Vec<(String, String)>) {
        Self::build_isolated_app_command_with_host_runtime(
            program,
            args,
            wayland_socket,
            xdg_runtime_dir,
            None,
        )
    }

    /// Same as [`Self::build_isolated_app_command`], additionally using `host_runtime_dir` (e.g.
    /// `/run/user/<uid>`) for Snap confinement (`XDG_RUNTIME_DIR` and AppArmor-permitted Firefox
    /// Snap temporary profile paths under `/run/user/<uid>/snap.firefox/...`).
    #[must_use]
    pub fn build_isolated_app_command_with_host_runtime(
        program: &str,
        args: &[String],
        wayland_socket: &str,
        xdg_runtime_dir: &Path,
        host_runtime_dir: Option<&Path>,
    ) -> (String, Vec<String>, Vec<(String, String)>) {
        Self::build_isolated_app_command_with_audio_sink(
            program,
            args,
            wayland_socket,
            xdg_runtime_dir,
            host_runtime_dir,
            None,
        )
    }

    /// Same as [`Self::build_isolated_app_command_with_host_runtime`], additionally routing the
    /// launched application's audio output into a per-session silent virtual sink when `audio_sink`
    /// is `Some(sink_name)`.
    #[must_use]
    pub fn build_isolated_app_command_with_audio_sink(
        program: &str,
        args: &[String],
        wayland_socket: &str,
        xdg_runtime_dir: &Path,
        host_runtime_dir: Option<&Path>,
        audio_sink: Option<&str>,
    ) -> (String, Vec<String>, Vec<(String, String)>) {
        let (effective_program, effective_args, effective_arg_offset) =
            unwrap_env_command(program, args);
        let is_flatpak = effective_program == "flatpak" || effective_program.ends_with("/flatpak");
        let is_snap = is_snap_invocation(program, args);
        let is_zed = looks_like_zed(effective_program, effective_args, is_flatpak, is_snap);

        // Confined Snaps expect `/run/user/<uid>` as `XDG_RUNTIME_DIR` (avoiding document-portal
        // FUSE mounts in our private dir) while staying isolated on our private `WAYLAND_DISPLAY`
        // and private abstract `DBUS_SESSION_BUS_ADDRESS`.
        let effective_xdg_runtime = if is_snap {
            host_runtime_dir.unwrap_or(xdg_runtime_dir)
        } else {
            xdg_runtime_dir
        };

        let mut env = vec![
            ("WAYLAND_DISPLAY".to_string(), wayland_socket.to_string()),
            (
                "XDG_RUNTIME_DIR".to_string(),
                effective_xdg_runtime.to_string_lossy().into_owned(),
            ),
            ("GDK_BACKEND".to_string(), "wayland,x11".to_string()),
            ("QT_QPA_PLATFORM".to_string(), "wayland;xcb".to_string()),
            ("MOZ_ENABLE_WAYLAND".to_string(), "1".to_string()),
            (
                "ELECTRON_OZONE_PLATFORM_HINT".to_string(),
                "wayland".to_string(),
            ),
            ("NIXOS_OZONE_WL".to_string(), "1".to_string()),
        ];

        if is_zed {
            // Isolated Weston runs with `--use-pixman` (`wl_shm`), so GPUI selects
            // Mesa's software Vulkan (`llvmpipe`) adapter instead of racing hardware
            // DMA-BUFs against CPU compositing. Allow emulated GPU so Zed starts cleanly.
            env.push(("ZED_ALLOW_EMULATED_GPU".to_string(), "1".to_string()));
        }

        if let Some(sink_name) = audio_sink.filter(|s| !s.is_empty()) {
            if !is_snap {
                let pulse_sock = xdg_runtime_dir.join("pulse/native");
                env.push((
                    "PULSE_SERVER".to_string(),
                    format!("unix:{}", pulse_sock.display()),
                ));
            }
            env.push(("PULSE_SINK".to_string(), sink_name.to_string()));
            env.push(("PIPEWIRE_NODE".to_string(), sink_name.to_string()));
        }

        let mut out_args = if is_flatpak
            && effective_args.first().map(String::as_str) == Some("run")
        {
            let run_idx = effective_arg_offset;
            let mut injected = Vec::with_capacity(args.len() + 9);
            injected.extend_from_slice(&args[..=run_idx]);

            let mut flatpak_overrides: Vec<(&str, String)> = vec![
                ("--die-with-parent", "--die-with-parent".to_string()),
                ("--socket=wayland", "--socket=wayland".to_string()),
                (
                    "--env=WAYLAND_DISPLAY=",
                    format!("--env=WAYLAND_DISPLAY={wayland_socket}"),
                ),
                (
                    "--env=GDK_BACKEND=",
                    "--env=GDK_BACKEND=wayland".to_string(),
                ),
                (
                    "--env=MOZ_ENABLE_WAYLAND=",
                    "--env=MOZ_ENABLE_WAYLAND=1".to_string(),
                ),
                (
                    "--env=ELECTRON_OZONE_PLATFORM_HINT=",
                    "--env=ELECTRON_OZONE_PLATFORM_HINT=wayland".to_string(),
                ),
            ];

            if is_zed {
                flatpak_overrides.push((
                    "--env=ZED_ALLOW_EMULATED_GPU=",
                    "--env=ZED_ALLOW_EMULATED_GPU=1".to_string(),
                ));
            }

            if let Some(sink_name) = audio_sink.filter(|s| !s.is_empty()) {
                flatpak_overrides.push(("--socket=pulseaudio", "--socket=pulseaudio".to_string()));
                flatpak_overrides
                    .push(("--env=PULSE_SINK=", format!("--env=PULSE_SINK={sink_name}")));
                flatpak_overrides.push((
                    "--env=PIPEWIRE_NODE=",
                    format!("--env=PIPEWIRE_NODE={sink_name}"),
                ));
            }

            for (prefix, flag) in flatpak_overrides {
                let already_set = args[run_idx + 1..].iter().any(|existing| {
                    if prefix.ends_with('=') {
                        existing.starts_with(prefix)
                    } else {
                        existing == prefix
                    }
                });
                if !already_set {
                    injected.push(flag);
                }
            }

            injected.extend_from_slice(&args[run_idx + 1..]);
            injected
        } else {
            args.to_vec()
        };

        // Avoid forwarding the request to a running instance on the physical
        // desktop. Flatpak and Snap sandboxes use private `/tmp` and block host
        // runtime subdirectories.
        let profile = if is_flatpak || is_snap {
            format!("/tmp/{wayland_socket}-profile")
        } else {
            xdg_runtime_dir
                .join("profile")
                .to_string_lossy()
                .into_owned()
        };
        let eff_basename = effective_program
            .rsplit('/')
            .next()
            .unwrap_or(effective_program);
        let is_snap_firefox = is_snap
            && (matches!(eff_basename, "firefox" | "firefox-esr")
                || (eff_basename == "snap"
                    && effective_args.first().map(String::as_str) == Some("run")
                    && effective_args
                        .iter()
                        .skip(1)
                        .any(|arg| arg == "firefox" || arg.starts_with("firefox."))));
        if looks_like_electron_or_chromium(effective_program, effective_args) {
            set_launch_option_from(
                &mut out_args,
                effective_arg_offset,
                "--user-data-dir",
                &profile,
            );
            set_launch_option_from(
                &mut out_args,
                effective_arg_offset,
                "--ozone-platform",
                "wayland",
            );
        } else if matches!(eff_basename, "firefox" | "firefox-esr")
            || (is_flatpak
                && effective_args
                    .iter()
                    .any(|arg| arg == "org.mozilla.firefox"))
            || is_snap_firefox
        {
            if !out_args[effective_arg_offset..]
                .iter()
                .any(|arg| arg == "--no-remote")
            {
                out_args.push("--no-remote".into());
            }
            let has_profile_flag = out_args[effective_arg_offset..]
                .iter()
                .any(|arg| matches!(arg.as_str(), "--profile" | "-profile" | "-P"));
            if !has_profile_flag {
                if is_snap_firefox {
                    // Firefox Snap's AppArmor profile permits `/run/user/<uid>/snap.firefox/**`
                    // (tmpfs), keeping the temporary profile isolated without touching the user's
                    // real profile in `~/snap/firefox/common/.mozilla/firefox/`.
                    if let Some(host_dir) = host_runtime_dir {
                        let session_tag = xdg_runtime_dir
                            .file_name()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(wayland_socket);
                        let snap_profile = host_dir
                            .join("snap.firefox")
                            .join(format!("qm-prof-{session_tag}"));
                        out_args.extend([
                            "--profile".into(),
                            snap_profile.to_string_lossy().into_owned(),
                        ]);
                    }
                } else if !is_flatpak {
                    out_args.extend(["--profile".into(), profile]);
                }
            }
        } else if is_zed {
            // Zed's CLI wrapper detaches immediately and exits 0, which causes dbus-run-session
            // to tear down the private bus while zed-editor is starting. Keep it attached.
            if !out_args[effective_arg_offset..]
                .iter()
                .any(|arg| arg == "--foreground")
            {
                if is_flatpak || (is_snap && eff_basename == "snap") {
                    out_args.push("--foreground".into());
                } else {
                    ensure_launch_flag_from(
                        &mut out_args,
                        effective_arg_offset,
                        "--foreground",
                        &[],
                    );
                }
            }
        } else if matches!(eff_basename, "gnome-terminal" | "gnome-terminal.real") {
            // Keep the client alive until the window closes so dbus-run-session stays running.
            ensure_launch_flag_from(&mut out_args, effective_arg_offset, "--wait", &[]);
        } else if eff_basename == "ptyxis" {
            // Run an independent instance inside the isolated kiosk session.
            ensure_launch_flag_from(&mut out_args, effective_arg_offset, "--standalone", &["-s"]);
        }

        (program.to_string(), out_args, env)
    }

    /// Spawns an application strictly inside this isolated Weston kiosk session.
    ///
    /// Removes `DISPLAY` from the child's environment so the launched application cannot escape
    /// onto the host desktop's X11/XWayland server. Spawned children are tracked and cleanly
    /// terminated and reaped when the session is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::UnsupportedPlatform`] on non-Linux hosts or [`CaptureError::Io`]
    /// if spawning the child process fails.
    pub fn spawn_app(&mut self, program: &str, args: &[String]) -> Result<(), CaptureError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (program, args);
            Err(CaptureError::UnsupportedPlatform(
                "spawning isolated kiosk applications is only supported on Linux".into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};

            // dbus-run-session can start successfully even if its child cannot exec.
            let (effective_program, _, _) = unwrap_env_command(program, args);
            if !command_exists_on_path(program) || !command_exists_on_path(effective_program) {
                return Err(CaptureError::BackendUnavailable(
                    "isolated app executable is unavailable".into(),
                ));
            }

            // Reap any previously spawned child processes that already exited.
            // Keep non-systemd process-group handles so teardown can still signal `-pgid`.
            self.spawned_apps.retain_mut(|app| {
                app.own_process_group || matches!(app.child.try_wait(), Ok(None))
            });

            // Only expose `<xdg_runtime_dir>/systemd` for terminals (`ptyxis`, `gnome-terminal`)
            // that require `systemd-run --user --scope` internally. Keeping it absent for Flatpak
            // prevents `flatpak run` from escaping Quickmote's scope into a sibling cgroup.
            if app_needs_user_systemd_runtime(program, args) {
                if let Some(ref host_dir) = self.host_runtime_dir {
                    link_user_systemd_runtime(host_dir, &self.xdg_runtime_dir);
                }
            }

            let audio_sink_name = self.audio_sink_name().map(ToString::to_string);
            let (cmd_program, cmd_args, cmd_env) = Self::build_isolated_app_command_with_audio_sink(
                program,
                args,
                &self.wayland_socket,
                &self.xdg_runtime_dir,
                self.host_runtime_dir.as_deref(),
                audio_sink_name.as_deref(),
            );

            if let Some(pos) = cmd_args.iter().position(|arg| arg == "--profile") {
                if let Some(profile_str) = cmd_args.get(pos + 1) {
                    use std::fs::DirBuilder;
                    use std::os::unix::fs::DirBuilderExt;

                    let profile_path = PathBuf::from(profile_str);
                    if let Some(parent) = profile_path.parent() {
                        if !parent.exists() {
                            DirBuilder::new()
                                .recursive(true)
                                .mode(0o700)
                                .create(parent)
                                .map_err(|err| {
                                    CaptureError::Io(format!(
                                        "failed to create kiosk profile parent: {err}"
                                    ))
                                })?;
                        }
                    }
                    if !profile_path.exists() {
                        DirBuilder::new()
                            .recursive(true)
                            .mode(0o700)
                            .create(&profile_path)
                            .map_err(|err| {
                                CaptureError::Io(format!("failed to create kiosk profile: {err}"))
                            })?;
                    }
                    if !profile_path.starts_with(&self.xdg_runtime_dir) {
                        self.extra_cleanup_dirs.push(profile_path);
                    }
                }
            }

            // Use a unified isolated abstract D-Bus config for all apps:
            // - Abstract socket (`@/tmp/dbus-qm-...`) crosses Snap's private `/tmp` namespace
            //   and matches AppArmor's `dbus-session-strict` rule while staying UID-authenticated.
            // - Denying secrets/keyring destinations prevents newly activated locked keyrings
            //   from popping up modal "Unlock Login Keyring" prompts or crashing apps like Zed.
            let app_idx = self.next_app_idx;
            self.next_app_idx = self.next_app_idx.saturating_add(1);
            let dbus_conf_path =
                write_kiosk_dbus_config(&self.xdg_runtime_dir, &self.wayland_socket, app_idx);

            // Wrap EVERY isolated app (Snap, Flatpak, and native) inside a Quickmote-owned
            // systemd user scope whenever `systemd/private` and `systemd-run` are available.
            // Stopping the scope tears down the entire cgroup (`dbus-daemon`, portals,
            // `gvfsd-fuse`, `bwrap`, browser content procs) with zero leaked `inotify` instances.
            let can_wrap_systemd_scope = self
                .host_runtime_dir
                .as_ref()
                .is_some_and(|dir| dir.join("systemd/private").exists())
                && command_exists_on_path("systemd-run");

            const STRIPPED_ENV: &[&str] = &[
                "DISPLAY",
                "XAUTHORITY",
                "WAYLAND_SOCKET",
                "DBUS_SESSION_BUS_ADDRESS",
                "DBUS_STARTER_ADDRESS",
                "DBUS_STARTER_BUS_TYPE",
                "DESKTOP_STARTUP_ID",
                "XDG_ACTIVATION_TOKEN",
                "VSCODE_IPC_HOOK_CLI",
            ];

            let (mut cmd, created_scope, own_process_group) = if can_wrap_systemd_scope {
                let snap_uuid = generate_scope_uuid();
                let unit_name = build_app_scope_unit_name(
                    program,
                    args,
                    std::process::id(),
                    self.session_seq,
                    app_idx,
                    &snap_uuid,
                );
                let scope_args = build_systemd_run_scope_args(
                    &unit_name,
                    STRIPPED_ENV,
                    &cmd_env,
                    dbus_conf_path.as_deref(),
                    &cmd_program,
                    &cmd_args,
                );
                let mut c = Command::new("systemd-run");
                if let Some(ref host_dir) = self.host_runtime_dir {
                    c.env("XDG_RUNTIME_DIR", host_dir);
                }
                c.args(&scope_args);
                (c, Some(unit_name), false)
            } else {
                use std::os::unix::process::CommandExt;

                // Non-systemd fallback (Docker/headless): isolate in its own process group so
                // teardown signals `-pgid` without relying on `PR_SET_PDEATHSIG` (which misfires
                // on Tokio's `spawn_blocking` thread pool).
                let mut c = Command::new("dbus-run-session");
                if let Some(ref conf_path) = dbus_conf_path {
                    c.arg(format!("--config-file={}", conf_path.display()));
                }
                c.arg("--").arg(&cmd_program).args(&cmd_args);
                for var in STRIPPED_ENV {
                    c.env_remove(var);
                }
                for (key, value) in cmd_env {
                    c.env(key, value);
                }
                c.process_group(0);
                (c, None, true)
            };

            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());

            let child = cmd.spawn().map_err(|err| {
                CaptureError::Io(format!(
                    "failed to spawn isolated kiosk app `{cmd_program}`: {err}"
                ))
            })?;
            if let Some(unit_name) = created_scope {
                self.systemd_scopes.push(unit_name);
            }
            self.spawned_apps.push(SpawnedApp {
                child,
                own_process_group,
            });
            Ok(())
        }
    }
}

impl Drop for IsolatedKioskSession {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};

            // 1. Stop every systemd user scope first (TimeoutStopSec=2s, CollectMode=inactive-or-failed)
            // so all descendants in the cgroup (`dbus-daemon`, portals, `gvfsd-fuse`, `bwrap`, app procs)
            // exit and release FUSE mounts and `inotify` instances promptly.
            for unit in self.systemd_scopes.drain(..).rev() {
                let mut stop = Command::new("systemctl");
                if let Some(ref host_dir) = self.host_runtime_dir {
                    stop.env("XDG_RUNTIME_DIR", host_dir);
                }
                let _ = stop
                    .args(["--user", "stop", &unit])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }

            // 2. Terminate and reap direct spawned app handles (signaling `-pgid` when not in a scope).
            for mut app in self.spawned_apps.drain(..).rev() {
                if app.own_process_group {
                    terminate_and_reap_process_group(&mut app.child, Duration::from_millis(300));
                } else {
                    terminate_and_reap(&mut app.child, Duration::from_millis(300));
                }
            }

            // 3. Terminate and reap Weston.
            if let Some(mut weston) = self.weston.take() {
                terminate_and_reap(&mut weston, Duration::from_millis(500));
            }

            // 4. Destroy the per-session silent virtual audio sink.
            drop(self.audio_sink.take());

            // 5. Unmount both `doc` (`fuse.portal`) and `gvfs` (`fuse.gvfsd-fuse`) FUSE mounts
            // cleanly before removing the private runtime directory.
            unmount_fuse_mount(&self.xdg_runtime_dir.join("doc"));
            unmount_fuse_mount(&self.xdg_runtime_dir.join("gvfs"));

            // 6. Clean up temporary profiles, sockets, symlinks (never deleting host targets), and runtime dir.
            for dir in self.extra_cleanup_dirs.drain(..) {
                let _ = std::fs::remove_dir_all(&dir);
            }
            let _ = std::fs::remove_file(self.xdg_runtime_dir.join(&self.wayland_socket));
            if let Some(ref host_sock) = self.host_wayland_socket {
                let _ = std::fs::remove_file(host_sock);
                let mut lock_os = host_sock.as_os_str().to_os_string();
                lock_os.push(".lock");
                let _ = std::fs::remove_file(PathBuf::from(lock_os));
            }
            let _ = std::fs::remove_file(self.xdg_runtime_dir.join("systemd"));
            let _ = std::fs::remove_file(self.xdg_runtime_dir.join("pulse/native"));
            let _ = std::fs::remove_file(self.xdg_runtime_dir.join("pipewire-0"));
            let _ = std::fs::remove_dir_all(&self.xdg_runtime_dir);
        }
    }
}

fn allocate_wayland_socket_name(host_runtime_dir: Option<&Path>, pid: u32, seq: u64) -> String {
    const MIN_ID: u64 = 100;
    const SPAN: u64 = 800;
    let start_offset = (u64::from(pid).wrapping_mul(17).wrapping_add(seq)) % SPAN;
    for step in 0..SPAN {
        let candidate_id = MIN_ID + ((start_offset + step) % SPAN);
        let name = format!("wayland-{candidate_id}");
        let available = match host_runtime_dir {
            Some(dir) => {
                let sock = dir.join(&name);
                let lock = dir.join(format!("{name}.lock"));
                std::fs::symlink_metadata(&sock).is_err()
                    && std::fs::symlink_metadata(&lock).is_err()
            }
            None => true,
        };
        if available {
            return name;
        }
    }
    format!("wayland-{}", MIN_ID + start_offset)
}

fn unwrap_env_command<'a>(program: &'a str, args: &'a [String]) -> (&'a str, &'a [String], usize) {
    let basename = program.rsplit('/').next().unwrap_or(program);
    if basename != "env" {
        return (program, args, 0);
    }
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--" {
            i += 1;
            break;
        }
        if matches!(tok, "-u" | "--unset" | "-C" | "--chdir") {
            i += 2;
            continue;
        }
        if tok.starts_with('-') || tok.contains('=') {
            i += 1;
            continue;
        }
        break;
    }
    if let Some(wrapped) = args.get(i) {
        (wrapped.as_str(), &args[i + 1..], i + 1)
    } else {
        (program, args, 0)
    }
}

fn is_snap_invocation(program: &str, args: &[String]) -> bool {
    snap_scope_tag(program, args).is_some()
}

fn snap_scope_tag(program: &str, args: &[String]) -> Option<String> {
    fn format_tag(raw_target: &str) -> Option<String> {
        let trimmed = raw_target.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (pkg, app) = match trimmed.split_once('.') {
            Some((p, a)) if !p.is_empty() && !a.is_empty() => (p, a),
            _ => (trimmed, trimmed),
        };
        let valid = |s: &str| {
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
        };
        if valid(pkg) && valid(app) {
            Some(format!("snap.{pkg}.{app}"))
        } else {
            None
        }
    }

    let (eff_prog, eff_args, _) = unwrap_env_command(program, args);
    if let Some(name) = eff_prog
        .strip_prefix("/snap/bin/")
        .or_else(|| eff_prog.strip_prefix("/var/lib/snapd/snap/bin/"))
    {
        return format_tag(name);
    }
    let basename = eff_prog.rsplit('/').next().unwrap_or(eff_prog);
    if basename == "snap" && eff_args.first().map(String::as_str) == Some("run") {
        let mut i = 1;
        while i < eff_args.len() {
            let tok = eff_args[i].as_str();
            if tok == "--" {
                i += 1;
                break;
            }
            if matches!(tok, "--timer" | "--command" | "--hook" | "--strace") {
                i += 2;
                continue;
            }
            if tok.starts_with('-') {
                i += 1;
                continue;
            }
            return format_tag(tok);
        }
        if let Some(target) = eff_args.get(i) {
            return format_tag(target);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn build_weston_kiosk_args(
    width: u32,
    height: u32,
    weston_socket_arg: &str,
    cursor_mod: Option<&Path>,
) -> Vec<String> {
    let mut args = Vec::with_capacity(11);
    if let Some(module) = cursor_mod {
        args.push(format!("--modules={}", module.display()));
    }
    args.extend([
        "--no-config".to_string(),
        "--debug".to_string(),
        "--backend=x11-backend.so".to_string(),
        "--shell=kiosk-shell.so".to_string(),
        "--idle-time=0".to_string(),
        "--use-pixman".to_string(),
        "--xwayland".to_string(),
        format!("--socket={weston_socket_arg}"),
        format!("--width={width}"),
        format!("--height={height}"),
    ]);
    args
}

fn looks_like_zed(
    effective_program: &str,
    effective_args: &[String],
    is_flatpak: bool,
    is_snap: bool,
) -> bool {
    let basename = effective_program
        .rsplit('/')
        .next()
        .unwrap_or(effective_program);
    if matches!(
        basename,
        "zed" | "zed-editor" | "zed-wrapper" | "zed-preview" | "zed-nightly"
    ) {
        return true;
    }
    if is_flatpak
        && effective_args.iter().any(|arg| {
            arg == "dev.zed.Zed"
                || arg.starts_with("dev.zed.Zed-")
                || arg == "--command=zed-wrapper"
                || arg == "--command=zed"
        })
    {
        return true;
    }
    if is_snap
        && basename == "snap"
        && effective_args.first().map(String::as_str) == Some("run")
        && effective_args
            .iter()
            .skip(1)
            .any(|arg| arg == "zed" || arg.starts_with("zed."))
    {
        return true;
    }
    false
}

#[cfg(target_os = "linux")]
fn generate_scope_uuid() -> String {
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/random/uuid") {
        let trimmed = raw.trim();
        if trimmed.len() == 36 && trimmed.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return trimmed.to_string();
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SESSION_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    let hi = (nanos as u64) ^ (u64::from(std::process::id()) << 32);
    let lo = ((nanos >> 64) as u64) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (hi >> 32) as u32,
        ((hi >> 16) & 0xffff) as u16,
        (hi & 0x0fff) as u16,
        0x8000 | (((lo >> 48) & 0x3fff) as u16),
        lo & 0x0000_ffff_ffff_ffff
    )
}

#[cfg(target_os = "linux")]
fn write_kiosk_dbus_config(
    kiosk_runtime_dir: &Path,
    wayland_socket: &str,
    app_index: usize,
) -> Option<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;

    let conf_path = kiosk_runtime_dir.join(format!("dbus-session-{app_index}.conf"));
    let abstract_name = format!(
        "/tmp/dbus-qm-{}-{wayland_socket}-{app_index}",
        std::process::id()
    );
    let contents = format!(
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n\
         \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
         <busconfig>\n\
           <type>session</type>\n\
           <keep_umask/>\n\
           <listen>unix:abstract={abstract_name}</listen>\n\
           <auth>EXTERNAL</auth>\n\
           <standard_session_servicedirs />\n\
           <policy context=\"default\">\n\
             <allow send_destination=\"*\" eavesdrop=\"true\"/>\n\
             <allow eavesdrop=\"true\"/>\n\
             <allow own=\"*\"/>\n\
             <deny send_destination=\"org.freedesktop.secrets\"/>\n\
             <deny send_destination=\"org.gnome.keyring\"/>\n\
             <deny send_destination=\"org.gnome.keyring.SystemPrompter\"/>\n\
           </policy>\n\
           <limit name=\"max_incoming_bytes\">1000000000</limit>\n\
           <limit name=\"max_incoming_unix_fds\">250000000</limit>\n\
           <limit name=\"max_outgoing_bytes\">1000000000</limit>\n\
           <limit name=\"max_outgoing_unix_fds\">250000000</limit>\n\
           <limit name=\"max_message_size\">1000000000</limit>\n\
         </busconfig>\n"
    );
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&conf_path)
        .ok()?;
    file.write_all(contents.as_bytes()).ok()?;
    Some(conf_path)
}

/// Returns `true` when the launched application is a terminal (`ptyxis`, `gnome-terminal`,
/// `gnome-terminal.real`) that requires `<xdg_runtime_dir>/systemd` inside the isolated session.
///
/// Keeping `<xdg_runtime_dir>/systemd` absent for all other apps prevents `flatpak run` from
/// migrating out of Quickmote's systemd scope into a sibling `app-flatpak-*.scope`.
#[must_use]
pub fn app_needs_user_systemd_runtime(program: &str, args: &[String]) -> bool {
    let (effective_program, _, _) = unwrap_env_command(program, args);
    let eff_basename = effective_program
        .rsplit('/')
        .next()
        .unwrap_or(effective_program);
    matches!(
        eff_basename,
        "ptyxis" | "gnome-terminal" | "gnome-terminal.real"
    )
}

/// Builds the transient `systemd --user` scope unit name for an isolated application launch.
///
/// Snap invocations receive `<snap_scope_tag>-<snap_uuid>.scope` (required by `snap-confine`),
/// while Flatpak and native invocations receive `quickmote-app-<pid>-<session_seq>-<app_idx>.scope`.
#[must_use]
pub fn build_app_scope_unit_name(
    program: &str,
    args: &[String],
    pid: u32,
    session_seq: u64,
    app_idx: usize,
    snap_uuid: &str,
) -> String {
    if let Some(tag) = snap_scope_tag(program, args) {
        format!("{tag}-{snap_uuid}.scope")
    } else {
        format!("quickmote-app-{pid}-{session_seq}-{app_idx}.scope")
    }
}

/// Builds the `systemd-run` argument list wrapping an isolated application in a bounded
/// transient user scope with fast stop (`TimeoutStopSec=2s`) and automatic failed-unit garbage
/// collection (`CollectMode=inactive-or-failed`).
#[must_use]
pub fn build_systemd_run_scope_args(
    unit_name: &str,
    stripped_env: &[&str],
    cmd_env: &[(String, String)],
    dbus_conf_path: Option<&Path>,
    cmd_program: &str,
    cmd_args: &[String],
) -> Vec<String> {
    let mut out = vec![
        "--user".to_string(),
        "--scope".to_string(),
        format!("--unit={unit_name}"),
        "-p".to_string(),
        "TimeoutStopSec=2s".to_string(),
        "-p".to_string(),
        "CollectMode=inactive-or-failed".to_string(),
        "--".to_string(),
        "env".to_string(),
    ];
    for var in stripped_env {
        out.push("-u".to_string());
        out.push((*var).to_string());
    }
    for (key, value) in cmd_env {
        out.push(format!("{key}={value}"));
    }
    out.push("dbus-run-session".to_string());
    if let Some(conf_path) = dbus_conf_path {
        out.push(format!("--config-file={}", conf_path.display()));
    }
    out.push("--".to_string());
    out.push(cmd_program.to_string());
    out.extend(cmd_args.iter().cloned());
    out
}

/// Builds the per-session silent virtual audio sink identifier (`qm_app_<pid>_<seq>`), using
/// alphanumeric and underscore characters safe for both PipeWire and PulseAudio.
#[must_use]
pub fn isolated_audio_sink_name(pid: u32, seq: u64) -> String {
    format!("qm_app_{pid}_{seq}")
}

/// Builds the `pw-cli create-node adapter` properties string for a silent stereo null audio sink.
#[must_use]
pub fn build_pw_cli_null_sink_props(sink_name: &str) -> String {
    format!(
        "{{ factory.name=support.null-audio-sink node.name=\"{sink_name}\" node.description=\"Quickmote App\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] monitor.channel-volumes=true }}"
    )
}

/// Parses the PipeWire node `id` matching `node.name = "<sink_name>"` from `pw-cli ls Node`
/// output.
#[must_use]
pub fn parse_pw_cli_node_id(output: &str, sink_name: &str) -> Option<u32> {
    let target = format!("node.name = \"{sink_name}\"");
    let mut current_id: Option<u32> = None;
    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("id ") {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            current_id = digits.parse::<u32>().ok().filter(|&id| id > 0);
        } else if trimmed == target {
            if let Some(id) = current_id {
                return Some(id);
            }
        }
    }
    None
}

/// Parses the PulseAudio module ID returned on stdout by `pactl load-module module-null-sink`.
#[must_use]
pub fn parse_pactl_loaded_module_id(output: &str) -> Option<u32> {
    output.split_whitespace().next()?.parse::<u32>().ok()
}

/// Encodes an Opus/audio packet into the `QMEA` bridge wire format (`4B magic + 12B BE header + payload`).
///
/// # Errors
///
/// Returns [`CaptureError::InvalidConfig`] if `payload` is empty, exceeds
/// [`MAX_ENCODED_AUDIO_BYTES`], or if `sample_rate_hz == 0` or `channels == 0`.
pub fn encode_qmea_packet(
    sample_rate_hz: u32,
    channels: u8,
    codec: u8,
    payload: &[u8],
) -> Result<Vec<u8>, CaptureError> {
    if sample_rate_hz == 0 || channels == 0 {
        return Err(CaptureError::InvalidConfig(format!(
            "QMEA audio config must have non-zero sample_rate_hz ({sample_rate_hz}) and channels ({channels})"
        )));
    }
    if payload.is_empty() {
        return Err(CaptureError::InvalidConfig(
            "QMEA audio payload must not be empty".into(),
        ));
    }
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| CaptureError::InvalidConfig("QMEA audio payload exceeds u32 length".into()))?;
    if payload_len > MAX_ENCODED_AUDIO_BYTES {
        return Err(CaptureError::InvalidConfig(format!(
            "QMEA audio payload size ({payload_len} bytes) exceeds limit ({MAX_ENCODED_AUDIO_BYTES} bytes)"
        )));
    }
    let mut buf = Vec::with_capacity(4 + ENCODED_AUDIO_HEADER_BYTES + payload.len());
    buf.extend_from_slice(ENCODED_AUDIO_MAGIC);
    buf.extend_from_slice(&payload_len.to_be_bytes());
    buf.extend_from_slice(&sample_rate_hz.to_be_bytes());
    buf.push(channels);
    buf.push(codec);
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(payload);
    Ok(buf)
}

#[cfg(target_os = "linux")]
fn link_user_systemd_runtime(host_runtime_dir: &Path, kiosk_runtime_dir: &Path) {
    let host_systemd = host_runtime_dir.join("systemd");
    if host_systemd.is_dir() {
        let _ = std::os::unix::fs::symlink(&host_systemd, kiosk_runtime_dir.join("systemd"));
    }
}

#[cfg(target_os = "linux")]
fn link_user_audio_runtime(host_runtime_dir: &Path, kiosk_runtime_dir: &Path) {
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;

    let host_pulse_native = host_runtime_dir.join("pulse/native");
    if std::fs::symlink_metadata(&host_pulse_native).is_ok() {
        let kiosk_pulse_dir = kiosk_runtime_dir.join("pulse");
        if DirBuilder::new()
            .mode(0o700)
            .create(&kiosk_pulse_dir)
            .is_ok()
            || kiosk_pulse_dir.is_dir()
        {
            let _ = std::os::unix::fs::symlink(&host_pulse_native, kiosk_pulse_dir.join("native"));
        }
    }

    let host_pipewire = host_runtime_dir.join("pipewire-0");
    if std::fs::symlink_metadata(&host_pipewire).is_ok() {
        let _ = std::os::unix::fs::symlink(&host_pipewire, kiosk_runtime_dir.join("pipewire-0"));
    }
}

#[cfg(target_os = "linux")]
fn unmount_fuse_mount(path: &Path) {
    use std::process::{Command, Stdio};

    let needs_unmount = match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        // Stale/broken FUSE mounts report ENOTCONN instead of NotFound.
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    };
    if !needs_unmount {
        return;
    }

    for flag in ["-u", "-uz"] {
        for unmounter in ["fusermount3", "fusermount"] {
            if Command::new(unmounter)
                .args([flag])
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                return;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn terminate_and_reap_process_group(child: &mut Child, grace: Duration) {
    use std::process::{Command, Stdio};

    let pgid_arg = format!("-{}", child.id());
    let _ = Command::new("kill")
        .args(["-TERM", "--", &pgid_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let deadline = Instant::now() + grace;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }

    let _ = Command::new("kill")
        .args(["-KILL", "--", &pgid_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn ensure_launch_flag_from(args: &mut Vec<String>, start: usize, flag: &str, aliases: &[&str]) {
    let start = start.min(args.len());
    let end = args[start..]
        .iter()
        .position(|arg| arg == "--")
        .map_or(args.len(), |pos| start + pos);
    let already_present = args[start..end]
        .iter()
        .any(|arg| arg == flag || aliases.contains(&arg.as_str()));
    if !already_present {
        args.insert(start, flag.to_string());
    }
}

fn set_launch_option_from(args: &mut Vec<String>, start: usize, name: &str, value: &str) {
    let mut i = start.min(args.len());
    let mut replaced = false;
    while i < args.len() && args[i] != "--" {
        let separate = args[i] == name;
        if separate || args[i].split_once('=').is_some_and(|(key, _)| key == name) {
            if separate && args.get(i + 1).is_some_and(|arg| !arg.starts_with('-')) {
                args.remove(i + 1);
            }
            if replaced {
                args.remove(i);
                continue;
            }
            args[i] = format!("{name}={value}");
            replaced = true;
        }
        i += 1;
    }
    if !replaced {
        args.insert(i, format!("{name}={value}"));
    }
}

fn looks_like_electron_or_chromium(program: &str, args: &[String]) -> bool {
    const KEYWORDS: &[&str] = &[
        "claude", "code", "vscode", "chromium", "chrome", "brave", "slack", "discord", "obsidian",
        "electron",
    ];

    fn matches_name(candidate: &str) -> bool {
        let basename = candidate.rsplit('/').next().unwrap_or(candidate);
        let lower = basename.to_ascii_lowercase();
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|tok| !tok.is_empty())
            .any(|tok| {
                KEYWORDS.contains(&tok)
                    || tok.starts_with("electron")
                    || tok.starts_with("chromium")
            })
    }

    if matches_name(program) {
        return true;
    }

    // Only inspect a wrapper's target, never arbitrary document names or URLs.
    let mut targets = args
        .iter()
        .filter(|arg| !arg.starts_with('-') && !arg.contains('='));
    match program.rsplit('/').next() {
        Some("flatpak" | "snap") if args.first().is_some_and(|arg| arg == "run") => {
            targets.nth(1).is_some_and(|arg| matches_name(arg))
        }
        Some("env") => targets.next().is_some_and(|arg| matches_name(arg)),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn command_exists_on_path(binary: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;

    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return true;
            }
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn terminate_and_reap(child: &mut Child, grace: Duration) {
    use std::process::{Command, Stdio};

    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }

    let pid_str = child.id().to_string();
    let _ = Command::new("kill")
        .args(["-TERM", &pid_str])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

/// Builds a GStreamer `parse_launch` pipeline description capturing an isolated X11 display via
/// `ximagesrc` directly into a hardware or software H.264/HEVC encoder and `appsink`.
#[allow(clippy::too_many_arguments)] // -- mirrors pipeline parameters (display, geometry, fps, cursor, encoder, codec, bitrate, gop)
#[must_use]
pub fn build_x11_gst_pipeline_desc(
    display: &str,
    width: u32,
    height: u32,
    fps: u32,
    show_cursor: bool,
    encoder: DirectEncoderKind,
    codec: DirectVideoCodec,
    bitrate_kbps: u32,
    gop_size: u32,
) -> String {
    let show_pointer = if show_cursor { "true" } else { "false" };
    let src = format!(
        "ximagesrc display-name={display} use-damage=false show-pointer={show_pointer} do-timestamp=true ! video/x-raw,framerate={fps}/1 ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream"
    );

    let (nvenc_elem, va_elem, sink) = match codec {
        DirectVideoCodec::H264 => (
            "nvh264enc",
            "vaapih264enc",
            "h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false",
        ),
        DirectVideoCodec::Hevc => (
            "nvh265enc",
            "vaapih265enc",
            "h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au ! appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false",
        ),
    };

    let middle = match encoder {
        DirectEncoderKind::NvencCuda => format!(
            "cudaupload ! cudaconvertscale ! video/x-raw(memory:CUDAMemory),format=NV12,width={width},height={height},colorimetry=bt709 ! {nvenc_elem} preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate={bitrate_kbps} gop-size={gop_size} bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 temporal-aq=false aud=false repeat-sequence-header=true"
        ),
        DirectEncoderKind::Nvenc => format!(
            "videoconvert n-threads=4 ! video/x-raw,format=NV12,width={width},height={height} ! {nvenc_elem} preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate={bitrate_kbps} gop-size={gop_size} bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 temporal-aq=false aud=false repeat-sequence-header=true"
        ),
        DirectEncoderKind::VaApi => format!(
            "videoconvert n-threads=4 ! video/x-raw,format=NV12,width={width},height={height} ! {va_elem} rate-control=cbr bitrate={bitrate_kbps} keyframe-period={gop_size} max-bframes=0"
        ),
        DirectEncoderKind::X264 | DirectEncoderKind::VideoToolbox => match codec {
            DirectVideoCodec::H264 => format!(
                "videoconvert n-threads=4 ! video/x-raw,format=I420,width={width},height={height} ! x264enc tune=zerolatency speed-preset=ultrafast bitrate={bitrate_kbps} key-int-max={gop_size} bframes=0 byte-stream=true"
            ),
            DirectVideoCodec::Hevc => format!(
                "videoconvert n-threads=4 ! video/x-raw,format=I420,width={width},height={height} ! x265enc tune=zerolatency speed-preset=ultrafast bitrate={bitrate_kbps} key-int-max={gop_size}"
            ),
        },
    };

    format!("{src} ! {middle} ! {sink}")
}

/// Parsed `READY_ENCODED` control handshake metadata emitted by [`X11_ENCODED_BRIDGE_SCRIPT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11EncodedReady {
    /// Active GStreamer encoder selected by the bridge.
    pub encoder: DirectEncoderKind,
    /// Active video codec produced by the bridge (`H264` or `Hevc`).
    pub codec: DirectVideoCodec,
    /// Negotiated encoded frame width in pixels.
    pub width: u32,
    /// Negotiated encoded frame height in pixels.
    pub height: u32,
    /// Negotiated target frame rate in frames per second.
    pub fps: u32,
    /// X11 display name captured by `ximagesrc` (e.g., `":97"`).
    pub display: String,
}

/// Parses a single `stderr` control handshake line (`READY_ENCODED ...` or `ERROR ...`) emitted by
/// [`X11_ENCODED_BRIDGE_SCRIPT`].
///
/// # Errors
///
/// Maps structured `ERROR code=... msg=...` lines to typed [`CaptureError`] variants and returns
/// [`CaptureError::Io`] for malformed or unexpected output.
pub fn parse_x11_encoded_control_line(line: &str) -> Result<X11EncodedReady, CaptureError> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("ERROR ") {
        let mut code = "io";
        let mut msg = rest;
        if let Some(after_code) = rest.strip_prefix("code=") {
            if let Some((c, remainder)) = after_code.split_once(" msg=") {
                code = c.trim();
                msg = remainder.trim();
            } else {
                code = after_code.trim();
                msg = "";
            }
        }
        return Err(match code {
            "invalid_config" => CaptureError::InvalidConfig(msg.to_string()),
            "permission_denied" => CaptureError::PermissionDenied(msg.to_string()),
            "encoder_unavailable" | "backend_unavailable" => {
                CaptureError::BackendUnavailable(msg.to_string())
            }
            _ => CaptureError::Io(msg.to_string()),
        });
    }

    let Some(rest) = trimmed.strip_prefix("READY_ENCODED ") else {
        return Err(CaptureError::Io(format!(
            "unexpected X11 isolated bridge output: {trimmed}"
        )));
    };

    let mut encoder: Option<DirectEncoderKind> = None;
    let mut codec = DirectVideoCodec::H264;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut fps: Option<u32> = None;
    let mut display: Option<String> = None;

    for token in rest.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "encoder" => encoder = parse_encoder_kind(value),
            "codec" => {
                codec = parse_video_codec(value).ok_or_else(|| {
                    CaptureError::Io(format!(
                        "unknown codec `{value}` in X11 isolated bridge READY_ENCODED line"
                    ))
                })?;
            }
            "width" => width = value.parse::<u32>().ok().filter(|&w| w >= 2),
            "height" => height = value.parse::<u32>().ok().filter(|&h| h >= 2),
            "fps" => fps = value.parse::<u32>().ok().filter(|&f| f > 0),
            "display" if !value.is_empty() => display = Some(value.to_string()),
            _ => {}
        }
    }

    Ok(X11EncodedReady {
        encoder: encoder.ok_or_else(|| {
            CaptureError::Io(
                "missing or unknown encoder in X11 isolated bridge READY_ENCODED line".into(),
            )
        })?,
        codec,
        width: width.ok_or_else(|| {
            CaptureError::Io("missing valid width in X11 isolated bridge READY_ENCODED line".into())
        })?,
        height: height.ok_or_else(|| {
            CaptureError::Io(
                "missing valid height in X11 isolated bridge READY_ENCODED line".into(),
            )
        })?,
        fps: fps.ok_or_else(|| {
            CaptureError::Io("missing valid fps in X11 isolated bridge READY_ENCODED line".into())
        })?,
        display: display.ok_or_else(|| {
            CaptureError::Io(
                "missing valid display in X11 isolated bridge READY_ENCODED line".into(),
            )
        })?,
    })
}

fn parse_encoder_kind(value: &str) -> Option<DirectEncoderKind> {
    match value {
        "nvenc-cuda" => Some(DirectEncoderKind::NvencCuda),
        "nvenc" => Some(DirectEncoderKind::Nvenc),
        "vaapi" => Some(DirectEncoderKind::VaApi),
        "videotoolbox" => Some(DirectEncoderKind::VideoToolbox),
        "x264" => Some(DirectEncoderKind::X264),
        _ => None,
    }
}

fn parse_video_codec(value: &str) -> Option<DirectVideoCodec> {
    match value {
        "h264" | "avc" => Some(DirectVideoCodec::H264),
        "hevc" | "h265" => Some(DirectVideoCodec::Hevc),
        _ => None,
    }
}

/// Live Linux isolated kiosk `ximagesrc`-to-H.264/HEVC [`EncodedFrameSource`] implementation.
///
/// Takes ownership of an [`IsolatedKioskSession`] so stopping or dropping the capture source
/// cleanly shuts down the GStreamer bridge first and then tears down any spawned application,
/// `weston`, and `Xvfb`.
pub struct X11EncodedCaptureSource {
    info: CaptureSourceInfo,
    encoder_kind: DirectEncoderKind,
    codec: DirectVideoCodec,
    current_bitrate_kbps: Arc<AtomicU32>,
    max_frames: Option<u64>,
    frames_emitted: u64,
    stopped: bool,
    start_instant: Instant,
    reader: Option<Box<dyn Read + Send>>,
    stdin: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    child: Option<Child>,
    stderr_thread: Option<JoinHandle<String>>,
    kiosk: Option<IsolatedKioskSession>,
    audio_tx: SyncSender<EncodedAudioPacket>,
    audio_rx: Option<Receiver<EncodedAudioPacket>>,
}

impl fmt::Debug for X11EncodedCaptureSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("X11EncodedCaptureSource")
            .field("info", &self.info)
            .field("encoder_kind", &self.encoder_kind)
            .field("codec", &self.codec)
            .field("frames_emitted", &self.frames_emitted)
            .field("stopped", &self.stopped)
            .field("has_kiosk", &self.kiosk.is_some())
            .finish()
    }
}

impl X11EncodedCaptureSource {
    /// Connects a GStreamer `ximagesrc` encoded capture bridge to `kiosk.x11_display()`, waits for
    /// the `READY_ENCODED` handshake, and takes ownership of `kiosk`.
    ///
    /// Dropping or calling [`EncodedFrameSource::stop`] cleanly stops the GStreamer pipeline and
    /// tears down the owned [`IsolatedKioskSession`] (spawned app, `weston`, and `Xvfb`).
    ///
    /// # Errors
    ///
    /// - Returns [`CaptureError::InvalidConfig`] if `config` fails validation.
    /// - Returns [`CaptureError::UnsupportedPlatform`] on non-Linux hosts.
    /// - Returns [`CaptureError::BackendUnavailable`] or [`CaptureError::Io`] if the bridge fails
    ///   to spawn, negotiate an encoder, or emit `READY_ENCODED` within `start_timeout_secs`.
    pub fn connect_with_kiosk(
        config: IsolatedKioskConfig,
        kiosk: IsolatedKioskSession,
    ) -> Result<Self, CaptureError> {
        config.validate()?;

        #[cfg(not(target_os = "linux"))]
        {
            let _ = kiosk;
            Err(CaptureError::UnsupportedPlatform(
                "X11 isolated kiosk capture is only supported on Linux".into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::connect_with_kiosk_linux(config, kiosk)
        }
    }

    #[cfg(target_os = "linux")]
    fn connect_with_kiosk_linux(
        config: IsolatedKioskConfig,
        kiosk: IsolatedKioskSession,
    ) -> Result<Self, CaptureError> {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        use crate::frame::{CapturePixelFormat, CaptureSourceKind};

        let display_name = kiosk.x11_display().to_string();
        let show_cursor_arg = if config.show_cursor { "true" } else { "false" };

        let mut cmd = Command::new("python3");
        cmd.args([
            "-u",
            "-c",
            X11_ENCODED_BRIDGE_SCRIPT,
            &display_name,
            config.encoder_preference.as_str(),
            &config.width.to_string(),
            &config.height.to_string(),
            &config.fps.to_string(),
            &config.bitrate_kbps.to_string(),
            &config.gop_size.to_string(),
            show_cursor_arg,
        ])
        .env("DISPLAY", &display_name)
        .env("QUICKMOTE_KIOSK_WAYLAND_DISPLAY", kiosk.wayland_socket())
        .env("QUICKMOTE_KIOSK_XDG_RUNTIME_DIR", kiosk.xdg_runtime_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        if let Some(sink_name) = kiosk.audio_sink_name() {
            cmd.env("QUICKMOTE_KIOSK_AUDIO_SINK", sink_name);
            if let Some(ref host_dir) = kiosk.host_runtime_dir {
                cmd.env("QUICKMOTE_KIOSK_HOST_XDG_RUNTIME_DIR", host_dir);
                cmd.env("XDG_RUNTIME_DIR", host_dir);
                let pulse_sock = host_dir.join("pulse/native");
                if std::fs::symlink_metadata(&pulse_sock).is_ok() {
                    cmd.env("PULSE_SERVER", format!("unix:{}", pulse_sock.display()));
                }
            }
        }

        let mut child = cmd.spawn().map_err(|err| {
            CaptureError::BackendUnavailable(format!(
                "failed to spawn X11 isolated encoded bridge (requires python3 + PyGObject Gst): {err}"
            ))
        })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stdin pipe from X11 isolated encoded bridge".into())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            CaptureError::Io(
                "failed to acquire stdout pipe from X11 isolated encoded bridge".into(),
            )
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            CaptureError::Io(
                "failed to acquire stderr pipe from X11 isolated encoded bridge".into(),
            )
        })?;

        let (ready_tx, ready_rx): (mpsc::Sender<String>, Receiver<String>) = mpsc::channel();
        let stderr_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut all_logs = String::new();
            let mut sent_control = false;
            let mut line = String::new();

            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if !sent_control
                            && (trimmed.starts_with("READY_ENCODED ")
                                || trimmed.starts_with("ERROR "))
                        {
                            let _ = ready_tx.send(trimmed.to_string());
                            sent_control = true;
                        } else if !trimmed.is_empty() {
                            all_logs.push_str(trimmed);
                            all_logs.push('\n');
                        }
                    }
                    Err(_) => break,
                }
            }

            if !sent_control {
                let fallback = all_logs.lines().last().unwrap_or("").trim().to_string();
                let _ = ready_tx.send(fallback);
            }

            all_logs
        });

        let timeout_secs = if config.start_timeout_secs == 0 {
            DEFAULT_ISOLATED_START_TIMEOUT_SECS
        } else {
            config.start_timeout_secs
        };
        let wait_limit = Duration::from_secs(timeout_secs);

        let control_line = match ready_rx.recv_timeout(wait_limit) {
            Ok(line) => line,
            Err(_) => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(CaptureError::BackendUnavailable(format!(
                    "timed out waiting for X11 isolated bridge READY_ENCODED handshake after {}s",
                    wait_limit.as_secs()
                )));
            }
        };

        let ready = match parse_x11_encoded_control_line(&control_line) {
            Ok(ready) => ready,
            Err(err) => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(err);
            }
        };

        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::LinuxIsolatedKiosk,
            width: ready.width,
            height: ready.height,
            fps: ready.fps,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: format!(
                "isolated-kiosk:{}:{}-{} ({}x{})",
                ready.display,
                ready.encoder.as_str(),
                ready.codec.as_str(),
                ready.width,
                ready.height
            ),
            used_restore_token: false,
            display_picker_shown: false,
        };

        let (audio_tx, audio_rx) = mpsc::sync_channel(AUDIO_CHANNEL_CAPACITY);
        let mut source = Self {
            info,
            encoder_kind: ready.encoder,
            codec: ready.codec,
            current_bitrate_kbps: Arc::new(AtomicU32::new(config.bitrate_kbps)),
            max_frames: config.max_frames,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            reader: Some(Box::new(BufReader::with_capacity(
                STDOUT_READER_CAPACITY_BYTES,
                stdout,
            ))),
            stdin: Arc::new(Mutex::new(Some(Box::new(stdin)))),
            child: Some(child),
            stderr_thread: Some(stderr_thread),
            kiosk: Some(kiosk),
            audio_tx,
            audio_rx: Some(audio_rx),
        };
        // A running ximagesrc only proves the display is alive. An app that
        // failed to start would otherwise leave the viewer streaming a blank screen.
        // Successful launchers may have handed off to a detached child.
        if let Some(kiosk) = source.kiosk_mut() {
            for app in &mut kiosk.spawned_apps {
                let status = app
                    .child
                    .try_wait()
                    .map_err(|err| CaptureError::Io(err.to_string()))?;
                if let Some(exit_status) = status.filter(|s| !s.success()) {
                    return Err(CaptureError::BackendUnavailable(format!(
                        "isolated app exited during startup ({exit_status})"
                    )));
                }
            }
        }
        Ok(source)
    }

    /// Creates an [`X11EncodedCaptureSource`] backed by an arbitrary [`Read`] stream of `QMEH`
    /// packets and an optional [`Write`] control channel without spawning an external process.
    /// Intended for deterministic unit and integration testing.
    #[must_use]
    pub fn from_reader(
        info: CaptureSourceInfo,
        encoder_kind: DirectEncoderKind,
        codec: DirectVideoCodec,
        initial_bitrate_kbps: u32,
        reader: Box<dyn Read + Send>,
        control_writer: Option<Box<dyn Write + Send>>,
    ) -> Self {
        let (audio_tx, audio_rx) = mpsc::sync_channel(AUDIO_CHANNEL_CAPACITY);
        Self {
            info,
            encoder_kind,
            codec,
            current_bitrate_kbps: Arc::new(AtomicU32::new(initial_bitrate_kbps)),
            max_frames: None,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            reader: Some(reader),
            stdin: Arc::new(Mutex::new(control_writer)),
            child: None,
            stderr_thread: None,
            kiosk: None,
            audio_tx,
            audio_rx: Some(audio_rx),
        }
    }

    /// Returns a shared reference to the owned [`IsolatedKioskSession`], when connected live.
    #[must_use]
    pub fn kiosk(&self) -> Option<&IsolatedKioskSession> {
        self.kiosk.as_ref()
    }

    /// Returns a mutable reference to the owned [`IsolatedKioskSession`], when connected live.
    pub fn kiosk_mut(&mut self) -> Option<&mut IsolatedKioskSession> {
        self.kiosk.as_mut()
    }

    fn shutdown_child(&mut self) {
        if let Some(mut stdin) = self
            .stdin
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = stdin.write_all(b"STOP\n");
            let _ = stdin.flush();
        }
        drop(self.reader.take());
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        // Tear down isolated app + weston + Xvfb after GStreamer has stopped capturing.
        drop(self.kiosk.take());
    }
}

fn write_x11_keyframe_command(
    stdin_shared: &Arc<Mutex<Option<Box<dyn Write + Send>>>>,
) -> Result<(), CaptureError> {
    let mut guard = stdin_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(stdin) = guard.as_mut() else {
        return Err(CaptureError::EndOfStream);
    };
    stdin.write_all(b"KEYFRAME\n").map_err(|err| {
        CaptureError::Io(format!(
            "failed sending KEYFRAME command to X11 isolated bridge: {err}"
        ))
    })?;
    stdin.flush().map_err(|err| {
        CaptureError::Io(format!(
            "failed flushing KEYFRAME command to X11 isolated bridge: {err}"
        ))
    })
}

fn write_x11_bitrate_command(
    stdin_shared: &Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    current_bitrate: &Arc<AtomicU32>,
    bitrate_kbps: u32,
) -> Result<(), CaptureError> {
    if bitrate_kbps == 0 {
        return Err(CaptureError::InvalidConfig(
            "live bitrate_kbps must be greater than zero".into(),
        ));
    }
    let mut guard = stdin_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(stdin) = guard.as_mut() else {
        return Err(CaptureError::EndOfStream);
    };
    let cmd = format!("BITRATE {bitrate_kbps}\n");
    stdin.write_all(cmd.as_bytes()).map_err(|err| {
        CaptureError::Io(format!(
            "failed sending BITRATE command to X11 isolated bridge: {err}"
        ))
    })?;
    stdin.flush().map_err(|err| {
        CaptureError::Io(format!(
            "failed flushing BITRATE command to X11 isolated bridge: {err}"
        ))
    })?;
    current_bitrate.store(bitrate_kbps, Ordering::Relaxed);
    Ok(())
}

// Only the private X11 bridge multiplexes optional QMSZ resize markers and QMEA Opus audio
// packets ahead of QMEH video frames on stdout.
fn read_x11_frame<R: Read>(
    reader: &mut R,
    sequence: u64,
    size: &mut Option<(u32, u32)>,
    audio_tx: &SyncSender<EncodedAudioPacket>,
) -> Result<EncodedCaptureFrame, CaptureError> {
    let io_error = |e: std::io::Error| CaptureError::Io(e.to_string());
    loop {
        let mut magic = [0; 4];
        let n = reader.read(&mut magic).map_err(io_error)?;
        if n == 0 {
            return Err(CaptureError::EndOfStream);
        }
        reader.read_exact(&mut magic[n..]).map_err(io_error)?;

        if &magic == ENCODED_AUDIO_MAGIC {
            let mut hdr = [0u8; ENCODED_AUDIO_HEADER_BYTES];
            reader.read_exact(&mut hdr).map_err(io_error)?;
            let payload_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let sample_rate_hz = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
            let channels = hdr[8];
            let codec = hdr[9];
            let _reserved = u16::from_be_bytes([hdr[10], hdr[11]]);
            if payload_len == 0 || payload_len > MAX_ENCODED_AUDIO_BYTES {
                return Err(CaptureError::Io(format!(
                    "invalid QMEA audio payload length: {payload_len}"
                )));
            }
            let mut payload = vec![0u8; payload_len as usize];
            reader.read_exact(&mut payload).map_err(io_error)?;
            if codec == ENCODED_AUDIO_CODEC_OPUS && sample_rate_hz > 0 && channels > 0 {
                let _ = audio_tx.try_send(EncodedAudioPacket {
                    sample_rate_hz,
                    channels,
                    payload,
                });
            }
            continue;
        }

        if &magic == b"QMSZ" {
            let mut bytes = [0; 4];
            reader.read_exact(&mut bytes).map_err(io_error)?;
            let [a, b, c, d] = bytes;
            let width = u32::from(u16::from_le_bytes([a, b]));
            let height = u32::from(u16::from_le_bytes([c, d]));
            validate_kiosk_dimensions(width, height)?;
            *size = Some((width, height));
            continue;
        }

        return read_next_qmeh_frame(&mut magic.as_slice().chain(reader), sequence, u64::MAX);
    }
}

impl EncodedFrameSource for X11EncodedCaptureSource {
    fn info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn encoder_kind(&self) -> DirectEncoderKind {
        self.encoder_kind
    }

    fn codec(&self) -> DirectVideoCodec {
        self.codec
    }

    fn initial_bitrate_kbps(&self) -> Option<u32> {
        Some(self.current_bitrate_kbps.load(Ordering::Relaxed))
    }

    fn next_encoded_frame(&mut self) -> Result<EncodedCaptureFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        if let Some(limit) = self.max_frames {
            if self.frames_emitted >= limit {
                self.stop();
                return Err(CaptureError::EndOfStream);
            }
        }

        let Some(reader) = self.reader.as_mut() else {
            self.stopped = true;
            return Err(CaptureError::EndOfStream);
        };

        let sequence = self.frames_emitted;
        let mut size = None;
        match read_x11_frame(reader, sequence, &mut size, &self.audio_tx) {
            Ok(mut frame) => {
                if let Some(size) = size {
                    (self.info.width, self.info.height) = size;
                    if let Some(kiosk) = &self.kiosk {
                        *kiosk
                            .viewport
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = size;
                    }
                }
                let capture_us = frame.capture_duration_us();
                let encode_us = frame.encode_duration_us();
                let elapsed_us =
                    u64::try_from(self.start_instant.elapsed().as_micros()).unwrap_or(u64::MAX);
                let encode_done_us = elapsed_us.max(capture_us.saturating_add(encode_us));
                let encode_start_us = encode_done_us.saturating_sub(encode_us);
                let capture_done_us = encode_start_us;
                let capture_start_us = capture_done_us.saturating_sub(capture_us);

                frame.capture_start_us = capture_start_us;
                frame.capture_done_us = capture_done_us;
                frame.encode_start_us = encode_start_us;
                frame.encode_done_us = encode_done_us;

                self.frames_emitted = self.frames_emitted.saturating_add(1);
                Ok(frame)
            }
            Err(CaptureError::EndOfStream) => {
                self.stopped = true;
                drop(
                    self.stdin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                );
                drop(self.reader.take());
                let result = if let Some(mut child) = self.child.take() {
                    let exit_code = child.wait().ok().and_then(|status| status.code());
                    let detail = self
                        .stderr_thread
                        .take()
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    Err(classify_unexpected_bridge_eof_with_name(
                        "X11 isolated encoded bridge",
                        exit_code,
                        &detail,
                    ))
                } else {
                    Err(CaptureError::EndOfStream)
                };
                drop(self.kiosk.take());
                result
            }
            Err(err) => {
                self.stopped = true;
                drop(
                    self.stdin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                );
                drop(self.reader.take());
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let detail = self
                    .stderr_thread
                    .take()
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                drop(self.kiosk.take());
                let extra = detail
                    .lines()
                    .filter(|line| !line.starts_with("READY_ENCODED "))
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" | ");
                if extra.is_empty() {
                    Err(err)
                } else {
                    Err(CaptureError::Io(format!("{err} ({extra})")))
                }
            }
        }
    }

    fn request_keyframe(&mut self) -> Result<(), CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        write_x11_keyframe_command(&self.stdin)
    }

    fn request_resize(&mut self, width: u32, height: u32) -> Result<(), CaptureError> {
        validate_kiosk_dimensions(width, height)?;
        if width > MAX_KIOSK_VIEWPORT.0 || height > MAX_KIOSK_VIEWPORT.1 {
            return Err(CaptureError::InvalidConfig(
                "viewport exceeds private display".into(),
            ));
        }
        let mut guard = self
            .stdin
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stdin = guard.as_mut().ok_or(CaptureError::EndOfStream)?;
        writeln!(stdin, "RESIZE {width} {height}")
            .and_then(|()| stdin.flush())
            .map_err(|err| CaptureError::Io(format!("failed sending RESIZE command: {err}")))
    }

    fn keyframe_trigger(&self) -> Option<Arc<dyn Fn() -> Result<(), CaptureError> + Send + Sync>> {
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move || write_x11_keyframe_command(&stdin_shared)))
    }

    fn bitrate_trigger(&self) -> Option<BitrateTrigger> {
        let stdin_shared = Arc::clone(&self.stdin);
        let current_bitrate = Arc::clone(&self.current_bitrate_kbps);
        Some(Arc::new(move |bitrate_kbps: u32| {
            write_x11_bitrate_command(&stdin_shared, &current_bitrate, bitrate_kbps)
        }))
    }

    fn stop_trigger(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move || {
            if let Some(mut stdin) = stdin_shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = stdin.write_all(b"STOP\n");
                let _ = stdin.flush();
            }
        }))
    }

    fn take_audio_rx(&mut self) -> Option<Receiver<EncodedAudioPacket>> {
        self.audio_rx.take()
    }

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.shutdown_child();
        }
    }
}

impl Drop for X11EncodedCaptureSource {
    fn drop(&mut self) {
        self.shutdown_child();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_runtime_tests {
    use super::*;

    #[test]
    fn build_weston_kiosk_args_always_enables_pixman_for_xvfb_sync() {
        let args = build_weston_kiosk_args(1280, 800, "/run/user/1000/wayland-100", None);
        assert!(args.contains(&"--use-pixman".to_string()));
        assert!(args.contains(&"--backend=x11-backend.so".to_string()));
        assert!(args.contains(&"--shell=kiosk-shell.so".to_string()));
        assert!(args.contains(&"--socket=/run/user/1000/wayland-100".to_string()));
        assert!(args.contains(&"--width=1280".to_string()));
        assert!(args.contains(&"--height=800".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("--modules=")));

        let with_cursor = build_weston_kiosk_args(
            1440,
            900,
            "wayland-101",
            Some(Path::new("/usr/lib/quickmote/local-cursor-14.so")),
        );
        assert_eq!(
            with_cursor.first().map(String::as_str),
            Some("--modules=/usr/lib/quickmote/local-cursor-14.so")
        );
        assert!(with_cursor.contains(&"--use-pixman".to_string()));
    }

    #[test]
    fn link_user_systemd_runtime_exposes_systemd_only_and_cleanup_preserves_host_dir() {
        let base =
            std::env::temp_dir().join(format!("qm-systemd-link-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let host_rt = base.join("host");
        let kiosk_rt = base.join("kiosk");
        std::fs::create_dir_all(host_rt.join("systemd")).unwrap();
        std::fs::write(host_rt.join("systemd/private"), b"socket-sentinel").unwrap();
        std::fs::write(host_rt.join("bus"), b"host-bus").unwrap();
        std::fs::write(host_rt.join("wayland-0"), b"host-wayland").unwrap();
        std::fs::create_dir_all(&kiosk_rt).unwrap();

        link_user_systemd_runtime(&host_rt, &kiosk_rt);

        assert!(kiosk_rt.join("systemd/private").exists());
        assert!(!kiosk_rt.join("bus").exists());
        assert!(!kiosk_rt.join("wayland-0").exists());

        let _ = std::fs::remove_file(kiosk_rt.join("systemd"));
        let _ = std::fs::remove_dir_all(&kiosk_rt);
        assert!(
            host_rt.join("systemd/private").exists(),
            "teardown must never delete host systemd files"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn link_user_audio_runtime_symlinks_pulse_and_pipewire_without_harming_host() {
        let base = std::env::temp_dir().join(format!("qm-audio-link-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let host_rt = base.join("host");
        let kiosk_rt = base.join("kiosk");
        std::fs::create_dir_all(host_rt.join("pulse")).unwrap();
        std::fs::write(host_rt.join("pulse/native"), b"pulse-sentinel").unwrap();
        std::fs::write(host_rt.join("pipewire-0"), b"pw-sentinel").unwrap();
        std::fs::create_dir_all(&kiosk_rt).unwrap();

        link_user_audio_runtime(&host_rt, &kiosk_rt);

        assert!(kiosk_rt.join("pulse/native").exists());
        assert!(kiosk_rt.join("pipewire-0").exists());

        let _ = std::fs::remove_file(kiosk_rt.join("pulse/native"));
        let _ = std::fs::remove_file(kiosk_rt.join("pipewire-0"));
        let _ = std::fs::remove_dir_all(&kiosk_rt);
        assert!(
            host_rt.join("pulse/native").exists(),
            "teardown must never delete host pulse socket"
        );
        assert!(
            host_rt.join("pipewire-0").exists(),
            "teardown must never delete host pipewire socket"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
