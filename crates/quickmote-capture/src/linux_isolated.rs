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
//! over `stdout` and accepting live `KEYFRAME` / `BITRATE <kbps>` / `STOP` control commands on
//! `stdin`.

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::frame::{CaptureError, CaptureSourceInfo};
use crate::wayland_encoded::{
    classify_unexpected_bridge_eof_with_name, read_next_qmeh_frame, BitrateTrigger,
    DirectEncoderKind, DirectEncoderPreference, DirectVideoCodec, EncodedCaptureFrame,
    EncodedFrameSource,
};

/// Minimum permitted isolated kiosk width and height in pixels.
pub const MIN_ISOLATED_KIOSK_DIMENSION: u32 = 64;

/// Default startup timeout in seconds when waiting for the `READY_ENCODED` handshake.
pub const DEFAULT_ISOLATED_START_TIMEOUT_SECS: u64 = 15;

#[cfg(target_os = "linux")]
const X11_DISPLAY_MIN: u32 = 90;
#[cfg(target_os = "linux")]
const X11_DISPLAY_MAX: u32 = 199;
#[cfg(target_os = "linux")]
const XVFB_STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(target_os = "linux")]
const WESTON_STARTUP_TIMEOUT: Duration = Duration::from_secs(4);
#[cfg(target_os = "linux")]
const STDOUT_READER_CAPACITY_BYTES: usize = 256 * 1024;

#[cfg(target_os = "linux")]
static DISPLAY_SEARCH_SEQ: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "linux")]
static SESSION_SOCKET_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Embedded Python `gi` (`Gst`) bridge script capturing an isolated X11 display via `ximagesrc`,
/// encoding via NVENC / VA-API / x264, emitting a `READY_ENCODED` control line on `stderr`, and
/// streaming binary `QMEH`-framed Access Units on `stdout`.
pub const X11_ENCODED_BRIDGE_SCRIPT: &str = r#"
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
    raw_fmt = "I420" if kind == "x264" else "NV12"
    raw_caps.set_property(
        "caps",
        Gst.Caps.from_string(
            f"video/x-raw,format={raw_fmt},width={width},height={height}"
        ),
    )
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

    def stdin_control_loop():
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
    pull_timeout_ns = 100 * Gst.MSECOND
    gst_bus = pipeline.get_bus()
    exit_code = 0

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
                out.write(header)
                out.write(payload)
                out.flush()
            except (BrokenPipeError, OSError):
                break
    finally:
        with pipeline_lock:
            active_refs["enc"] = None
            active_refs["appsink"] = None
        try:
            pipeline.set_state(Gst.State.NULL)
        except Exception:
            pass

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

/// Live isolated Linux single-app kiosk session backed by `Xvfb` and `weston --shell=kiosk`.
///
/// Dropping this handle cleanly terminates any spawned applications, `weston`, and `Xvfb` (reaping
/// every child process so zero zombies remain) and removes the Wayland socket and lock files.
pub struct IsolatedKioskSession {
    x11_display: String,
    wayland_socket: String,
    xdg_runtime_dir: PathBuf,
    width: u32,
    height: u32,
    #[cfg(target_os = "linux")]
    owns_xdg_runtime_dir: bool,
    #[cfg(target_os = "linux")]
    xvfb: Option<Child>,
    #[cfg(target_os = "linux")]
    weston: Option<Child>,
    #[cfg(target_os = "linux")]
    spawned_apps: Vec<Child>,
}

