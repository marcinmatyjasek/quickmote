//! Direct single-process Wayland PipeWire-to-H.264 capture and encode source.
//!
//! Runs a single Python `gi` (`Gio` + `GLib` + `Gst`) bridge that connects to GNOME Mutter
//! (`org.gnome.Mutter.ScreenCast`) or `org.freedesktop.portal.ScreenCast`, feeds `pipewiresrc`
//! directly into a hardware H.264 encoder (`nvh264enc` with optional CUDA upload/scale,
//! `vah264enc`/`vaapih264enc`, or software `x264enc` fallback), parses exact Access Units via
//! `h264parse`, and streams binary `QMEH`-framed H.264 packets over `stdout`.
//!
//! Sending `"KEYFRAME\n"` over `stdin` injects an upstream `GstForceKeyUnit` event directly onto
//! the `appsink` pad for sub-frame hardware IDR generation without restarting any subprocess.

use std::fmt;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::frame::{CaptureError, CaptureSourceInfo};
use crate::portal::{PortalCursorMode, PortalSourceType};
use crate::wayland_live::WaylandBackendPreference;

/// Four-byte wire framing magic identifying a Quickmote encoded H.264 packet (`"QMEH"`).
pub const ENCODED_FRAME_MAGIC: &[u8; 4] = b"QMEH";

/// Fixed binary header size in bytes for each `QMEH` packet:
/// `4B magic + 4B flags + 8B capture_us + 8B encode_us + 4B payload_len` (all little-endian).
pub const ENCODED_FRAME_HEADER_BYTES: usize = 28;

/// `QMEH` packet header flag bit indicating a keyframe (IDR / IRAP / non-delta unit).
pub const ENCODED_FRAME_FLAG_KEYFRAME: u32 = 0x01;

/// `QMEH` packet header flag bit indicating an HEVC (H.265) Annex-B Access Unit instead of H.264.
pub const ENCODED_FRAME_FLAG_HEVC: u32 = 0x02;

/// Maximum single-axis dimension (width or height) guaranteed for hardware H.264 NVENC/VideoToolbox.
/// Larger displays (such as 5120x1440 ultrawide) automatically select hardware HEVC.
pub const DIRECT_H264_MAX_HARDWARE_DIMENSION: u32 = 4096;

/// Video codec produced by a direct GStreamer capture-and-encode pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DirectVideoCodec {
    /// ITU-T H.264 / AVC Annex-B byte-stream (`h264parse`).
    #[default]
    H264,
    /// ITU-T H.265 / HEVC Annex-B byte-stream (`h265parse`) for >4096 px hardware acceleration.
    Hevc,
}

impl DirectVideoCodec {
    /// Returns the recommended direct video codec for the given frame dimensions.
    ///
    /// Returns [`Self::Hevc`] when `width` or `height` exceeds
    /// [`DIRECT_H264_MAX_HARDWARE_DIMENSION`] (4096 px) so ultrawide and >4K streams remain
    /// hardware-accelerated on NVENC and VideoToolbox instead of falling back to CPU H.264.
    #[must_use]
    pub const fn recommended_for_dimensions(width: u32, height: u32) -> Self {
        if width > DIRECT_H264_MAX_HARDWARE_DIMENSION || height > DIRECT_H264_MAX_HARDWARE_DIMENSION
        {
            Self::Hevc
        } else {
            Self::H264
        }
    }

    /// Returns the stable lowercase wire identifier for this codec.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }

    fn from_wire_str(value: &str) -> Option<Self> {
        match value {
            "h264" | "avc" => Some(Self::H264),
            "hevc" | "h265" => Some(Self::Hevc),
            _ => None,
        }
    }
}

impl fmt::Display for DirectVideoCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Maximum permitted encoded H.264 Access Unit payload size in bytes (16 MiB).
pub const MAX_ENCODED_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// Embedded Python `gi` (`Gio` + `GLib` + `Gst`) bridge script for direct PipeWire-to-H.264
/// capture and encoding on Linux Wayland hosts.
pub const WAYLAND_ENCODED_BRIDGE_SCRIPT: &str = r#"
import collections
import os
import signal
import struct
import sys
import threading
import time

MAX_ENCODED_FRAME_BYTES = 16 * 1024 * 1024
ENCODED_FRAME_MAGIC = b"QMEH"
ENCODED_FRAME_FLAG_KEYFRAME = 0x01
ENCODED_FRAME_FLAG_HEVC = 0x02
H264_MAX_HARDWARE_DIMENSION = 4096

PORTAL_BUS = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
SCREENCAST_IFACE = "org.freedesktop.portal.ScreenCast"
REQUEST_IFACE = "org.freedesktop.portal.Request"
SESSION_IFACE = "org.freedesktop.portal.Session"

MUTTER_SC_BUS = "org.gnome.Mutter.ScreenCast"
MUTTER_SC_PATH = "/org/gnome/Mutter/ScreenCast"
MUTTER_SC_SESSION_IFACE = "org.gnome.Mutter.ScreenCast.Session"
MUTTER_SC_STREAM_IFACE = "org.gnome.Mutter.ScreenCast.Stream"
MUTTER_DC_BUS = "org.gnome.Mutter.DisplayConfig"
MUTTER_DC_PATH = "/org/gnome/Mutter/DisplayConfig"
GNOME_SESSION_BUS = "org.gnome.SessionManager"
GNOME_SESSION_PATH = "/org/gnome/SessionManager"
FREEDESKTOP_SS_BUS = "org.freedesktop.ScreenSaver"
FREEDESKTOP_SS_PATH = "/org/freedesktop/ScreenSaver"

# GNOME SessionManager inhibitor flags: suspend (4) | idle/screen-blank (8) = 12.
GNOME_INHIBIT_SUSPEND_AND_IDLE = 12
STREAM_RECOVERY_INITIAL_BACKOFF_SECS = 0.5
STREAM_RECOVERY_MAX_BACKOFF_SECS = 5.0


def acquire_idle_inhibit(bus):
    """Best-effort inhibitor keeping GNOME/freedesktop from blanking or suspending mid-session."""
    try:
        cookie = bus.call_sync(
            GNOME_SESSION_BUS,
            GNOME_SESSION_PATH,
            GNOME_SESSION_BUS,
            "Inhibit",
            GLib.Variant(
                "(susu)",
                (
                    "quickmote",
                    0,
                    "Active Quickmote remote desktop session",
                    GNOME_INHIBIT_SUSPEND_AND_IDLE,
                ),
            ),
            GLib.VariantType("(u)"),
            Gio.DBusCallFlags.NONE,
            2000,
            None,
        ).unpack()[0]
        return ("gnome", int(cookie))
    except Exception:
        pass
    try:
        cookie = bus.call_sync(
            FREEDESKTOP_SS_BUS,
            FREEDESKTOP_SS_PATH,
            FREEDESKTOP_SS_BUS,
            "Inhibit",
            GLib.Variant(
                "(ss)",
                ("quickmote", "Active Quickmote remote desktop session"),
            ),
            GLib.VariantType("(u)"),
            Gio.DBusCallFlags.NONE,
            2000,
            None,
        ).unpack()[0]
        return ("freedesktop", int(cookie))
    except Exception:
        return None


def release_idle_inhibit(bus, handle):
    if not handle:
        return
    kind, cookie = handle
    try:
        if kind == "gnome":
            bus.call_sync(
                GNOME_SESSION_BUS,
                GNOME_SESSION_PATH,
                GNOME_SESSION_BUS,
                "Uninhibit",
                GLib.Variant("(u)", (int(cookie),)),
                None,
                Gio.DBusCallFlags.NONE,
                2000,
                None,
            )
        elif kind == "freedesktop":
            bus.call_sync(
                FREEDESKTOP_SS_BUS,
                FREEDESKTOP_SS_PATH,
                FREEDESKTOP_SS_BUS,
                "UnInhibit",
                GLib.Variant("(u)", (int(cookie),)),
                None,
                Gio.DBusCallFlags.NONE,
                2000,
                None,
            )
    except Exception:
        pass


def emit_error(code, message):
    clean = str(message).replace("\n", " ").replace("\r", " ").strip()
    sys.stderr.write(f"ERROR code={code} msg={clean}\n")
    sys.stderr.flush()


try:
    import gi

    gi.require_version("Gio", "2.0")
    gi.require_version("GLib", "2.0")
    gi.require_version("Gst", "1.0")
    from gi.repository import Gio, GLib, Gst
except Exception as exc:
    emit_error(
        "encoder_unavailable",
        f"PyGObject Gio/GLib/Gst 1.0 introspection unavailable: {exc}",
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


def candidate_encoders(pref, codec="h264"):
    if pref == "nvenc":
        order = ["nvenc-cuda", "nvenc"]
    elif pref == "vaapi":
        order = ["vaapi"]
    elif pref == "x264":
        order = ["x264"]
    else:
        order = ["nvenc-cuda", "nvenc", "vaapi", "x264"]

    nvenc_elem = "nvh265enc" if codec == "hevc" else "nvh264enc"
    va_elems = ("vah265enc", "vaapih265enc") if codec == "hevc" else ("vah264enc", "vaapih264enc")
    sw_elem = "x265enc" if codec == "hevc" else "x264enc"

    available = []
    for kind in order:
        if kind == "nvenc-cuda":
            if (
                has_element("cudaupload")
                and has_element(nvenc_elem)
                and (
                    has_element("cudaconvertscale")
                    or (has_element("cudaconvert") and has_element("cudascale"))
                )
            ):
                available.append(kind)
        elif kind == "nvenc":
            if (
                has_element("videoconvert")
                and has_element("videoscale")
                and has_element(nvenc_elem)
            ):
                available.append(kind)
        elif kind == "vaapi":
            if (
                has_element("videoconvert")
                and has_element("videoscale")
                and (has_element(va_elems[0]) or has_element(va_elems[1]))
            ):
                available.append(kind)
        elif kind == "x264":
            if (
                has_element("videoconvert")
                and has_element("videoscale")
                and has_element(sw_elem)
            ):
                available.append(kind)
    return available


def choose_codec_and_candidates(encoder_pref, width, height):
    needs_hevc = width > H264_MAX_HARDWARE_DIMENSION or height > H264_MAX_HARDWARE_DIMENSION
    prefer_hevc = os.environ.get("QUICKMOTE_PREFER_HEVC", "1").strip() != "0"
    if (needs_hevc or prefer_hevc) and has_element("h265parse"):
        hevc_candidates = candidate_encoders(encoder_pref, codec="hevc")
        if prefer_hevc and not needs_hevc:
            hevc_candidates = [c for c in hevc_candidates if c != "x264"]
        if hevc_candidates:
            return "hevc", hevc_candidates
    return "h264", candidate_encoders(encoder_pref, codec="h264")


def pace_raw_frames(queue, fps):
    # Run on the leaky queue's output thread. PipeWire can keep replacing
    # unencoded frames during the wait. Always send the last desktop change,
    # even if no more buffers arrive, and pass the first change after idle immediately.
    interval_ns = 1_000_000_000 // fps
    next_ns = 0

    def on_buffer(pad, _info):
        nonlocal next_ns
        now = time.monotonic_ns()
        if now < next_ns:
            time.sleep((next_ns - now) / 1_000_000_000)
            if pad.get_parent_element().get_property("current-level-buffers") > 0:
                return Gst.PadProbeReturn.DROP
            now = time.monotonic_ns()
        # Keep a steady cadence across small timer overshoots, but never
        # catch up with a burst after a stall or an idle desktop.
        if now - next_ns > min(1_000_000, interval_ns // 8):
            next_ns = now
        next_ns += interval_ns
        return Gst.PadProbeReturn.OK

    queue.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, on_buffer)


def nvenc_vbv_kbits(bitrate_kbps, fps):
    # Bound bursts to roughly two frames at the configured rate (25..150 KB).
    return max(200, min(1200, (bitrate_kbps * 2) // fps))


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
    # Leave QP selection to rate control. Setting both legacy qp-min and
    # qp-max can make NVENC emit the same large frames at every bitrate.
    set_prop_if_supported(enc, "gop-size", gop_size)
    set_prop_if_supported(enc, "bframes", 0)
    set_prop_if_supported(enc, "rc-lookahead", 0)
    set_prop_if_supported(enc, "spatial-aq", True)
    set_prop_if_supported(enc, "aq-strength", 8)
    set_prop_if_supported(enc, "temporal-aq", False)
    set_prop_if_supported(enc, "aud", False)
    set_prop_if_supported(enc, "repeat-sequence-header", True)
    if os.environ.get("QUICKMOTE_INTRA_REFRESH", "0").strip() == "1":
        set_prop_if_supported(enc, "intra-refresh", True)
        set_prop_if_supported(enc, "intra-refresh-period", gop_size)


def apply_live_bitrate(enc, kind, new_bitrate_kbps, fps):
    if enc is None or new_bitrate_kbps <= 0:
        return False
    changed = set_prop_if_supported(enc, "bitrate", int(new_bitrate_kbps))
    if kind in ("nvenc", "nvenc-cuda"):
        set_prop_if_supported(enc, "max-bitrate", nvenc_max_bitrate_kbps(int(new_bitrate_kbps)))
        set_prop_if_supported(enc, "vbv-buffer-size", nvenc_vbv_kbits(new_bitrate_kbps, fps))
    return changed


def build_pipeline_for_encoder(
    kind,
    node_id,
    pw_fd,
    width,
    height,
    bitrate_kbps,
    gop_size,
    fps,
    prefer_src_size=False,
    codec="h264",
    same_dimensions=False,
):
    pipeline = Gst.Pipeline.new(f"quickmote-direct-{kind}-{codec}")
    if pipeline is None:
        raise RuntimeError("failed to allocate Gst.Pipeline")

    src = Gst.ElementFactory.make("pipewiresrc", "src")
    if src is None:
        raise RuntimeError("failed to create pipewiresrc element")
    if pw_fd is not None:
        dup_fd = os.dup(pw_fd)
        src.set_property("fd", dup_fd)
    src.set_property("path", str(int(node_id)))
    set_prop_if_supported(src, "do-timestamp", True)

    pre_enc_q = Gst.ElementFactory.make("queue", "pre_enc_q")
    if pre_enc_q is None:
        raise RuntimeError("failed to create pre-encoder queue element")
    set_prop_if_supported(pre_enc_q, "max-size-buffers", 1)
    set_prop_if_supported(pre_enc_q, "max-size-bytes", 0)
    set_prop_if_supported(pre_enc_q, "max-size-time", 0)
    set_enum_candidates(pre_enc_q, "leaky", [2, "downstream"])
    pace_raw_frames(pre_enc_q, fps)

    elements = [src, pre_enc_q]
    src_caps_str = (
        f"video/x-raw,width={width},height={height};video/x-raw"
        if prefer_src_size
        else "video/x-raw"
    )
    is_hevc = codec == "hevc"

    if kind == "nvenc-cuda":
        src_caps = Gst.ElementFactory.make("capsfilter", "src_caps")
        upload = Gst.ElementFactory.make("cudaupload", "upload")
        raw_caps = Gst.ElementFactory.make("capsfilter", "raw_caps")
        if src_caps is None or upload is None or raw_caps is None:
            raise RuntimeError("failed to create CUDA upload/caps elements")
        src_caps.set_property("caps", Gst.Caps.from_string(src_caps_str))

        cuda_ops = []
        if has_element("cudaconvertscale"):
            conv = Gst.ElementFactory.make("cudaconvertscale", "conv")
            if conv is None:
                raise RuntimeError("failed to create cudaconvertscale element")
            cuda_ops.append(conv)
        else:
            conv = Gst.ElementFactory.make("cudaconvert", "conv")
            scale = Gst.ElementFactory.make("cudascale", "scale")
            if conv is None or scale is None:
                raise RuntimeError("failed to create cudaconvert/cudascale elements")
            cuda_ops.extend([conv, scale])

        raw_caps.set_property(
            "caps",
            Gst.Caps.from_string(
                f"video/x-raw(memory:CUDAMemory),format=NV12,width={width},height={height},colorimetry=bt709;"
                f"video/x-raw(memory:CUDAMemory),format=NV12,width={width},height={height}"
            ),
        )
        nvenc_elem = "nvh265enc" if is_hevc else "nvh264enc"
        enc = Gst.ElementFactory.make(nvenc_elem, "enc")
        if enc is None:
            raise RuntimeError(f"failed to create {nvenc_elem} element")
        elements.extend([src_caps, upload, *cuda_ops, raw_caps])
    else:
        if prefer_src_size:
            src_caps = Gst.ElementFactory.make("capsfilter", "src_caps")
            if src_caps is None:
                raise RuntimeError("failed to create source capsfilter element")
            src_caps.set_property("caps", Gst.Caps.from_string(src_caps_str))
            elements.append(src_caps)

        vconv = Gst.ElementFactory.make("videoconvert", "vconv")
        raw_caps = Gst.ElementFactory.make("capsfilter", "raw_caps")
        if vconv is None or raw_caps is None:
            raise RuntimeError("failed to create videoconvert/capsfilter elements")
        set_prop_if_supported(vconv, "n-threads", 4)

        cpu_ops = [vconv]
        if not same_dimensions:
            vscale = Gst.ElementFactory.make("videoscale", "vscale")
            if vscale is None:
                raise RuntimeError("failed to create videoscale element")
            set_prop_if_supported(vscale, "n-threads", 4)
            set_enum_candidates(vscale, "method", ["lanczos", 3, "bicubic", 2, "bilinear", 1])
            cpu_ops.append(vscale)

        if kind == "nvenc":
            raw_caps_str = (
                f"video/x-raw,format={{BGRx,BGRA,NV12}},width={width},height={height},colorimetry=bt709;"
                f"video/x-raw,format={{BGRx,BGRA,NV12}},width={width},height={height}"
            )
        elif kind == "x264":
            raw_caps_str = (
                f"video/x-raw,format=I420,width={width},height={height},colorimetry=bt709;"
                f"video/x-raw,format=I420,width={width},height={height}"
            )
        else:
            raw_caps_str = (
                f"video/x-raw,format=NV12,width={width},height={height},colorimetry=bt709;"
                f"video/x-raw,format=NV12,width={width},height={height}"
            )
        raw_caps.set_property("caps", Gst.Caps.from_string(raw_caps_str))

        if kind == "nvenc":
            nvenc_elem = "nvh265enc" if is_hevc else "nvh264enc"
            enc = Gst.ElementFactory.make(nvenc_elem, "enc")
            if enc is None:
                raise RuntimeError(f"failed to create {nvenc_elem} element")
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
            if is_hevc:
                enc = Gst.ElementFactory.make("x265enc", "enc")
                if enc is None:
                    raise RuntimeError("failed to create x265enc element")
                set_enum_candidates(enc, "tune", ["zerolatency"])
                set_enum_candidates(enc, "speed-preset", ["ultrafast", "superfast"])
                set_prop_if_supported(enc, "bitrate", bitrate_kbps)
                set_prop_if_supported(enc, "key-int-max", gop_size)
            else:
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

        elements.extend([*cpu_ops, raw_caps])

    # PipeWire advertises variable rate (0/1). Supply NVENC with the
    # nominal rate for its per-frame budget without duplicating idle frames
    # or changing the compositor's timestamps.
    if kind in ("nvenc", "nvenc-cuda"):
        configure_nvenc(enc, bitrate_kbps, gop_size, fps)
        rate = Gst.ElementFactory.make("capssetter", "encoder_rate")
        if rate is not None:
            rate.set_property("caps", Gst.Caps.from_string(f"video/x-raw,framerate={fps}/1"))
            elements.append(rate)

    elements.append(enc)

    parser_name = "h265parse" if is_hevc else "h264parse"
    parser_caps_str = (
        "video/x-h265,stream-format=byte-stream,alignment=au"
        if is_hevc
        else "video/x-h264,stream-format=byte-stream,alignment=au"
    )
    parser = Gst.ElementFactory.make(parser_name, "parser")
    encoded_caps = Gst.ElementFactory.make("capsfilter", "h264_caps")
    sink = Gst.ElementFactory.make("appsink", "sink")
    if parser is None or encoded_caps is None or sink is None:
        raise RuntimeError(f"failed to create {parser_name}/appsink elements")

    set_prop_if_supported(parser, "config-interval", -1)
    encoded_caps.set_property(
        "caps",
        Gst.Caps.from_string(parser_caps_str),
    )
    set_prop_if_supported(sink, "emit-signals", False)
    set_prop_if_supported(sink, "sync", False)
    set_prop_if_supported(sink, "max-buffers", 8)
    set_prop_if_supported(sink, "drop", False)

    elements.extend([parser, encoded_caps, sink])

    for elem in elements:
        if not pipeline.add(elem):
            raise RuntimeError(f"failed adding GStreamer element {elem.get_name()}")
    for prev_elem, next_elem in zip(elements, elements[1:]):
        if not prev_elem.link(next_elem):
            raise RuntimeError(
                f"failed linking {prev_elem.get_name()} -> {next_elem.get_name()}"
            )

    return pipeline, src, enc, sink


def start_best_pipeline(
    candidates,
    node_id,
    pw_fd,
    width,
    height,
    bitrate_kbps,
    gop_size,
    fps,
    prefer_src_size=False,
    codec="h264",
    same_dimensions=False,
):
    errors = []
    total = len(candidates)
    for idx, kind in enumerate(candidates):
        pipeline = None
        try:
            pipeline, src, enc, sink = build_pipeline_for_encoder(
                kind,
                node_id,
                pw_fd,
                width,
                height,
                bitrate_kbps,
                gop_size,
                fps,
                prefer_src_size=prefer_src_size,
                codec=codec,
                same_dimensions=same_dimensions,
            )
            ret = pipeline.set_state(Gst.State.PLAYING)
            if ret == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError(f"{kind} rejected transition to PLAYING")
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
                    raise RuntimeError(f"{kind} bus error: {err}")
                raise RuntimeError(f"{kind} failed to reach PLAYING state ({state})")
            return kind, pipeline, src, enc, sink
        except Exception as exc:
            errors.append(f"{kind}: {exc}")
            if idx + 1 < total:
                sys.stderr.write(f"PIPELINE_FALLBACK {kind}: {exc}\n")
                sys.stderr.flush()
            if pipeline is not None:
                try:
                    pipeline.set_state(Gst.State.NULL)
                except Exception:
                    pass
    raise RuntimeError("; ".join(errors) if errors else "no H.264 encoder available")


def resolve_mutter_monitor(bus, requested_connector, fallback_w, fallback_h):
    state = bus.call_sync(
        MUTTER_DC_BUS,
        MUTTER_DC_PATH,
        MUTTER_DC_BUS,
        "GetCurrentState",
        None,
        None,
        Gio.DBusCallFlags.NONE,
        5000,
        None,
    ).unpack()
    monitors = state[1]
    logical_monitors = state[2] if len(state) > 2 else []

    primary_connector = None
    for lm in logical_monitors:
        if len(lm) >= 6 and bool(lm[4]) and lm[5]:
            primary_connector = lm[5][0][0]
            break

    chosen = None
    for mon in monitors:
        connector = mon[0][0]
        if requested_connector and connector == requested_connector:
            chosen = mon
            break
        if not requested_connector and primary_connector and connector == primary_connector:
            chosen = mon
            break
    if chosen is None and monitors:
        chosen = monitors[0]
    if chosen is None:
        raise RuntimeError(
            "no active monitor reported by org.gnome.Mutter.DisplayConfig"
        )

    connector = chosen[0][0]
    stream_w, stream_h = fallback_w, fallback_h
    for mode in chosen[1]:
        props = mode[6] if len(mode) > 6 and isinstance(mode[6], dict) else {}
        if props.get("is-current"):
            stream_w, stream_h = int(mode[1]), int(mode[2])
            break
    return connector, stream_w, stream_h


def main():
    if len(sys.argv) != 12:
        emit_error(
            "invalid_config",
            "expected 11 arguments to Wayland direct H.264 bridge",
        )
        return 2

    backend_pref = sys.argv[1]  # auto | mutter | portal
    encoder_pref = sys.argv[2]  # auto | nvenc | vaapi | x264
    types_mask = int(sys.argv[3])
    portal_cursor_mode = int(sys.argv[4])
    mutter_cursor_mode = int(sys.argv[5])
    persist_mode = int(sys.argv[6])
    width = int(sys.argv[7])
    height = int(sys.argv[8])
    fps = int(sys.argv[9])
    bitrate_kbps = int(sys.argv[10])
    gop_size = int(sys.argv[11])

    allow_interactive = os.environ.get("QUICKMOTE_ALLOW_INTERACTIVE", "1") == "1"
    start_timeout_secs = int(os.environ.get("QUICKMOTE_START_TIMEOUT_SECS", "60"))
    requested_connector = os.environ.get("QUICKMOTE_CONNECTOR", "").strip()
    scale_percent = max(50, min(100, int(os.environ.get("QUICKMOTE_SCALE_PERCENT", "100"))))

    restore_token = sys.stdin.readline().strip()
    used_token = bool(restore_token)

    Gst.init(None)

    for core_elem in ("pipewiresrc", "appsink"):
        if not has_element(core_elem):
            emit_error(
                "encoder_unavailable",
                f"missing required GStreamer element: {core_elem}",
            )
            return 1

    def resolve_effective_pipeline(stream_w, stream_h):
        if width > 0 and height > 0:
            eff_w = max(2, width - (width % 2))
            eff_h = max(2, height - (height % 2))
        else:
            raw_w = stream_w if stream_w >= 2 else 1920
            raw_h = stream_h if stream_h >= 2 else 1080
            scaled_w = (raw_w * scale_percent) // 100
            scaled_h = (raw_h * scale_percent) // 100
            eff_w = max(2, scaled_w - (scaled_w % 2))
            eff_h = max(2, scaled_h - (scaled_h % 2))
        stream_codec, stream_candidates = choose_codec_and_candidates(
            encoder_pref, eff_w, eff_h
        )
        req_parser = "h265parse" if stream_codec == "hevc" else "h264parse"
        if not has_element(req_parser):
            raise RuntimeError(f"missing required GStreamer element: {req_parser}")
        if not stream_candidates:
            raise RuntimeError(
                f"no GStreamer {stream_codec.upper()} encoder plugin available for preference '{encoder_pref}'"
            )
        return eff_w, eff_h, stream_codec, stream_candidates

    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    sender = bus.get_unique_name().lstrip(":").replace(".", "_")
    pid = os.getpid()
    counter = [0]

    cleanup_fn = [lambda: None]
    stop_event = threading.Event()
    inhibit_handle = acquire_idle_inhibit(bus)
    pipeline_lock = threading.Lock()
    active_pipeline_refs = {"enc": None, "appsink": None, "kind": None, "bitrate": bitrate_kbps}
    ctrl_started = [False]

    def next_token(prefix):
        counter[0] += 1
        return f"quickmote_{prefix}_{pid}_{counter[0]}"

    def handle_term(_signum, _frame):
        stop_event.set()

    signal.signal(signal.SIGTERM, handle_term)
    signal.signal(signal.SIGINT, handle_term)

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
        return Gst.Event.new_custom(
            Gst.EventType.CUSTOM_UPSTREAM,
            struct_fku,
        )

    def ensure_stdin_control_loop():
        if ctrl_started[0]:
            return
        ctrl_started[0] = True

        def stdin_control_loop():
            try:
                for raw_line in sys.stdin:
                    cmd = raw_line.strip().upper()
                    if cmd == "KEYFRAME":
                        # Isolate keyframe event errors so a transient pad error never terminates capture.
                        try:
                            with pipeline_lock:
                                cur_enc = active_pipeline_refs["enc"]
                                cur_sink = active_pipeline_refs["appsink"]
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
                                    active_pipeline_refs["bitrate"] = new_kbps
                                    cur_enc = active_pipeline_refs["enc"]
                                    cur_kind = active_pipeline_refs["kind"]
                                apply_live_bitrate(cur_enc, cur_kind, new_kbps, fps)
                        except Exception as exc:
                            sys.stderr.write(f"WARN bitrate_update_failed: {exc}\n")
                            sys.stderr.flush()
                    elif cmd == "STOP":
                        stop_event.set()
                        break
            except Exception:
                pass
            finally:
                stop_event.set()

        ctrl_thread = threading.Thread(target=stdin_control_loop, daemon=True)
        ctrl_thread.start()

    def stream_encoded_frames(
        node_id,
        pw_fd,
        ready_builder,
        target_w,
        target_h,
        stream_codec,
        stream_candidates,
        reacquire_fn=None,
        same_dimensions=False,
    ):
        current_node_id = node_id
        current_pw_fd = pw_fd
        ready_sent = False
        backoff_secs = STREAM_RECOVERY_INITIAL_BACKOFF_SECS
        out = sys.stdout.buffer
        pull_timeout_ns = 100 * Gst.MSECOND
        exit_code = 0

        try:
            while not stop_event.is_set():
                with pipeline_lock:
                    cur_bitrate_kbps = active_pipeline_refs["bitrate"]
                try:
                    active_encoder, pipeline, src_elem, enc_elem, appsink = start_best_pipeline(
                        stream_candidates,
                        current_node_id,
                        current_pw_fd,
                        target_w,
                        target_h,
                        cur_bitrate_kbps,
                        gop_size,
                        fps,
                        prefer_src_size=(types_mask == 4),
                        codec=stream_codec,
                        same_dimensions=same_dimensions,
                    )
                except Exception as exc:
                    if not ready_sent:
                        emit_error("encoder_unavailable", f"failed starting H.264 pipeline: {exc}")
                        exit_code = 1
                        break
                    sys.stderr.write(f"WARN pipeline_recovery_failed: {exc}\n")
                    sys.stderr.flush()
                    if stop_event.wait(backoff_secs):
                        break
                    backoff_secs = min(STREAM_RECOVERY_MAX_BACKOFF_SECS, backoff_secs * 2.0)
                    if reacquire_fn is not None:
                        try:
                            new_node_id, new_pw_fd = reacquire_fn()
                            if current_pw_fd is not None and current_pw_fd != new_pw_fd:
                                try:
                                    os.close(current_pw_fd)
                                except Exception:
                                    pass
                            current_node_id = new_node_id
                            current_pw_fd = new_pw_fd
                        except Exception as re_exc:
                            sys.stderr.write(f"WARN stream_reacquire_failed: {re_exc}\n")
                            sys.stderr.flush()
                    continue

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

                with pipeline_lock:
                    active_pipeline_refs["enc"] = enc_elem
                    active_pipeline_refs["appsink"] = appsink
                    active_pipeline_refs["kind"] = active_encoder

                if not ready_sent:
                    ready_line = ready_builder(active_encoder)
                    sys.stderr.write(f"{ready_line}\n")
                    sys.stderr.flush()
                    ready_sent = True
                    ensure_stdin_control_loop()

                gst_bus = pipeline.get_bus()
                interrupted_reason = None
                pipe_broken = False
                frames_in_epoch = 0

                try:
                    while not stop_event.is_set():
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
                                        interrupted_reason = f"GST_ERROR {err}"
                                        sys.stderr.write(f"{interrupted_reason}\n")
                                        sys.stderr.flush()
                                    else:
                                        interrupted_reason = "GST_EOS"
                                        sys.stderr.write("WARN stream_eos_received; recovering\n")
                                        sys.stderr.flush()
                                    break
                            continue

                        buf = sample.get_buffer()
                        if buf is None:
                            continue

                        now_ns = time.monotonic_ns()
                        is_keyframe = not buf.has_flags(Gst.BufferFlags.DELTA_UNIT)
                        flags = ENCODED_FRAME_FLAG_KEYFRAME if is_keyframe else 0
                        if stream_codec == "hevc":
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
                            out.write(header)
                            out.write(payload)
                            out.flush()
                        except (BrokenPipeError, OSError):
                            pipe_broken = True
                            break

                        frames_in_epoch += 1
                        if frames_in_epoch == 1:
                            backoff_secs = STREAM_RECOVERY_INITIAL_BACKOFF_SECS
                finally:
                    with pipeline_lock:
                        active_pipeline_refs["enc"] = None
                        active_pipeline_refs["appsink"] = None
                    try:
                        pipeline.set_state(Gst.State.NULL)
                    except Exception:
                        pass

                if pipe_broken or stop_event.is_set():
                    break

                if interrupted_reason is not None:
                    sys.stderr.write(
                        f"WARN stream_interrupted ({interrupted_reason}); retrying in {backoff_secs:.1f}s\n"
                    )
                    sys.stderr.flush()
                    if stop_event.wait(backoff_secs):
                        break
                    backoff_secs = min(STREAM_RECOVERY_MAX_BACKOFF_SECS, backoff_secs * 2.0)
                    if reacquire_fn is not None:
                        try:
                            new_node_id, new_pw_fd = reacquire_fn()
                            if current_pw_fd is not None and current_pw_fd != new_pw_fd:
                                try:
                                    os.close(current_pw_fd)
                                except Exception:
                                    pass
                            current_node_id = new_node_id
                            current_pw_fd = new_pw_fd
                        except Exception as re_exc:
                            sys.stderr.write(f"WARN stream_reacquire_failed: {re_exc}\n")
                            sys.stderr.flush()
        finally:
            if current_pw_fd is not None:
                try:
                    os.close(current_pw_fd)
                except Exception:
                    pass
            try:
                cleanup_fn[0]()
            except Exception:
                pass
        return exit_code

    def open_mutter_stream():
        sess_path = bus.call_sync(
            MUTTER_SC_BUS,
            MUTTER_SC_PATH,
            MUTTER_SC_BUS,
            "CreateSession",
            GLib.Variant("(a{sv})", ({},)),
            GLib.VariantType("(o)"),
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        ).unpack()[0]

        def stop_mutter():
            try:
                bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "Stop",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    2000,
                    None,
                )
            except Exception:
                pass

        try:
            virtual_only = types_mask == 4
            if virtual_only:
                stream_w = width if width >= 2 else 1920
                stream_h = height if height >= 2 else 1080
                stream_path = bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "RecordVirtual",
                    GLib.Variant(
                        "(a{sv})",
                        (
                            {
                                "cursor-mode": GLib.Variant("u", mutter_cursor_mode),
                                "is-platform": GLib.Variant("b", False),
                            },
                        ),
                    ),
                    GLib.VariantType("(o)"),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                ).unpack()[0]
            else:
                connector, stream_w, stream_h = resolve_mutter_monitor(
                    bus, requested_connector, width, height
                )
                stream_path = bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "RecordMonitor",
                    GLib.Variant(
                        "(sa{sv})",
                        (
                            connector,
                            {"cursor-mode": GLib.Variant("u", mutter_cursor_mode)},
                        ),
                    ),
                    GLib.VariantType("(o)"),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                ).unpack()[0]

            loop = GLib.MainLoop()
            got = {"node_id": None, "timed_out": False}

            def on_pw(_c, _s, _p, _i, _sig, params):
                got["node_id"] = int(params.unpack()[0])
                if loop.is_running():
                    loop.quit()

            sub = bus.signal_subscribe(
                MUTTER_SC_BUS,
                MUTTER_SC_STREAM_IFACE,
                "PipeWireStreamAdded",
                stream_path,
                None,
                Gio.DBusSignalFlags.NONE,
                on_pw,
            )
            try:
                bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "Start",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                )
                if got["node_id"] is None:
                    tid = GLib.timeout_add_seconds(
                        5,
                        lambda: (
                            got.__setitem__("timed_out", True),
                            loop.quit(),
                            False,
                        )[2],
                    )
                    loop.run()
                    if not got["timed_out"]:
                        GLib.source_remove(tid)
            finally:
                bus.signal_unsubscribe(sub)

            if got["node_id"] is None or got["node_id"] <= 0:
                stop_mutter()
                raise RuntimeError(
                    "Mutter ScreenCast did not emit a PipeWire stream node"
                )

            return got["node_id"], stream_w, stream_h, stop_mutter
        except Exception:
            stop_mutter()
            raise

    def try_mutter_direct():
        node_id, stream_w, stream_h, stop_mutter = open_mutter_stream()
        cleanup_fn[0] = stop_mutter

        def reacquire_mutter():
            try:
                cleanup_fn[0]()
            except Exception:
                pass
            new_node_id, _w, _h, new_stop = open_mutter_stream()
            cleanup_fn[0] = new_stop
            return new_node_id, None

        try:
            eff_w, eff_h, stream_codec, stream_candidates = resolve_effective_pipeline(
                stream_w, stream_h
            )
        except Exception as exc:
            stop_mutter()
            emit_error("encoder_unavailable", str(exc))
            return 1

        def build_ready(enc_name):
            return (
                f"READY backend=mutter-screencast encoder={enc_name} codec={stream_codec} "
                f"node_id={node_id} stream_width={eff_w} stream_height={eff_h} "
                f"used_restore_token=false display_picker_shown=false restore_token="
            )

        return stream_encoded_frames(
            node_id,
            None,
            build_ready,
            eff_w,
            eff_h,
            stream_codec,
            stream_candidates,
            reacquire_fn=reacquire_mutter,
            same_dimensions=(stream_w == eff_w and stream_h == eff_h),
        )

    def run_xdg_portal():
        if not used_token and not allow_interactive:
            emit_error(
                "permission_denied",
                "no persisted ScreenCast restore_token for unattended xdg-desktop-portal capture",
            )
            return 1

        session_handle = [None]

        def close_portal():
            if session_handle[0]:
                try:
                    bus.call_sync(
                        PORTAL_BUS,
                        session_handle[0],
                        SESSION_IFACE,
                        "Close",
                        None,
                        None,
                        Gio.DBusCallFlags.NONE,
                        2000,
                        None,
                    )
                except Exception:
                    pass

        cleanup_fn[0] = close_portal

        # 1. CreateSession
        req_tok = next_token("create")
        sess_tok = next_token("sess")
        create_opts = {
            "handle_token": GLib.Variant("s", req_tok),
            "session_handle_token": GLib.Variant("s", sess_tok),
        }
        expected_create = f"/org/freedesktop/portal/desktop/request/{sender}/{req_tok}"
        loop = GLib.MainLoop()
        create_res = {"done": False, "code": None, "results": None, "timed_out": False}

        def on_create(_c, _s, _p, _i, _sig, params):
            code, res_dict = params.unpack()
            create_res["done"] = True
            create_res["code"] = int(code)
            create_res["results"] = res_dict
            if loop.is_running():
                loop.quit()

        sub = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_create,
            None,
            Gio.DBusSignalFlags.NONE,
            on_create,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "CreateSession",
                GLib.Variant("(a{sv})", (create_opts,)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not create_res["done"]:
                tid = GLib.timeout_add_seconds(
                    10,
                    lambda: (
                        create_res.__setitem__("timed_out", True),
                        loop.quit(),
                        False,
                    )[2],
                )
                loop.run()
                if not create_res["timed_out"]:
                    GLib.source_remove(tid)
        finally:
            bus.signal_unsubscribe(sub)

        if not create_res["done"] or create_res["code"] != 0:
            emit_error(
                "backend_unavailable",
                f"CreateSession failed (code={create_res['code']})",
            )
            return 1

        session_handle[0] = create_res["results"].get("session_handle")
        if not session_handle[0]:
            emit_error("backend_unavailable", "CreateSession returned no session_handle")
            return 1

        # 2. SelectSources
        sel_tok = next_token("select")
        expected_sel = f"/org/freedesktop/portal/desktop/request/{sender}/{sel_tok}"
        sel_opts = {
            "handle_token": GLib.Variant("s", sel_tok),
            "types": GLib.Variant("u", types_mask),
            "cursor_mode": GLib.Variant("u", portal_cursor_mode),
            "persist_mode": GLib.Variant("u", persist_mode),
        }
        if used_token:
            sel_opts["restore_token"] = GLib.Variant("s", restore_token)

        loop2 = GLib.MainLoop()
        sel_res = {"done": False, "code": None, "timed_out": False}

        def on_sel(_c, _s, _p, _i, _sig, params):
            code, _ = params.unpack()
            sel_res["done"] = True
            sel_res["code"] = int(code)
            if loop2.is_running():
                loop2.quit()

        sub2 = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_sel,
            None,
            Gio.DBusSignalFlags.NONE,
            on_sel,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "SelectSources",
                GLib.Variant("(oa{sv})", (session_handle[0], sel_opts)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not sel_res["done"]:
                tid2 = GLib.timeout_add_seconds(
                    10,
                    lambda: (
                        sel_res.__setitem__("timed_out", True),
                        loop2.quit(),
                        False,
                    )[2],
                )
                loop2.run()
                if not sel_res["timed_out"]:
                    GLib.source_remove(tid2)
        finally:
            bus.signal_unsubscribe(sub2)

        if not sel_res["done"] or sel_res["code"] != 0:
            emit_error(
                "backend_unavailable",
                f"SelectSources failed (code={sel_res['code']})",
            )
            close_portal()
            return 1

        # 3. Start
        start_tok = next_token("start")
        expected_start = f"/org/freedesktop/portal/desktop/request/{sender}/{start_tok}"
        start_opts = {"handle_token": GLib.Variant("s", start_tok)}
        loop3 = GLib.MainLoop()
        start_res = {"done": False, "code": None, "results": None, "timed_out": False}
        t_start = time.monotonic()

        def on_start(_c, _s, _p, _i, _sig, params):
            code, res_dict = params.unpack()
            start_res["done"] = True
            start_res["code"] = int(code)
            start_res["results"] = res_dict
            if loop3.is_running():
                loop3.quit()

        def on_start_timeout():
            start_res["timed_out"] = True
            try:
                bus.call_sync(
                    PORTAL_BUS,
                    expected_start,
                    REQUEST_IFACE,
                    "Close",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    2000,
                    None,
                )
            except Exception:
                pass
            if loop3.is_running():
                loop3.quit()
            return False

        sub3 = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_start,
            None,
            Gio.DBusSignalFlags.NONE,
            on_start,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "Start",
                GLib.Variant("(osa{sv})", (session_handle[0], "", start_opts)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not start_res["done"]:
                tid3 = GLib.timeout_add_seconds(
                    max(1, start_timeout_secs), on_start_timeout
                )
                loop3.run()
                if not start_res["timed_out"]:
                    GLib.source_remove(tid3)
        finally:
            bus.signal_unsubscribe(sub3)

        start_elapsed_ms = int((time.monotonic() - t_start) * 1000)

        if start_res["timed_out"]:
            close_portal()
            if used_token and not allow_interactive:
                emit_error(
                    "restore_token_rejected",
                    "stored restore_token triggered interactive picker timeout in unattended mode",
                )
            else:
                emit_error(
                    "permission_denied",
                    f"portal ScreenCast.Start timed out after {start_timeout_secs}s",
                )
            return 1

        if not start_res["done"]:
            close_portal()
            emit_error(
                "backend_unavailable",
                "portal ScreenCast.Start returned no response",
            )
            return 1

        if start_res["code"] == 1:
            close_portal()
            emit_error(
                "permission_denied",
                "portal ScreenCast request was cancelled by user",
            )
            return 1
        if start_res["code"] != 0:
            close_portal()
            emit_error(
                "backend_unavailable",
                f"portal ScreenCast.Start failed with response code {start_res['code']}",
            )
            return 1

        res_dict = start_res["results"] or {}
        streams = res_dict.get("streams") or []
        if not streams:
            close_portal()
            emit_error(
                "backend_unavailable",
                "portal ScreenCast.Start returned no PipeWire streams",
            )
            return 1

        node_id, props = streams[0]
        stream_size = props.get("size") if isinstance(props, dict) else None
        stream_w = (
            int(stream_size[0]) if stream_size and len(stream_size) >= 2 else width
        )
        stream_h = (
            int(stream_size[1]) if stream_size and len(stream_size) >= 2 else height
        )
        new_token = res_dict.get("restore_token") or ""
        display_picker_shown = (not used_token) or (start_elapsed_ms > 1500)

        # 4. OpenPipeWireRemote
        reply_fd, fd_list = bus.call_with_unix_fd_list_sync(
            PORTAL_BUS,
            PORTAL_PATH,
            SCREENCAST_IFACE,
            "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (session_handle[0], {})),
            GLib.VariantType("(h)"),
            Gio.DBusCallFlags.NONE,
            10000,
            None,
            None,
        )
        fd_index = reply_fd.unpack()[0]
        pw_fd = fd_list.steal_fds()[fd_index]

        try:
            eff_w, eff_h, stream_codec, stream_candidates = resolve_effective_pipeline(
                stream_w, stream_h
            )
        except Exception as exc:
            try:
                os.close(pw_fd)
            except Exception:
                pass
            close_portal()
            emit_error("encoder_unavailable", str(exc))
            return 1

        def build_ready(enc_name):
            return (
                f"READY backend=xdg-desktop-portal encoder={enc_name} codec={stream_codec} "
                f"node_id={int(node_id)} stream_width={eff_w} stream_height={eff_h} "
                f"used_restore_token={'true' if used_token else 'false'} "
                f"display_picker_shown={'true' if display_picker_shown else 'false'} "
                f"restore_token={new_token}"
            )

        return stream_encoded_frames(
            int(node_id),
            pw_fd,
            build_ready,
            eff_w,
            eff_h,
            stream_codec,
            stream_candidates,
            same_dimensions=(stream_w == eff_w and stream_h == eff_h),
        )

    try:
        if backend_pref == "mutter":
            try:
                return try_mutter_direct()
            except Exception as exc:
                emit_error(
                    "backend_unavailable",
                    f"Mutter direct ScreenCast failed: {exc}",
                )
                return 1
        elif backend_pref == "portal":
            return run_xdg_portal()
        else:
            try:
                return try_mutter_direct()
            except Exception as mutter_exc:
                sys.stderr.write(f"FALLBACK mutter->portal: {mutter_exc}\n")
                sys.stderr.flush()
                return run_xdg_portal()
    except Exception as exc:
        emit_error("io", str(exc))
        try:
            cleanup_fn[0]()
        except Exception:
            pass
        return 1
    finally:
        release_idle_inhibit(bus, inhibit_handle)


if __name__ == "__main__":
    sys.exit(main())
"#;

/// A single captured and H.264-encoded Access Unit with monotonic microsecond timing marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedCaptureFrame {
    /// Zero-based monotonically increasing encoded frame sequence number.
    pub sequence: u64,
    /// Whether this Access Unit is a keyframe (IDR / non-delta unit).
    pub is_keyframe: bool,
    /// Monotonic microsecond timestamp when capture of this frame began.
    pub capture_start_us: u64,
    /// Monotonic microsecond timestamp when capture of this frame completed.
    pub capture_done_us: u64,
    /// Monotonic microsecond timestamp when encoding of this frame began.
    pub encode_start_us: u64,
    /// Monotonic microsecond timestamp when encoding of this frame completed.
    pub encode_done_us: u64,
    /// Encoded H.264 Annex-B byte-stream Access Unit payload.
    pub payload: Vec<u8>,
}

impl EncodedCaptureFrame {
    /// Returns the elapsed capture duration in microseconds, saturating at zero.
    #[must_use]
    pub const fn capture_duration_us(&self) -> u64 {
        self.capture_done_us.saturating_sub(self.capture_start_us)
    }

    /// Returns the elapsed encode duration in microseconds, saturating at zero.
    #[must_use]
    pub const fn encode_duration_us(&self) -> u64 {
        self.encode_done_us.saturating_sub(self.encode_start_us)
    }
}

/// Encodes an H.264 Access Unit payload into a binary `QMEH` framed packet.
///
/// The wire header is 28 little-endian bytes:
/// `magic ("QMEH", 4B) | flags (u32, 4B) | capture_us (u64, 8B) | encode_us (u64, 8B) | payload_len (u32, 4B)`.
///
/// # Errors
///
/// Returns [`CaptureError::InvalidConfig`] if `payload` is empty or exceeds
/// [`MAX_ENCODED_FRAME_BYTES`].
pub fn encode_qmeh_frame(
    is_keyframe: bool,
    capture_us: u64,
    encode_us: u64,
    payload: &[u8],
) -> Result<Vec<u8>, CaptureError> {
    if payload.is_empty() {
        return Err(CaptureError::InvalidConfig(
            "QMEH encoded frame payload must not be empty".into(),
        ));
    }
    let payload_len = u32::try_from(payload.len()).map_err(|_| {
        CaptureError::InvalidConfig(format!(
            "QMEH encoded frame payload exceeds u32 length ({} bytes)",
            payload.len()
        ))
    })?;
    if payload_len > MAX_ENCODED_FRAME_BYTES {
        return Err(CaptureError::InvalidConfig(format!(
            "QMEH encoded frame payload ({payload_len} bytes) exceeds maximum ({MAX_ENCODED_FRAME_BYTES} bytes)"
        )));
    }

    let flags = if is_keyframe {
        ENCODED_FRAME_FLAG_KEYFRAME
    } else {
        0
    };

    let mut out = Vec::with_capacity(ENCODED_FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(ENCODED_FRAME_MAGIC);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&capture_us.to_le_bytes());
    out.extend_from_slice(&encode_us.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn read_next_qmeh_frame_with_clock<R: Read, F: FnOnce() -> u64>(
    reader: &mut R,
    sequence: u64,
    clock_us: F,
) -> Result<EncodedCaptureFrame, CaptureError> {
    let mut header = [0u8; ENCODED_FRAME_HEADER_BYTES];
    let mut header_read = 0usize;

    while header_read < ENCODED_FRAME_HEADER_BYTES {
        match reader.read(&mut header[header_read..]) {
            Ok(0) => {
                if header_read == 0 {
                    return Err(CaptureError::EndOfStream);
                }
                return Err(CaptureError::Io(format!(
                    "truncated QMEH frame header after {header_read} of {ENCODED_FRAME_HEADER_BYTES} bytes"
                )));
            }
            Ok(n) => header_read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(CaptureError::Io(format!(
                    "failed reading QMEH frame header: {err}"
                )));
            }
        }
    }

    if &header[0..4] != ENCODED_FRAME_MAGIC {
        return Err(CaptureError::Io(format!(
            "invalid QMEH frame magic: {:02x?}",
            &header[0..4]
        )));
    }

    let flags = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let capture_us = u64::from_le_bytes([
        header[8], header[9], header[10], header[11], header[12], header[13], header[14],
        header[15],
    ]);
    let encode_us = u64::from_le_bytes([
        header[16], header[17], header[18], header[19], header[20], header[21], header[22],
        header[23],
    ]);
    let payload_len = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);

    if payload_len == 0 {
        return Err(CaptureError::Io(
            "invalid QMEH frame payload length: 0 bytes".into(),
        ));
    }
    if payload_len > MAX_ENCODED_FRAME_BYTES {
        return Err(CaptureError::Io(format!(
            "QMEH frame payload length {payload_len} exceeds maximum {MAX_ENCODED_FRAME_BYTES} bytes"
        )));
    }

    let payload_len_usize = usize::try_from(payload_len).map_err(|_| {
        CaptureError::Io(format!(
            "QMEH frame payload length {payload_len} does not fit usize"
        ))
    })?;
    let mut payload = vec![0u8; payload_len_usize];
    reader.read_exact(&mut payload).map_err(|err| {
        CaptureError::Io(format!(
            "truncated or unreadable QMEH frame payload (expected {payload_len} bytes): {err}"
        ))
    })?;

    let now_us = clock_us();
    let encode_done_us = now_us;
    let encode_start_us = encode_done_us.saturating_sub(encode_us);
    let capture_done_us = encode_start_us;
    let capture_start_us = capture_done_us.saturating_sub(capture_us);

    Ok(EncodedCaptureFrame {
        sequence,
        is_keyframe: (flags & ENCODED_FRAME_FLAG_KEYFRAME) != 0,
        capture_start_us,
        capture_done_us,
        encode_start_us,
        encode_done_us,
        payload,
    })
}

/// Classifies an unexpected stdout EOF from the Wayland encoded H.264 bridge subprocess.
///
/// If the subprocess exited with a non-zero exit code or emitted a `GST_ERROR` / `ERROR ` line on
/// `stderr`, returns [`CaptureError::Io`] carrying the sanitized diagnostic tail rather than
/// silently masking the failure as a clean [`CaptureError::EndOfStream`].
#[must_use]
pub fn classify_unexpected_bridge_eof(exit_code: Option<i32>, stderr_log: &str) -> CaptureError {
    classify_unexpected_bridge_eof_with_name("Wayland encoded bridge", exit_code, stderr_log)
}

/// Classifies an unexpected stdout EOF from a named direct encoded capture bridge subprocess.
///
/// If the subprocess exited with a non-zero exit code or emitted a `GST_ERROR` / `ERROR ` line on
/// `stderr`, returns [`CaptureError::Io`] prefixed with `bridge_name` and carrying the sanitized
/// diagnostic tail rather than silently masking the failure as a clean
/// [`CaptureError::EndOfStream`].
#[must_use]
pub fn classify_unexpected_bridge_eof_with_name(
    bridge_name: &str,
    exit_code: Option<i32>,
    stderr_log: &str,
) -> CaptureError {
    let relevant: Vec<&str> = stderr_log
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("READY ") && !line.starts_with("READY_ENCODED ")
        })
        .collect();
    let has_error_marker = relevant
        .iter()
        .any(|line| line.starts_with("GST_ERROR") || line.starts_with("ERROR "));
    let non_zero_exit = exit_code.is_some_and(|code| code != 0);

    if non_zero_exit || has_error_marker {
        let tail = relevant
            .iter()
            .rev()
            .take(4)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        let code_str = exit_code.map_or_else(|| "unknown".to_string(), |c| c.to_string());
        if tail.is_empty() {
            CaptureError::Io(format!(
                "{bridge_name} exited unexpectedly (exit_code={code_str})"
            ))
        } else {
            CaptureError::Io(format!(
                "{bridge_name} exited unexpectedly (exit_code={code_str}): {tail}"
            ))
        }
    } else {
        CaptureError::EndOfStream
    }
}