impl fmt::Debug for IsolatedKioskSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsolatedKioskSession")
            .field("x11_display", &self.x11_display)
            .field("wayland_socket", &self.wayland_socket)
            .field("xdg_runtime_dir", &self.xdg_runtime_dir)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl IsolatedKioskSession {
    /// Returns `true` on Linux when `Xvfb`, `weston`, and `python3` are all found on `PATH`.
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
    ///   [`CaptureError::BackendUnavailable`] if `Xvfb` or `weston` cannot start or no display
    ///   slot in `:90..=:199` is free, or [`CaptureError::Io`] on filesystem setup failures.
    pub fn start(width: u32, height: u32) -> Result<Self, CaptureError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (width, height);
            Err(CaptureError::UnsupportedPlatform(
                "Linux isolated single-app kiosk capture is only supported on Linux".into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::start_linux(width, height)
        }
    }

    #[cfg(target_os = "linux")]
    fn start_linux(width: u32, height: u32) -> Result<Self, CaptureError> {
        use std::fs::{self, DirBuilder};
        use std::os::unix::fs::DirBuilderExt;
        use std::process::{Command, Stdio};

        validate_kiosk_dimensions(width, height)?;

        let display_num = pick_unused_x11_display()?;
        let x11_display = format!(":{display_num}");
        let x11_socket_path = PathBuf::from(format!("/tmp/.X11-unix/X{display_num}"));

        let screen_spec = format!("{width}x{height}x24");
        let mut xvfb = Command::new("Xvfb")
            .args([
                &x11_display,
                "-screen",
                "0",
                &screen_spec,
                "-nolisten",
                "tcp",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                CaptureError::BackendUnavailable(format!("failed to spawn Xvfb: {err}"))
            })?;

        let xvfb_deadline = Instant::now() + XVFB_STARTUP_TIMEOUT;
        loop {
            if x11_socket_path.exists() {
                break;
            }
            match xvfb.try_wait() {
                Ok(Some(status)) => {
                    return Err(CaptureError::BackendUnavailable(format!(
                        "Xvfb {x11_display} exited prematurely ({status})"
                    )));
                }
                Ok(None) => {}
                Err(err) => {
                    terminate_and_reap(&mut xvfb, Duration::from_millis(200));
                    return Err(CaptureError::Io(format!(
                        "failed polling Xvfb {x11_display} status: {err}"
                    )));
                }
            }
            if Instant::now() >= xvfb_deadline {
                terminate_and_reap(&mut xvfb, Duration::from_millis(300));
                return Err(CaptureError::BackendUnavailable(format!(
                    "timed out waiting {}s for Xvfb socket {}",
                    XVFB_STARTUP_TIMEOUT.as_secs(),
                    x11_socket_path.display()
                )));
            }
            thread::sleep(Duration::from_millis(25));
        }

        let seq = SESSION_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let wayland_socket = format!("qm-app-{pid}-{seq}");

        let (xdg_runtime_dir, owns_xdg_runtime_dir) =
            match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
                Some(dir) if !dir.as_os_str().is_empty() && dir.is_dir() => (dir, false),
                _ => {
                    let temp_dir = PathBuf::from(format!("/tmp/qm-xdg-{pid}-{seq}"));
                    if temp_dir.exists() {
                        let _ = fs::remove_dir_all(&temp_dir);
                    }
                    if let Err(err) = DirBuilder::new().mode(0o700).create(&temp_dir) {
                        terminate_and_reap(&mut xvfb, Duration::from_millis(300));
                        return Err(CaptureError::Io(format!(
                            "failed to create isolated XDG_RUNTIME_DIR {}: {err}",
                            temp_dir.display()
                        )));
                    }
                    (temp_dir, true)
                }
            };

        let mut session = Self {
            x11_display: x11_display.clone(),
            wayland_socket: wayland_socket.clone(),
            xdg_runtime_dir: xdg_runtime_dir.clone(),
            width,
            height,
            owns_xdg_runtime_dir,
            xvfb: Some(xvfb),
            weston: None,
            spawned_apps: Vec::new(),
        };

        let mut weston = Command::new("weston")
            .args([
                "--no-config",
                "--backend=x11",
                "--shell=kiosk",
                "--xwayland",
                &format!("--socket={wayland_socket}"),
                &format!("--width={width}"),
                &format!("--height={height}"),
            ])
            .env("DISPLAY", &x11_display)
            .env("XDG_RUNTIME_DIR", &xdg_runtime_dir)
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                CaptureError::BackendUnavailable(format!("failed to spawn weston kiosk: {err}"))
            })?;

        let wayland_socket_path = xdg_runtime_dir.join(&wayland_socket);
        let weston_deadline = Instant::now() + WESTON_STARTUP_TIMEOUT;
        loop {
            if wayland_socket_path.exists() {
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

        session.weston = Some(weston);
        Ok(session)
    }

    /// Returns the isolated X11 display name (e.g., `":90"`).
    #[must_use]
    pub fn x11_display(&self) -> &str {
        &self.x11_display
    }

    /// Returns the isolated Weston Wayland socket name (e.g., `"qm-app-1234-1"`).
    #[must_use]
    pub fn wayland_socket(&self) -> &str {
        &self.wayland_socket
    }

    /// Returns the `XDG_RUNTIME_DIR` containing [`Self::wayland_socket`].
    #[must_use]
    pub fn xdg_runtime_dir(&self) -> &Path {
        &self.xdg_runtime_dir
    }

    /// Returns the isolated display width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the isolated display height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Builds the isolated launch command, argument vector, and environment variable overrides for
    /// running `program` inside the nested Weston kiosk session.
    ///
    /// - Always injects Wayland-first environment variables (`WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`,
    ///   `GDK_BACKEND=wayland,x11`, `QT_QPA_PLATFORM=wayland;xcb`, `MOZ_ENABLE_WAYLAND=1`,
    ///   `ELECTRON_OZONE_PLATFORM_HINT=wayland`, `NIXOS_OZONE_WL=1`).
    /// - For Flatpak invocations (`flatpak run ...` or `.../flatpak run ...`), injects
    ///   `--socket=wayland` and `--env=...` Wayland overrides directly after `"run"` when not
    ///   already present.
    /// - For Electron/Chromium applications (`claude`, `code`, `chromium`, `chrome`, `brave`,
    ///   `slack`, `discord`, `obsidian`, `electron`), appends `--ozone-platform=wayland` if no
    ///   `--ozone-platform` flag is already present.
    #[must_use]
    pub fn build_isolated_app_command(
        program: &str,
        args: &[String],
        wayland_socket: &str,
        xdg_runtime_dir: &Path,
    ) -> (String, Vec<String>, Vec<(String, String)>) {
        let env = vec![
            ("WAYLAND_DISPLAY".to_string(), wayland_socket.to_string()),
            (
                "XDG_RUNTIME_DIR".to_string(),
                xdg_runtime_dir.to_string_lossy().into_owned(),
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

        let is_flatpak = program == "flatpak" || program.ends_with("/flatpak");
        let mut out_args = if is_flatpak && args.first().map(String::as_str) == Some("run") {
            let mut injected = Vec::with_capacity(args.len() + 5);
            injected.push(args[0].clone());

            let flatpak_overrides: [(&str, String); 5] = [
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

            for (prefix, flag) in flatpak_overrides {
                let already_set = args[1..].iter().any(|existing| {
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

            injected.extend_from_slice(&args[1..]);
            injected
        } else {
            args.to_vec()
        };

        if looks_like_electron_or_chromium(program, args) {
            let has_ozone = out_args.iter().any(|arg| {
                arg == "--ozone-platform=wayland" || arg.starts_with("--ozone-platform=")
            });
            if !has_ozone {
                out_args.push("--ozone-platform=wayland".to_string());
            }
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

            // Reap any previously spawned child processes that already exited.
            self.spawned_apps
                .retain_mut(|child| matches!(child.try_wait(), Ok(None)));

            let (cmd_program, cmd_args, cmd_env) = Self::build_isolated_app_command(
                program,
                args,
                &self.wayland_socket,
                &self.xdg_runtime_dir,
            );

            let mut cmd = Command::new(&cmd_program);
            cmd.args(&cmd_args)
                .env_remove("DISPLAY")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            for (key, value) in cmd_env {
                cmd.env(key, value);
            }

            let child = cmd.spawn().map_err(|err| {
                CaptureError::Io(format!(
                    "failed to spawn isolated kiosk app `{cmd_program}`: {err}"
                ))
            })?;
            self.spawned_apps.push(child);
            Ok(())
        }
    }
}

impl Drop for IsolatedKioskSession {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            for mut app in self.spawned_apps.drain(..).rev() {
                terminate_and_reap(&mut app, Duration::from_millis(300));
            }
            if let Some(mut weston) = self.weston.take() {
                terminate_and_reap(&mut weston, Duration::from_millis(500));
            }
            if let Some(mut xvfb) = self.xvfb.take() {
                terminate_and_reap(&mut xvfb, Duration::from_millis(500));
            }

            let socket_path = self.xdg_runtime_dir.join(&self.wayland_socket);
            let lock_path = self
                .xdg_runtime_dir
                .join(format!("{}.lock", self.wayland_socket));
            let _ = std::fs::remove_file(socket_path);
            let _ = std::fs::remove_file(lock_path);

            if self.owns_xdg_runtime_dir {
                let _ = std::fs::remove_dir_all(&self.xdg_runtime_dir);
            }
        }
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

    args.iter()
        .filter(|arg| !arg.starts_with('-'))
        .any(|arg| matches_name(arg))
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
fn pick_unused_x11_display() -> Result<u32, CaptureError> {
    let span = X11_DISPLAY_MAX - X11_DISPLAY_MIN + 1;
    let start_offset = DISPLAY_SEARCH_SEQ.fetch_add(1, Ordering::Relaxed) % span;
    for i in 0..span {
        let num = X11_DISPLAY_MIN + ((start_offset + i) % span);
        let sock = format!("/tmp/.X11-unix/X{num}");
        let lock = format!("/tmp/.X{num}-lock");
        if !Path::new(&sock).exists() && !Path::new(&lock).exists() {
            return Ok(num);
        }
    }
    Err(CaptureError::BackendUnavailable(format!(
        "no unused X11 display slot available in :{X11_DISPLAY_MIN}..=:{X11_DISPLAY_MAX}"
    )))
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
        use std::sync::mpsc::{self, Receiver};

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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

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

        Ok(Self {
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
        })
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
        match read_next_qmeh_frame(reader, sequence, u64::MAX) {
            Ok(mut frame) => {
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