/// Reads and validates the next binary `QMEH`-framed H.264 Access Unit from `reader`.
///
/// Timestamps are anchored to `now_us` as `encode_done_us`, deriving `encode_start_us`,
/// `capture_done_us`, and `capture_start_us` via saturating subtraction of `encode_us` and
/// `capture_us`.
///
/// # Errors
///
/// - Returns [`CaptureError::EndOfStream`] on a clean EOF at the frame boundary (zero bytes read).
/// - Returns [`CaptureError::Io`] on mid-frame truncation, invalid magic bytes, zero payload
///   length, payload length exceeding [`MAX_ENCODED_FRAME_BYTES`], or underlying I/O errors.
pub fn read_next_qmeh_frame<R: Read>(
    reader: &mut R,
    sequence: u64,
    now_us: u64,
) -> Result<EncodedCaptureFrame, CaptureError> {
    read_next_qmeh_frame_with_clock(reader, sequence, || now_us)
}

/// Caller preference for selecting a direct GStreamer H.264 encoder plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DirectEncoderPreference {
    /// Probe hardware encoders in priority order (`nvenc-cuda` -> `nvenc` -> `vaapi` -> `x264`).
    #[default]
    Auto,
    /// Require NVIDIA NVENC (`nvh264enc`, preferring CUDA zero-copy conversion when available).
    Nvenc,
    /// Require VA-API hardware H.264 encoding (`vah264enc` or `vaapih264enc`).
    VaApi,
    /// Require software `x264enc` zero-latency encoding.
    X264,
}

impl DirectEncoderPreference {
    /// Returns the wire/CLI identifier for this encoder preference.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Nvenc => "nvenc",
            Self::VaApi => "vaapi",
            Self::X264 => "x264",
        }
    }
}

impl fmt::Display for DirectEncoderPreference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Concrete direct capture-and-encode hardware or software encoder kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectEncoderKind {
    /// NVIDIA NVENC fed via `cudaupload` and `cudaconvertscale` (or `cudaconvert ! cudascale`) in `memory:CUDAMemory`.
    NvencCuda,
    /// NVIDIA NVENC fed via `videoconvert ! videoscale` with zero-copy `BGRx`/`BGRA`/`NV12` passthrough when dimensions match.
    Nvenc,
    /// VA-API hardware H.264/HEVC encoder (`vah264enc` / `vaapih264enc` / `vah265enc` / `vaapih265enc`).
    VaApi,
    /// Apple VideoToolbox hardware H.264/HEVC encoder driven directly from `ScreenCaptureKit`.
    VideoToolbox,
    /// Software `x264enc`/`x265enc` (or CPU fallback) tuned for zero latency.
    X264,
}

impl DirectEncoderKind {
    /// Returns the stable lowercase wire identifier for this encoder kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NvencCuda => "nvenc-cuda",
            Self::Nvenc => "nvenc",
            Self::VaApi => "vaapi",
            Self::VideoToolbox => "videotoolbox",
            Self::X264 => "x264",
        }
    }

    /// Returns `true` if this encoder uses GPU hardware acceleration.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        match self {
            Self::NvencCuda | Self::Nvenc | Self::VaApi | Self::VideoToolbox => true,
            Self::X264 => false,
        }
    }

    fn from_wire_str(value: &str) -> Option<Self> {
        match value {
            "nvenc-cuda" => Some(Self::NvencCuda),
            "nvenc" => Some(Self::Nvenc),
            "vaapi" => Some(Self::VaApi),
            "videotoolbox" => Some(Self::VideoToolbox),
            "x264" => Some(Self::X264),
            _ => None,
        }
    }
}

impl fmt::Display for DirectEncoderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parsed handshake metadata emitted by the direct Wayland PipeWire-to-H.264/HEVC bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandEncodedReady {
    /// Active Wayland ScreenCast backend (`"mutter-screencast"` or `"xdg-desktop-portal"`).
    pub backend: String,
    /// Active direct GStreamer encoder selected by the bridge.
    pub encoder: DirectEncoderKind,
    /// Active direct video codec emitted by the bridge (`H264` or `Hevc`).
    pub codec: DirectVideoCodec,
    /// PipeWire node identifier returned by Mutter or `ScreenCast.Start`.
    pub pipewire_node_id: u32,
    /// Native compositor stream width in pixels prior to scaling.
    pub stream_width: u32,
    /// Native compositor stream height in pixels prior to scaling.
    pub stream_height: u32,
    /// Whether a stored `restore_token` was passed to `SelectSources`.
    pub used_restore_token: bool,
    /// Whether an interactive OS display picker dialog was observed.
    pub display_picker_shown: bool,
    /// Optional new or rotated `restore_token` issued by the portal.
    pub restore_token: Option<String>,
}

/// Parses a single control handshake line (`READY ...` or `ERROR ...`) emitted by the direct
/// Wayland PipeWire-to-H.264 bridge.
///
/// # Errors
///
/// Maps structured `ERROR code=... msg=...` lines to typed [`CaptureError`] variants
/// (`encoder_unavailable` and `backend_unavailable` -> [`CaptureError::BackendUnavailable`],
/// `permission_denied` -> [`CaptureError::PermissionDenied`],
/// `restore_token_rejected` -> [`CaptureError::RestoreTokenRejected`],
/// `invalid_config` -> [`CaptureError::InvalidConfig`]), and returns [`CaptureError::Io`] for
/// unrecognized lines or malformed `READY` fields.
pub fn parse_encoded_bridge_control_line(line: &str) -> Result<WaylandEncodedReady, CaptureError> {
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
            "restore_token_rejected" => CaptureError::RestoreTokenRejected(msg.to_string()),
            "encoder_unavailable" | "backend_unavailable" => {
                CaptureError::BackendUnavailable(msg.to_string())
            }
            _ => CaptureError::Io(msg.to_string()),
        });
    }

    let Some(rest) = trimmed.strip_prefix("READY ") else {
        return Err(CaptureError::Io(format!(
            "unexpected Wayland encoded bridge output: {trimmed}"
        )));
    };

    let mut backend = "xdg-desktop-portal".to_string();
    let mut encoder: Option<DirectEncoderKind> = None;
    let mut codec = DirectVideoCodec::H264;
    let mut node_id: Option<u32> = None;
    let mut stream_width: Option<u32> = None;
    let mut stream_height: Option<u32> = None;
    let mut used_restore_token: Option<bool> = None;
    let mut display_picker_shown: Option<bool> = None;
    let mut restore_token: Option<String> = None;

    for token in rest.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "backend" if !value.is_empty() => {
                backend = value.to_string();
            }
            "encoder" => {
                encoder = DirectEncoderKind::from_wire_str(value);
            }
            "codec" => {
                codec = DirectVideoCodec::from_wire_str(value).ok_or_else(|| {
                    CaptureError::Io(format!(
                        "unknown codec `{value}` in encoded bridge READY line"
                    ))
                })?;
            }
            "node_id" => {
                node_id = value.parse::<u32>().ok().filter(|&id| id > 0);
            }
            "stream_width" => {
                stream_width = value.parse::<u32>().ok().filter(|&w| w > 0);
            }
            "stream_height" => {
                stream_height = value.parse::<u32>().ok().filter(|&h| h > 0);
            }
            "used_restore_token" => {
                used_restore_token = match value {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
            "display_picker_shown" => {
                display_picker_shown = match value {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
            "restore_token" if !value.is_empty() => {
                restore_token = Some(value.to_string());
            }
            _ => {}
        }
    }

    Ok(WaylandEncodedReady {
        backend,
        encoder: encoder.ok_or_else(|| {
            CaptureError::Io("missing or unknown encoder in encoded bridge READY line".into())
        })?,
        codec,
        pipewire_node_id: node_id.ok_or_else(|| {
            CaptureError::Io("missing valid node_id in encoded bridge READY line".into())
        })?,
        stream_width: stream_width.ok_or_else(|| {
            CaptureError::Io("missing valid stream_width in encoded bridge READY line".into())
        })?,
        stream_height: stream_height.ok_or_else(|| {
            CaptureError::Io("missing valid stream_height in encoded bridge READY line".into())
        })?,
        used_restore_token: used_restore_token.ok_or_else(|| {
            CaptureError::Io("missing valid used_restore_token in encoded bridge READY line".into())
        })?,
        display_picker_shown: display_picker_shown.ok_or_else(|| {
            CaptureError::Io(
                "missing valid display_picker_shown in encoded bridge READY line".into(),
            )
        })?,
        restore_token,
    })
}

/// Configuration for direct single-process Wayland PipeWire-to-H.264 capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandEncodedConfig {
    /// Target encoded video width in pixels (`0` enables auto-native discovery; otherwise >= 2 and even).
    pub width: u32,
    /// Target encoded video height in pixels (`0` enables auto-native discovery; otherwise >= 2 and even).
    pub height: u32,
    /// Native display scale percentage when `width == 0 || height == 0` (`0` defaults to `100`, valid `50..=100`).
    pub scale_percent: u32,
    /// Maximum rate at which raw frames are submitted to the encoder.
    pub fps: u32,
    /// Target H.264 bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Maximum keyframe interval (GOP size) in frames.
    pub gop_size: u32,
    /// Optional hard limit on frames emitted before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Logical token store profile name (e.g., `"default"` or `"virtual"`).
    pub profile: String,
    /// Directory storing atomic `0600` portal restore token files.
    pub token_store_dir: PathBuf,
    /// Allowed portal source types (`Monitor`, `Window`, `Virtual`).
    pub source_types: Vec<PortalSourceType>,
    /// Requested cursor rendering mode.
    pub cursor_mode: PortalCursorMode,
    /// Whether an interactive portal display picker dialog is permitted on portal fallback.
    pub allow_interactive: bool,
    /// Timeout in seconds waiting for `ScreenCast.Start` portal response.
    pub start_timeout_secs: u16,
    /// Preferred Wayland ScreenCast D-Bus backend (`Auto`, `MutterDirect`, or `XdgPortal`).
    pub backend_preference: WaylandBackendPreference,
    /// Preferred GStreamer H.264 encoder plugin strategy.
    pub encoder_preference: DirectEncoderPreference,
    /// Optional monitor connector name (e.g., `"eDP-1"`) for direct Mutter `RecordMonitor`.
    pub connector: Option<String>,
}

/// Builds a validated low-latency GStreamer `parse_launch` pipeline description connecting
/// `pipewiresrc` directly into a hardware or software H.264 encoder and `appsink`.
///
/// Deliberately omits `videorate` so damage-driven Wayland PipeWire frames encode and emit
/// immediately with zero artificial frame-hold latency.
///
/// # Errors
///
/// Returns [`CaptureError::InvalidConfig`] if `node_id == 0`, `pw_fd` is negative, `width < 2`,
/// `height < 2`, either dimension is odd, `bitrate_kbps == 0`, or `gop_size == 0`.
pub fn build_direct_gst_pipeline_desc(
    node_id: u32,
    pw_fd: Option<i32>,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    gop_size: u32,
    encoder: DirectEncoderKind,
) -> Result<String, CaptureError> {
    build_direct_gst_pipeline_desc_for_codec(
        node_id,
        pw_fd,
        width,
        height,
        bitrate_kbps,
        gop_size,
        encoder,
        DirectVideoCodec::H264,
    )
}

/// Builds a validated low-latency GStreamer `parse_launch` pipeline description connecting
/// `pipewiresrc` directly into a hardware or software H.264 or HEVC encoder and `appsink`.
///
/// # Errors
///
/// Returns [`CaptureError::InvalidConfig`] if `node_id == 0`, `pw_fd` is negative, `width < 2`,
/// `height < 2`, either dimension is odd, `bitrate_kbps == 0`, or `gop_size == 0`.
#[allow(clippy::too_many_arguments)] // -- mirrors build_direct_gst_pipeline_desc plus explicit DirectVideoCodec selection
pub fn build_direct_gst_pipeline_desc_for_codec(
    node_id: u32,
    pw_fd: Option<i32>,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    gop_size: u32,
    encoder: DirectEncoderKind,
    codec: DirectVideoCodec,
) -> Result<String, CaptureError> {
    if node_id == 0 {
        return Err(CaptureError::InvalidConfig(
            "PipeWire node_id must be greater than zero".into(),
        ));
    }
    if let Some(fd) = pw_fd {
        if fd < 0 {
            return Err(CaptureError::InvalidConfig(
                "PipeWire file descriptor must be non-negative".into(),
            ));
        }
    }
    if width < 2 || height < 2 {
        return Err(CaptureError::InvalidConfig(format!(
            "encoded dimensions {width}x{height} must be at least 2x2"
        )));
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(CaptureError::InvalidConfig(format!(
            "encoded dimensions {width}x{height} must be even for 4:2:0 encoding"
        )));
    }
    if bitrate_kbps == 0 {
        return Err(CaptureError::InvalidConfig(
            "encoded bitrate_kbps must be greater than zero".into(),
        ));
    }
    if gop_size == 0 {
        return Err(CaptureError::InvalidConfig(
            "encoded gop_size must be greater than zero".into(),
        ));
    }

    let src = match pw_fd {
        Some(fd) => format!("pipewiresrc fd={fd} path={node_id} do-timestamp=true"),
        None => format!("pipewiresrc path={node_id} do-timestamp=true"),
    };
    let pre_enc_queue =
        "queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream";

    let (nvenc_elem, va_elem, sink) = match codec {
        DirectVideoCodec::H264 => (
            "nvh264enc",
            "vah264enc",
            "h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false",
        ),
        DirectVideoCodec::Hevc => (
            "nvh265enc",
            "vah265enc",
            "h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au ! appsink name=sink emit-signals=false sync=false max-buffers=8 drop=false",
        ),
    };

    let middle = match encoder {
        DirectEncoderKind::NvencCuda => format!(
            "video/x-raw ! cudaupload ! cudaconvertscale ! video/x-raw(memory:CUDAMemory),format=NV12,width={width},height={height},colorimetry=bt709 ! {nvenc_elem} preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate={bitrate_kbps} gop-size={gop_size} bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 temporal-aq=false aud=false repeat-sequence-header=true"
        ),
        DirectEncoderKind::Nvenc => format!(
            "videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format={{BGRx,BGRA,NV12}},width={width},height={height} ! {nvenc_elem} preset=low-latency-hq zerolatency=true rc-mode=cbr-ld-hq bitrate={bitrate_kbps} gop-size={gop_size} bframes=0 rc-lookahead=0 spatial-aq=true aq-strength=8 temporal-aq=false aud=false repeat-sequence-header=true"
        ),
        DirectEncoderKind::VaApi => format!(
            "videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format=NV12,width={width},height={height} ! {va_elem} rate-control=cbr bitrate={bitrate_kbps} key-int-max={gop_size} b-frames=0"
        ),
        DirectEncoderKind::VideoToolbox => {
            return Err(CaptureError::InvalidConfig(
                "videotoolbox is not a GStreamer Wayland direct encoder".into(),
            ));
        }
        DirectEncoderKind::X264 => match codec {
            DirectVideoCodec::H264 => format!(
                "videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format=I420,width={width},height={height} ! x264enc tune=zerolatency speed-preset=ultrafast bitrate={bitrate_kbps} key-int-max={gop_size} bframes=0 byte-stream=true"
            ),
            DirectVideoCodec::Hevc => format!(
                "videoconvert n-threads=4 ! videoscale n-threads=4 method=lanczos ! video/x-raw,format=I420,width={width},height={height} ! x265enc tune=zerolatency speed-preset=ultrafast bitrate={bitrate_kbps} key-int-max={gop_size}"
            ),
        },
    };

    Ok(format!("{src} ! {pre_enc_queue} ! {middle} ! {sink}"))
}

/// A single compressed audio packet captured alongside an encoded video stream (e.g. Opus).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAudioPacket {
    /// Audio sample rate in Hz (e.g. `48_000`).
    pub sample_rate_hz: u32,
    /// Audio channel count (e.g. `2` for stereo).
    pub channels: u8,
    /// Compressed audio payload bytes (raw Opus packet).
    pub payload: Vec<u8>,
}

/// Thread-safe callback that updates the active direct encoder's target bitrate (in kbps).
pub type BitrateTrigger = Arc<dyn Fn(u32) -> Result<(), CaptureError> + Send + Sync>;

/// Thread-safe callback that requests a live Seamless App viewport resize (`width`, `height`).
pub type ResizeTrigger = Arc<dyn Fn(u32, u32) -> Result<(), CaptureError> + Send + Sync>;

/// Synchronous pull-based seam for capture sources that directly output encoded H.264 Access Units.
pub trait EncodedFrameSource: Send {
    /// Returns static metadata describing this capture source.
    fn info(&self) -> &CaptureSourceInfo;

    /// Returns the active direct H.264/HEVC encoder kind used by this source.
    fn encoder_kind(&self) -> DirectEncoderKind;

    /// Returns the active encoded video codec produced by this source (defaults to H.264).
    fn codec(&self) -> DirectVideoCodec {
        DirectVideoCodec::H264
    }

    /// Returns the initially configured target bitrate in kilobits per second, when known.
    fn initial_bitrate_kbps(&self) -> Option<u32> {
        None
    }

    /// Captures, encodes, and returns the next H.264 Access Unit, or [`CaptureError::EndOfStream`]
    /// once the stream finishes or is stopped.
    fn next_encoded_frame(&mut self) -> Result<EncodedCaptureFrame, CaptureError>;

    /// Requests an immediate keyframe (IDR) from the active encoder.
    fn request_keyframe(&mut self) -> Result<(), CaptureError>;

    /// Changes the private app viewport without replacing the running application.
    fn request_resize(&mut self, _width: u32, _height: u32) -> Result<(), CaptureError> {
        Err(CaptureError::BackendUnavailable(
            "fixed capture size".into(),
        ))
    }

    /// Returns an optional thread-safe trigger that requests a keyframe even while another thread
    /// is blocked inside [`Self::next_encoded_frame`].
    fn keyframe_trigger(&self) -> Option<Arc<dyn Fn() -> Result<(), CaptureError> + Send + Sync>> {
        None
    }

    /// Returns an optional thread-safe trigger that updates the live encoder target bitrate (in
    /// kilobits per second) without restarting the capture pipeline.
    fn bitrate_trigger(&self) -> Option<BitrateTrigger> {
        None
    }

    /// Returns an optional thread-safe trigger that requests a live app window resize even while
    /// another thread is blocked inside [`Self::next_encoded_frame`].
    fn resize_trigger(&self) -> Option<ResizeTrigger> {
        None
    }

    /// Returns an optional thread-safe trigger that stops the underlying source and unblocks any
    /// concurrent [`Self::next_encoded_frame`] call.
    fn stop_trigger(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    /// Takes an optional bounded channel receiver yielding compressed audio packets (e.g. Opus)
    /// captured alongside this encoded video stream.
    fn take_audio_rx(&mut self) -> Option<std::sync::mpsc::Receiver<EncodedAudioPacket>> {
        None
    }

    /// Stops capture and encoding; subsequent calls to [`Self::next_encoded_frame`] return
    /// [`CaptureError::EndOfStream`].
    fn stop(&mut self);
}

/// Live Linux Wayland direct PipeWire-to-H.264 [`EncodedFrameSource`] implementation.
pub struct WaylandEncodedH264Source {
    info: CaptureSourceInfo,
    active_backend: String,
    encoder_kind: DirectEncoderKind,
    codec: DirectVideoCodec,
    current_bitrate_kbps: Arc<AtomicU32>,
    max_frames: Option<u64>,
    frames_emitted: u64,
    stopped: bool,
    start_instant: Instant,
    rotated_token: bool,
    stream_width: u32,
    stream_height: u32,
    child: Option<Child>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stdout: Option<BufReader<ChildStdout>>,
    stderr_thread: Option<JoinHandle<String>>,
}

impl fmt::Debug for WaylandEncodedH264Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaylandEncodedH264Source")
            .field("active_backend", &self.active_backend)
            .field("encoder_kind", &self.encoder_kind)
            .field("info", &self.info)
            .field("frames_emitted", &self.frames_emitted)
            .field("rotated_token", &self.rotated_token)
            .field("stopped", &self.stopped)
            .finish()
    }
}

impl WaylandEncodedH264Source {
    /// Connects to Wayland ScreenCast (preferring direct GNOME Mutter or falling back to
    /// `xdg-desktop-portal`) and starts a single-process GStreamer PipeWire-to-H.264 pipeline.
    ///
    /// # Errors
    ///
    /// - On non-Linux platforms, immediately returns [`CaptureError::UnsupportedPlatform`].
    /// - On Linux, returns [`CaptureError::InvalidConfig`], [`CaptureError::PermissionDenied`],
    ///   [`CaptureError::RestoreTokenRejected`], [`CaptureError::BackendUnavailable`] (including
    ///   when PyGObject GStreamer or H.264 encoder plugins are missing), or [`CaptureError::Io`].
    pub fn connect(config: WaylandEncodedConfig) -> Result<Self, CaptureError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(CaptureError::UnsupportedPlatform(
                "Wayland direct PipeWire-to-H.264 capture is only supported on Linux".into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::connect_linux(config)
        }
    }

    #[cfg(target_os = "linux")]
    fn connect_linux(config: WaylandEncodedConfig) -> Result<Self, CaptureError> {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        use std::sync::mpsc::{self, Receiver};

        use crate::frame::{CapturePixelFormat, CaptureSourceKind};
        use crate::token_store::{validate_profile, FileTokenStore, RestoreTokenStore};
        use crate::wayland_live::mutter_cursor_mode;

        validate_profile(&config.profile)?;
        if config.source_types.is_empty() {
            return Err(CaptureError::InvalidConfig(
                "Wayland encoded capture requires at least one PortalSourceType".into(),
            ));
        }
        if config.fps == 0 {
            return Err(CaptureError::InvalidConfig(
                "Wayland encoded capture fps must be greater than zero".into(),
            ));
        }
        let scale_percent = if config.scale_percent == 0 {
            100
        } else {
            config.scale_percent
        };
        if !(50..=100).contains(&scale_percent) {
            return Err(CaptureError::InvalidConfig(format!(
                "Wayland encoded scale_percent {scale_percent} must be between 50 and 100"
            )));
        }
        // Validate dimensions (0x0 = auto-native compositor resolution), bitrate, and GOP parameters up front.
        let (validate_w, validate_h) = if config.width == 0 && config.height == 0 {
            (1920, 1080)
        } else {
            (config.width, config.height)
        };
        let _ = build_direct_gst_pipeline_desc(
            1,
            None,
            validate_w,
            validate_h,
            config.bitrate_kbps,
            config.gop_size,
            DirectEncoderKind::Nvenc,
        )?;

        let mut token_store = FileTokenStore::new(&config.token_store_dir);
        let stored_token = token_store.load(&config.profile)?;

        if config.backend_preference == WaylandBackendPreference::XdgPortal
            && stored_token.is_none()
            && !config.allow_interactive
        {
            return Err(CaptureError::PermissionDenied(format!(
                "no persisted ScreenCast restore_token for profile `{}`; grant permission interactively once before unattended portal capture",
                config.profile
            )));
        }

        let types_mask = config
            .source_types
            .iter()
            .fold(0u32, |acc, ty| acc | ty.as_u32());
        let timeout_secs: u16 = if config.start_timeout_secs == 0 {
            if config.allow_interactive {
                60
            } else {
                5
            }
        } else {
            config.start_timeout_secs
        };

        let mut cmd = Command::new("python3");
        cmd.args([
            "-u",
            "-c",
            WAYLAND_ENCODED_BRIDGE_SCRIPT,
            config.backend_preference.as_str(),
            config.encoder_preference.as_str(),
            &types_mask.to_string(),
            &config.cursor_mode.as_u32().to_string(),
            &mutter_cursor_mode(config.cursor_mode).to_string(),
            "2", // PersistMode::UntilRevoked
            &config.width.to_string(),
            &config.height.to_string(),
            &config.fps.to_string(),
            &config.bitrate_kbps.to_string(),
            &config.gop_size.to_string(),
        ])
        .env(
            "QUICKMOTE_ALLOW_INTERACTIVE",
            if config.allow_interactive { "1" } else { "0" },
        )
        .env("QUICKMOTE_START_TIMEOUT_SECS", timeout_secs.to_string())
        .env("QUICKMOTE_SCALE_PERCENT", scale_percent.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        if let Some(connector) = config.connector.as_deref() {
            cmd.env("QUICKMOTE_CONNECTOR", connector);
        }

        let mut child = cmd.spawn().map_err(|err| {
            CaptureError::BackendUnavailable(format!(
                "failed to spawn Wayland direct H.264 bridge (requires python3 + PyGObject Gio/Gst): {err}"
            ))
        })?;

        let mut stdin = child.stdin.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stdin pipe from Wayland encoded bridge".into())
        })?;
        if let Some(token) = stored_token.as_deref() {
            writeln!(stdin, "{token}").map_err(|err| {
                CaptureError::Io(format!(
                    "failed writing restore_token to Wayland encoded bridge: {err}"
                ))
            })?;
        } else {
            writeln!(stdin).map_err(|err| {
                CaptureError::Io(format!(
                    "failed initializing Wayland encoded bridge stdin: {err}"
                ))
            })?;
        }
        stdin.flush().map_err(|err| {
            CaptureError::Io(format!(
                "failed flushing Wayland encoded bridge stdin: {err}"
            ))
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stdout pipe from Wayland encoded bridge".into())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stderr pipe from Wayland encoded bridge".into())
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
                            && (trimmed.starts_with("READY ") || trimmed.starts_with("ERROR "))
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

        let wait_limit = Duration::from_secs(u64::from(timeout_secs).saturating_add(15));
        let control_line = match ready_rx.recv_timeout(wait_limit) {
            Ok(line) => line,
            Err(_) => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(CaptureError::BackendUnavailable(format!(
                    "timed out waiting for Wayland encoded bridge handshake after {}s",
                    wait_limit.as_secs()
                )));
            }
        };

        let ready = match parse_encoded_bridge_control_line(&control_line) {
            Ok(ready) => ready,
            Err(err) => {
                if matches!(err, CaptureError::RestoreTokenRejected(_)) {
                    let _ = token_store.clear(&config.profile);
                }
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(err);
            }
        };

        let mut rotated_token = false;
        if let Some(new_token) = ready.restore_token.as_deref() {
            let changed = stored_token.as_deref() != Some(new_token);
            if changed {
                token_store.save(&config.profile, new_token)?;
                rotated_token = stored_token.is_some();
            }
        }

        let is_virtual_only =
            config.source_types.len() == 1 && config.source_types[0] == PortalSourceType::Virtual;
        let kind = if is_virtual_only {
            CaptureSourceKind::HeadlessVirtual
        } else {
            CaptureSourceKind::WaylandPortalPipeWire
        };

        let resolved_width = if config.width == 0 {
            if ready.stream_width >= 2 {
                ready.stream_width & !1
            } else {
                1920
            }
        } else {
            config.width
        };
        let resolved_height = if config.height == 0 {
            if ready.stream_height >= 2 {
                ready.stream_height & !1
            } else {
                1080
            }
        } else {
            config.height
        };
        let info = CaptureSourceInfo {
            kind,
            width: resolved_width,
            height: resolved_height,
            fps: config.fps,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: format!(
                "{}:pipewire-node-{}:{} ({}x{})",
                ready.backend,
                ready.pipewire_node_id,
                ready.encoder.as_str(),
                ready.stream_width,
                ready.stream_height
            ),
            used_restore_token: ready.used_restore_token,
            display_picker_shown: ready.display_picker_shown,
        };

        Ok(Self {
            info,
            active_backend: ready.backend,
            encoder_kind: ready.encoder,
            codec: ready.codec,
            current_bitrate_kbps: Arc::new(AtomicU32::new(config.bitrate_kbps)),
            max_frames: config.max_frames,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            rotated_token,
            stream_width: ready.stream_width,
            stream_height: ready.stream_height,
            child: Some(child),
            stdin: Arc::new(Mutex::new(Some(stdin))),
            stdout: Some(BufReader::new(stdout)),
            stderr_thread: Some(stderr_thread),
        })
    }

    /// Returns the active Wayland D-Bus backend (`"mutter-screencast"` or `"xdg-desktop-portal"`).
    #[must_use]
    pub fn active_backend(&self) -> &str {
        &self.active_backend
    }

    /// Returns whether the portal issued a rotated `restore_token` that replaced the stored token.
    #[must_use]
    pub const fn rotated_token(&self) -> bool {
        self.rotated_token
    }

    /// Returns the native stream resolution reported by the compositor or portal prior to scaling.
    #[must_use]
    pub const fn native_stream_dimensions(&self) -> (u32, u32) {
        (self.stream_width, self.stream_height)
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
        drop(self.stdout.take());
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
    }
}

impl EncodedFrameSource for WaylandEncodedH264Source {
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

        let Some(stdout) = self.stdout.as_mut() else {
            self.stopped = true;
            return Err(CaptureError::EndOfStream);
        };

        let sequence = self.frames_emitted;
        let start_instant = self.start_instant;
        match read_next_qmeh_frame_with_clock(stdout, sequence, || {
            u64::try_from(start_instant.elapsed().as_micros()).unwrap_or(u64::MAX)
        }) {
            Ok(frame) => {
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
                drop(self.stdout.take());
                let exit_code = self
                    .child
                    .take()
                    .and_then(|mut child| child.wait().ok())
                    .and_then(|status| status.code());
                let detail = self
                    .stderr_thread
                    .take()
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                Err(classify_unexpected_bridge_eof(exit_code, &detail))
            }
            Err(err) => {
                self.stopped = true;
                drop(
                    self.stdin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                );
                drop(self.stdout.take());
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let detail = self
                    .stderr_thread
                    .take()
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let extra = detail
                    .lines()
                    .filter(|line| !line.starts_with("READY "))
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
        let mut guard = self
            .stdin
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stdin) = guard.as_mut() else {
            return Err(CaptureError::Io(
                "Wayland encoded bridge control channel is closed".into(),
            ));
        };
        stdin.write_all(b"KEYFRAME\n").map_err(|err| {
            CaptureError::Io(format!(
                "failed sending KEYFRAME command to Wayland encoded bridge: {err}"
            ))
        })?;
        stdin.flush().map_err(|err| {
            CaptureError::Io(format!(
                "failed flushing KEYFRAME command to Wayland encoded bridge: {err}"
            ))
        })
    }

    fn keyframe_trigger(&self) -> Option<Arc<dyn Fn() -> Result<(), CaptureError> + Send + Sync>> {
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move || {
            let mut guard = stdin_shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(stdin) = guard.as_mut() else {
                return Err(CaptureError::EndOfStream);
            };
            stdin.write_all(b"KEYFRAME\n").map_err(|err| {
                CaptureError::Io(format!(
                    "failed sending KEYFRAME command to Wayland encoded bridge: {err}"
                ))
            })?;
            stdin.flush().map_err(|err| {
                CaptureError::Io(format!(
                    "failed flushing KEYFRAME command to Wayland encoded bridge: {err}"
                ))
            })
        }))
    }

    fn bitrate_trigger(&self) -> Option<BitrateTrigger> {
        let stdin_shared = Arc::clone(&self.stdin);
        let current_bitrate = Arc::clone(&self.current_bitrate_kbps);
        Some(Arc::new(move |bitrate_kbps: u32| {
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
                    "failed sending BITRATE command to Wayland encoded bridge: {err}"
                ))
            })?;
            stdin.flush().map_err(|err| {
                CaptureError::Io(format!(
                    "failed flushing BITRATE command to Wayland encoded bridge: {err}"
                ))
            })?;
            current_bitrate.store(bitrate_kbps, Ordering::Relaxed);
            Ok(())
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

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.shutdown_child();
        }
    }
}

impl Drop for WaylandEncodedH264Source {
    fn drop(&mut self) {
        self.shutdown_child();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_encoder_kind_videotoolbox_metadata_and_bridge_name_eof_errors() {
        assert_eq!(DirectEncoderKind::VideoToolbox.as_str(), "videotoolbox");
        assert!(DirectEncoderKind::VideoToolbox.is_hardware());
        assert_eq!(
            DirectEncoderKind::from_wire_str("videotoolbox"),
            Some(DirectEncoderKind::VideoToolbox)
        );
        assert!(matches!(
            build_direct_gst_pipeline_desc_for_codec(
                1,
                None,
                1920,
                1080,
                8_000,
                60,
                DirectEncoderKind::VideoToolbox,
                DirectVideoCodec::H264,
            ),
            Err(CaptureError::InvalidConfig(_))
        ));

        let mac_err = classify_unexpected_bridge_eof_with_name(
            "macOS encoded bridge",
            Some(1),
            "READY_ENCODED width=1920\nERROR code=backend_unavailable msg=vt failed\n",
        );
        let msg = mac_err.to_string();
        assert!(
            msg.contains("macOS encoded bridge exited unexpectedly"),
            "expected macOS bridge name in error: {msg}"
        );
        assert!(!msg.contains("READY_ENCODED"));
        assert!(msg.contains("vt failed"));
    }
}
