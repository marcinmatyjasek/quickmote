#!/usr/bin/env python3
"""Unit tests for Step 4.1 Linux viewer decode pipeline optimizations.

Covers:
1. Post-warmup timeout bounds and non-stalling async ``new-sample`` delivery in
   ``GstHardwareDecoder`` while preserving first-frame warmup hardware-to-software
   fallback, latest-frame draining, codec-switch reset, and deadlock-free shutdown.
2. Single-copy ``GLib.Bytes`` construction inside ``_sample_to_frame`` while the
   GStreamer buffer is mapped, and zero-copy reuse via ``resolve_frame_glib_bytes``
   with backwards-compatible fallback for raw ``QM2F`` and test frames.
"""

from __future__ import annotations

from collections import deque
from pathlib import Path
import sys
import threading
from typing import Any, Callable, Optional
import unittest

_VIEWER_DIR = str(Path(__file__).resolve().parent)
if _VIEWER_DIR not in sys.path:
    sys.path.insert(0, _VIEWER_DIR)

import quickmote_linux_viewer as viewer  # noqa: E402
import viewer_core  # noqa: E402


class _FakeGBytes:
    def __init__(self, payload: bytes) -> None:
        self._payload = payload

    def get_data(self) -> bytes:
        return self._payload


class _FakeGLib:
    """Tracks every ``GLib.Bytes.new`` allocation and input type for copy assertions."""

    def __init__(
        self,
        reject_memoryview: bool = False,
        on_new: Optional[Callable[[Any], None]] = None,
    ) -> None:
        self.calls: list[tuple[type, int]] = []
        self._reject_memoryview = reject_memoryview
        self._on_new = on_new
        outer = self

        class _Bytes:
            @staticmethod
            def new(data: Any) -> _FakeGBytes:
                if outer._on_new is not None:
                    outer._on_new(data)
                if outer._reject_memoryview and isinstance(data, memoryview):
                    raise TypeError("memoryview not supported")
                raw = bytes(data)
                outer.calls.append((type(data), len(raw)))
                return _FakeGBytes(raw)

        self.Bytes = _Bytes


class _FakeGstStructure:
    def __init__(self, width: int, height: int, colorimetry: Optional[str] = "bt709") -> None:
        self._width = width
        self._height = height
        self._colorimetry = colorimetry

    def get_int(self, name: str) -> tuple[bool, int]:
        if name == "width":
            return (True, self._width)
        if name == "height":
            return (True, self._height)
        return (False, 0)

    def get_string(self, name: str) -> Optional[str]:
        if name == "colorimetry":
            return self._colorimetry
        return None


class _FakeGstCaps:
    def __init__(self, width: int, height: int, colorimetry: Optional[str] = "bt709") -> None:
        self._s = _FakeGstStructure(width, height, colorimetry)

    def get_structure(self, _idx: int) -> _FakeGstStructure:
        return self._s


class _FakeMapInfo:
    def __init__(self, data: Any) -> None:
        self.data = data


class _TrackedGstBuffer:
    """Fake ``GstBuffer`` exposing a ``memoryview`` while mapped and tracking map state."""

    def __init__(self, data: bytes, expose_memoryview: bool = True, fail_map: bool = False) -> None:
        self._backing = bytearray(data)
        self._expose_memoryview = expose_memoryview
        self._fail_map = fail_map
        self.is_mapped = False
        self.map_count = 0
        self.unmap_count = 0
        self._active_mv: Optional[memoryview] = None

    def map(self, _flags: int) -> tuple[bool, _FakeMapInfo]:
        if self._fail_map:
            return (False, _FakeMapInfo(b""))
        self.is_mapped = True
        self.map_count += 1
        if self._expose_memoryview:
            self._active_mv = memoryview(self._backing)
            return (True, _FakeMapInfo(self._active_mv))
        return (True, _FakeMapInfo(bytes(self._backing)))

    def unmap(self, _info: _FakeMapInfo) -> None:
        self.unmap_count += 1
        self.is_mapped = False
        if self._active_mv is not None:
            self._active_mv.release()
            self._active_mv = None


class _FakeGstSample:
    def __init__(
        self,
        width: int,
        height: int,
        data: bytes,
        colorimetry: Optional[str] = "bt709",
        expose_memoryview: bool = True,
        fail_map: bool = False,
    ) -> None:
        self._caps = _FakeGstCaps(width, height, colorimetry)
        self.buffer = _TrackedGstBuffer(
            data, expose_memoryview=expose_memoryview, fail_map=fail_map
        )

    def get_caps(self) -> _FakeGstCaps:
        return self._caps

    def get_buffer(self) -> _TrackedGstBuffer:
        return self.buffer


class _FakeGstBus:
    def __init__(self, on_pop: Optional[Callable[[int], Any]] = None) -> None:
        self._on_pop = on_pop

    def pop_filtered(self, mask: int) -> Any:
        if self._on_pop is None:
            return None
        return self._on_pop(mask)


def _make_fake_gst(
    available_elements: set[str],
    on_push: Optional[Callable[[str, bytes, Any], Any]] = None,
    on_pull: Optional[Callable[[str, int], Any]] = None,
    on_bus_pop: Optional[Callable[[str, int], Any]] = None,
) -> Any:
    """Builds a controllable fake GStreamer module supporting ``appsink`` signals."""
    created_sinks: list[Any] = []
    state_log: list[tuple[str, str]] = []

    class _FakeElement:
        def __init__(self, factory_name: str, name: str) -> None:
            self.factory_name = factory_name
            self.name = name
            self.props: dict[str, Any] = {}
            self.pipeline_decoder: str = ""
            self.pipeline: Any = None
            self.signal_handlers: dict[int, tuple[str, Callable[..., Any]]] = {}
            self._next_handler_id = 1
            self.disconnected_ids: list[int] = []
            self.sample_queue: deque[Any] = deque()
            self.pull_timeouts: list[int] = []

        def set_property(self, key: str, value: Any) -> None:
            self.props[key] = value

        def find_property(self, _key: str) -> object:
            return object()

        def link(self, _other: object) -> bool:
            return True

        def connect(self, signal: str, callback: Callable[..., Any]) -> int:
            hid = self._next_handler_id
            self._next_handler_id += 1
            self.signal_handlers[hid] = (signal, callback)
            return hid

        def disconnect(self, handler_id: int) -> None:
            self.disconnected_ids.append(handler_id)
            self.signal_handlers.pop(handler_id, None)

        def fire_new_sample(self) -> list[Any]:
            results: list[Any] = []
            if not self.props.get("emit-signals", False):
                return results
            for signal, cb in list(self.signal_handlers.values()):
                if signal == "new-sample":
                    results.append(cb(self))
            return results

        def emit(self, signal: str, arg: Any) -> Any:
            if signal == "push-buffer":
                if on_push is not None:
                    return on_push(self.pipeline_decoder, arg, self.pipeline)
                return _FakeGst.FlowReturn.OK
            if signal == "try-pull-sample":
                self.pull_timeouts.append(int(arg))
                if on_pull is not None:
                    return on_pull(self.pipeline_decoder, int(arg))
                if self.sample_queue:
                    return self.sample_queue.popleft()
                return None
            return None

    class _FakePipeline:
        def __init__(self, name: str) -> None:
            self.name = name
            self.elements: list[_FakeElement] = []
            self.decoder_name = ""
            self.appsink: Optional[_FakeElement] = None

        def add(self, el: _FakeElement) -> None:
            el.pipeline = self
            self.elements.append(el)
            if el.name == "decoder":
                self.decoder_name = el.factory_name
            if el.name == "sink":
                self.appsink = el
                created_sinks.append(el)
            for elem in self.elements:
                elem.pipeline_decoder = self.decoder_name

        def set_state(self, state: str) -> str:
            state_log.append((self.decoder_name, state))
            return _FakeGst.StateChangeReturn.SUCCESS

        def get_bus(self) -> _FakeGstBus:
            def _pop(mask: int) -> Any:
                if on_bus_pop is not None:
                    return on_bus_pop(self.decoder_name, mask)
                return None

            return _FakeGstBus(_pop)

    class _FakeGst:
        sinks = created_sinks
        state_history = state_log

        class Format:
            TIME = 3

        class State:
            NULL = "NULL"
            PLAYING = "PLAYING"

        class StateChangeReturn:
            FAILURE = "FAILURE"
            SUCCESS = "SUCCESS"

        class FlowReturn:
            OK = "OK"
            ERROR = "ERROR"

        class MessageType:
            ERROR = 1
            EOS = 2

        class MapFlags:
            READ = 1

        class Pipeline:
            @staticmethod
            def new(name: str) -> _FakePipeline:
                return _FakePipeline(name)

        class ElementFactory:
            @staticmethod
            def find(name: str) -> Optional[str]:
                return name if name in available_elements else None

            @staticmethod
            def make(factory_name: str, name: str) -> Optional[_FakeElement]:
                if factory_name not in available_elements:
                    return None
                return _FakeElement(factory_name, name)

        class Caps:
            @staticmethod
            def from_string(text: str) -> str:
                return text

        class Buffer:
            @staticmethod
            def new_wrapped(payload: bytes) -> bytes:
                return payload

        @staticmethod
        def init(_argv: Any) -> None:
            return None

    return _FakeGst


def _make_encoded(
    seq: int,
    *,
    is_keyframe: bool = False,
    is_hevc: bool = False,
    width: int = 4,
    height: int = 4,
    payload: bytes = b"\x00\x00\x00\x01\x65",
) -> viewer_core.EncodedVideoFrame:
    return viewer_core.EncodedVideoFrame(
        sequence=seq,
        width=width,
        height=height,
        is_keyframe=is_keyframe,
        is_hevc=is_hevc,
        capture_us=100,
        encode_us=200,
        payload=payload,
    )


class TestGstHardwareDecoderTimeoutsAndAsyncDelivery(unittest.TestCase):
    """Tests post-warmup timeouts, non-stalling async delivery, fallback, and shutdown."""

    def test_sync_mode_uses_warmup_timeout_then_short_post_warmup_timeouts(self) -> None:
        w, h = 4, 4
        nv12_bytes = bytes([16] * (w * h) + [128] * (w * (h // 2)))
        pull_calls: list[tuple[str, int]] = []
        drop_next = {"value": False}

        def on_pull(dec: str, timeout_ns: int) -> Any:
            pull_calls.append((dec, timeout_ns))
            if timeout_ns == 0:
                return None
            # Simulate HW decoder timing out on warmup so fallback to SW decoder is verified.
            if dec == "nvh264dec":
                return None
            if drop_next["value"]:
                return None
            return _FakeGstSample(w, h, nv12_bytes)

        fake_gst = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "nvh264dec", "avdec_h264", "videoconvert"},
            on_pull=on_pull,
        )
        decoder = viewer.GstHardwareDecoder(output_format="NV12", gst_module=fake_gst)

        # Frame 1 (warmup keyframe): 500 ms on HW (times out) -> fallback -> 500 ms on SW (succeeds).
        f1 = decoder.decode(_make_encoded(1, is_keyframe=True))
        self.assertIsInstance(f1, viewer_core.DecodedNv12Frame)
        assert decoder.active_spec is not None
        self.assertEqual(decoder.active_spec.decoder, "avdec_h264")
        self.assertEqual(
            pull_calls,
            [
                ("nvh264dec", viewer._WARMUP_PULL_TIMEOUT_NS),
                ("avdec_h264", viewer._WARMUP_PULL_TIMEOUT_NS),
                ("avdec_h264", 0),
            ],
        )

        # Frame 2 (post-warmup delta, dropped/rejected -> returns None with short 12 ms timeout).
        pull_calls.clear()
        drop_next["value"] = True
        self.assertIsNone(decoder.decode(_make_encoded(2, is_keyframe=False)))
        self.assertEqual(pull_calls, [("avdec_h264", viewer._POST_WARMUP_DELTA_PULL_TIMEOUT_NS)])
        self.assertLess(viewer._POST_WARMUP_DELTA_PULL_TIMEOUT_NS, 20_000_000)
        self.assertFalse(decoder.awaiting_keyframe)

        # Frame 3 (post-warmup subsequent keyframe, dropped -> uses 50 ms, NOT 500 ms!).
        pull_calls.clear()
        self.assertIsNone(decoder.decode(_make_encoded(3, is_keyframe=True)))
        self.assertEqual(pull_calls, [("avdec_h264", viewer._POST_WARMUP_KEYFRAME_PULL_TIMEOUT_NS)])
        self.assertLess(viewer._POST_WARMUP_KEYFRAME_PULL_TIMEOUT_NS, viewer._WARMUP_PULL_TIMEOUT_NS)
        self.assertFalse(decoder.awaiting_keyframe)

        # Frame 4 (post-warmup delta recovers on the same active pipeline without reset).
        pull_calls.clear()
        drop_next["value"] = False
        f4 = decoder.decode(_make_encoded(4, is_keyframe=False))
        self.assertIsInstance(f4, viewer_core.DecodedNv12Frame)
        self.assertEqual(
            pull_calls,
            [
                ("avdec_h264", viewer._POST_WARMUP_DELTA_PULL_TIMEOUT_NS),
                ("avdec_h264", 0),
            ],
        )
        decoder.close()

    def test_async_new_sample_mode_warms_up_synchronously_then_never_stalls_on_drops(self) -> None:
        w, h = 4, 4
        nv12_1 = bytes([20] * (w * h) + [128] * (w * (h // 2)))
        nv12_stale = bytes([40] * (w * h) + [128] * (w * (h // 2)))
        nv12_latest = bytes([200] * (w * h) + [128] * (w * (h // 2)))
        nv12_hevc = bytes([235] * (w * h) + [128] * (w * (h // 2)))

        delivered: list[viewer_core.RenderableFrame] = []
        fake_glib = _FakeGLib()
        hw_failed_once = {"done": False}

        def on_push(dec: str, payload: bytes, pipeline: Any) -> Any:
            sink = pipeline.appsink
            if dec == "nvh264dec" and not hw_failed_once["done"]:
                # Simulate HW decoder timeout on first keyframe so fallback triggers.
                hw_failed_once["done"] = True
                return fake_gst.FlowReturn.OK
            if payload == b"kf1":
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_1))
            elif payload == b"drop_delta" or payload == b"drop_kf":
                # Decoder drops frame: queues nothing and emits no new-sample.
                pass
            elif payload == b"burst_delta":
                # Decoder produces two queued frames; callback must drain to newest only.
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_stale))
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_latest))
                sink.fire_new_sample()
            elif payload == b"hevc_kf":
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_hevc))
            return fake_gst.FlowReturn.OK

        fake_gst = _make_fake_gst(
            {
                "appsrc",
                "appsink",
                "capsfilter",
                "h264parse",
                "h265parse",
                "nvh264dec",
                "avdec_h264",
                "avdec_h265",
                "videoconvert",
            },
            on_push=on_push,
        )
        decoder = viewer.GstHardwareDecoder(
            output_format="NV12",
            gst_module=fake_gst,
            glib_module=fake_glib,
            on_frame=delivered.append,
        )

        # 1. Warmup keyframe runs synchronously with emit-signals=False and falls back HW -> SW.
        f1 = decoder.decode(_make_encoded(1, is_keyframe=True, payload=b"kf1"))
        self.assertIsInstance(f1, viewer_core.DecodedNv12Frame)
        assert decoder.active_spec is not None
        self.assertEqual(decoder.active_spec.decoder, "avdec_h264")
        active_sink = fake_gst.sinks[-1]
        self.assertIs(active_sink.props["emit-signals"], False)
        self.assertEqual(delivered, [])
        active_sink.pull_timeouts.clear()

        # 2. Dropped delta after warmup switches appsink to emit-signals=True and NEVER blocks.
        self.assertIsNone(decoder.decode(_make_encoded(2, is_keyframe=False, payload=b"drop_delta")))
        self.assertIs(active_sink.props["emit-signals"], True)
        # Only a non-blocking drain (0 ns) during transition, zero blocking pulls!
        self.assertEqual(active_sink.pull_timeouts, [0])
        self.assertEqual(delivered, [])

        # 3. Dropped subsequent keyframe does NOT call try-pull-sample at all (0 ms stall).
        active_sink.pull_timeouts.clear()
        self.assertIsNone(decoder.decode(_make_encoded(3, is_keyframe=True, payload=b"drop_kf")))
        self.assertEqual(active_sink.pull_timeouts, [])
        self.assertEqual(delivered, [])

        # 4. Async burst delivers ONLY the newest sample via on_frame (drains stale sample).
        self.assertIsNone(decoder.decode(_make_encoded(4, is_keyframe=False, payload=b"burst_delta")))
        self.assertEqual(len(delivered), 1)
        self.assertEqual(delivered[0].sequence, 4)
        gbytes = viewer.resolve_frame_glib_bytes(delivered[0], fake_glib)
        self.assertEqual(gbytes.get_data(), nv12_latest)
        # All pulls inside callback were non-blocking (timeout=0).
        self.assertTrue(all(t == 0 for t in active_sink.pull_timeouts))

        # 5. Codec switch (H.264 -> HEVC) cleanly disables/disconnects old sink and warms up HEVC.
        saved_handlers = list(active_sink.signal_handlers.values())
        self.assertEqual(len(saved_handlers), 1)
        old_cb = saved_handlers[0][1]

        f5 = decoder.decode(_make_encoded(5, is_keyframe=True, is_hevc=True, payload=b"hevc_kf"))
        self.assertIsInstance(f5, viewer_core.DecodedNv12Frame)
        assert decoder.active_spec is not None
        self.assertEqual(decoder.active_spec.decoder, "avdec_h265")
        self.assertIs(active_sink.props["emit-signals"], False)
        self.assertEqual(len(active_sink.disconnected_ids), 1)

        # Even if a late callback fires on the old sink, it must be ignored.
        active_sink.sample_queue.append(_FakeGstSample(w, h, nv12_stale))
        self.assertEqual(old_cb(active_sink), fake_gst.FlowReturn.OK)
        self.assertEqual(len(delivered), 1)

        decoder.close()

    def test_async_close_during_inflight_callback_does_not_deadlock_and_drops_stale_frame(
        self,
    ) -> None:
        w, h = 4, 4
        nv12_bytes = bytes([16] * (w * h) + [128] * (w * (h // 2)))
        delivered: list[viewer_core.RenderableFrame] = []
        entered_sample_pull = threading.Event()
        release_sample_pull = threading.Event()
        block_pull_zero = {"enabled": False}

        def on_push(_dec: str, payload: bytes, pipeline: Any) -> Any:
            if payload == b"kf1":
                pipeline.appsink.sample_queue.append(_FakeGstSample(w, h, nv12_bytes))
            return fake_gst.FlowReturn.OK

        def on_pull(_dec: str, timeout_ns: int) -> Any:
            sink = fake_gst.sinks[-1]
            if timeout_ns == 0 and block_pull_zero["enabled"]:
                block_pull_zero["enabled"] = False
                entered_sample_pull.set()
                release_sample_pull.wait(timeout=2.0)
                return _FakeGstSample(w, h, nv12_bytes)
            if sink.sample_queue:
                return sink.sample_queue.popleft()
            return None

        fake_gst = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "avdec_h264", "videoconvert"},
            on_push=on_push,
            on_pull=on_pull,
        )
        decoder = viewer.GstHardwareDecoder(
            output_format="NV12",
            gst_module=fake_gst,
            on_frame=delivered.append,
        )
        self.assertIsNotNone(decoder.decode(_make_encoded(1, is_keyframe=True, payload=b"kf1")))
        # Push frame 2 to activate async new-sample mode.
        self.assertIsNone(decoder.decode(_make_encoded(2, is_keyframe=False, payload=b"d2")))
        active_sink = fake_gst.sinks[-1]

        # Simulate GStreamer streaming thread invoking new-sample while close() runs concurrently.
        block_pull_zero["enabled"] = True
        cb_thread = threading.Thread(target=active_sink.fire_new_sample)
        cb_thread.start()
        self.assertTrue(entered_sample_pull.wait(timeout=1.0))

        # close() must complete immediately without waiting on any lock held by callback.
        decoder.close()
        release_sample_pull.set()
        cb_thread.join(timeout=2.0)

        # Stale frame from cancelled callback must NOT be delivered after close().
        self.assertEqual(delivered, [])
        self.assertIsNone(decoder.active_codec)

    def test_async_sample_conversion_failure_resets_safely_on_next_decode(self) -> None:
        w, h = 4, 4
        nv12_bytes = bytes([16] * (w * h) + [128] * (w * (h // 2)))
        delivered: list[viewer_core.RenderableFrame] = []

        def on_push(_dec: str, payload: bytes, pipeline: Any) -> Any:
            sink = pipeline.appsink
            if payload == b"kf1":
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_bytes))
            elif payload == b"bad_map":
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_bytes, fail_map=True))
                sink.fire_new_sample()
            elif payload == b"kf2":
                sink.sample_queue.append(_FakeGstSample(w, h, nv12_bytes))
            return fake_gst.FlowReturn.OK

        fake_gst = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "avdec_h264", "videoconvert"},
            on_push=on_push,
        )
        decoder = viewer.GstHardwareDecoder(
            output_format="NV12",
            gst_module=fake_gst,
            on_frame=delivered.append,
        )
        self.assertIsNotNone(decoder.decode(_make_encoded(1, is_keyframe=True, payload=b"kf1")))
        # Callback encounters unmappable buffer -> must NOT call set_state(NULL) from callback.
        null_states_before = [s for s in fake_gst.state_history if s[1] == "NULL"]
        self.assertIsNone(decoder.decode(_make_encoded(2, is_keyframe=False, payload=b"bad_map")))
        null_states_after_cb = [s for s in fake_gst.state_history if s[1] == "NULL"]
        self.assertEqual(null_states_before, null_states_after_cb)
        self.assertEqual(delivered, [])

        # Next decode() call resets the pipeline on the reader thread and recovers on keyframe.
        recovered = decoder.decode(_make_encoded(3, is_keyframe=True, payload=b"kf2"))
        self.assertIsInstance(recovered, viewer_core.DecodedNv12Frame)
        self.assertGreater(
            len([s for s in fake_gst.state_history if s[1] == "NULL"]),
            len(null_states_before),
        )
        decoder.close()


class TestSingleCopyGlibBytesFrames(unittest.TestCase):
    """Tests single-copy ``GLib.Bytes`` construction and GTK reuse without re-copying."""

    def test_nv12_sample_to_frame_builds_glib_bytes_once_while_mapped_and_reuses_it(self) -> None:
        w, h = 4, 4
        nv12_payload = bytes([16 + i for i in range(w * h)] + [128] * (w * (h // 2)))
        sample = _FakeGstSample(w, h, nv12_payload, colorimetry="bt709", expose_memoryview=True)
        mapped_during_glib_new: list[bool] = []

        fake_glib = _FakeGLib(
            on_new=lambda _data: mapped_during_glib_new.append(sample.buffer.is_mapped)
        )
        fake_gst = _make_fake_gst(set())
        decoder = viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst, glib_module=fake_glib
        )

        frame = decoder._sample_to_frame(sample, _make_encoded(7, width=w, height=h))
        self.assertIsInstance(frame, viewer_core.DecodedNv12Frame)
        assert isinstance(frame, viewer_core.DecodedNv12Frame)
        # Buffer was mapped when GLib.Bytes.new ran, and cleanly unmapped afterwards.
        self.assertEqual(mapped_during_glib_new, [True])
        self.assertFalse(sample.buffer.is_mapped)
        self.assertEqual(sample.buffer.map_count, 1)
        self.assertEqual(sample.buffer.unmap_count, 1)
        # GLib.Bytes.new was called exactly once with the memoryview (zero intermediate bytes copy).
        self.assertEqual(fake_glib.calls, [(memoryview, len(nv12_payload))])
        self.assertEqual(frame.data, b"")
        self.assertEqual(frame.colorimetry, "bt709")

        # GTK presentation path reuses the pre-built GLib.Bytes with ZERO additional copies.
        resolved = viewer.resolve_frame_glib_bytes(frame, fake_glib)
        self.assertIs(resolved, getattr(frame, "glib_bytes"))
        self.assertEqual(resolved.get_data(), nv12_payload)
        self.assertEqual(len(fake_glib.calls), 1)

    def test_nv12_sample_to_frame_falls_back_to_bytes_when_glib_rejects_memoryview(self) -> None:
        w, h = 4, 4
        nv12_payload = bytes([235] * (w * h) + [128] * (w * (h // 2)))
        sample = _FakeGstSample(w, h, nv12_payload, expose_memoryview=True)
        fake_glib = _FakeGLib(reject_memoryview=True)
        fake_gst = _make_fake_gst(set())
        decoder = viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst, glib_module=fake_glib
        )

        frame = decoder._sample_to_frame(sample, _make_encoded(8, width=w, height=h))
        self.assertIsInstance(frame, viewer_core.DecodedNv12Frame)
        self.assertFalse(sample.buffer.is_mapped)
        self.assertEqual(fake_glib.calls, [(bytes, len(nv12_payload))])

        # GTK thread still reuses pre-built GLib.Bytes without copying again.
        resolved = viewer.resolve_frame_glib_bytes(frame, fake_glib)
        self.assertEqual(resolved.get_data(), nv12_payload)
        self.assertEqual(len(fake_glib.calls), 1)

    def test_bgra_tight_and_padded_stride_build_glib_bytes_on_decoder_thread(self) -> None:
        w, h = 2, 2
        fake_gst = _make_fake_gst(set())

        # Case 1: Tight-stride BGRA -> direct GLib.Bytes.new(memoryview) once while mapped.
        tight_bgra = bytes(range(1, w * h * 4 + 1))
        sample_tight = _FakeGstSample(w, h, tight_bgra, expose_memoryview=True)
        glib_tight = _FakeGLib()
        dec_tight = viewer.GstHardwareDecoder(
            output_format="BGRA", gst_module=fake_gst, glib_module=glib_tight
        )
        frame_tight = dec_tight._sample_to_frame(sample_tight, _make_encoded(1, width=w, height=h))
        self.assertIsInstance(frame_tight, viewer_core.VideoFrame)
        assert isinstance(frame_tight, viewer_core.VideoFrame)
        self.assertFalse(sample_tight.buffer.is_mapped)
        self.assertEqual(frame_tight.bgra, b"")
        self.assertEqual(glib_tight.calls, [(memoryview, len(tight_bgra))])
        resolved_tight = viewer.resolve_frame_glib_bytes(frame_tight, glib_tight)
        self.assertEqual(resolved_tight.get_data(), tight_bgra)
        self.assertEqual(len(glib_tight.calls), 1)

        # Case 2: Padded-stride BGRA -> strips row padding on decoder thread and caches GLib.Bytes.
        row0 = b"\x01\x02\x03\x04\x05\x06\x07\x08"
        row1 = b"\x11\x12\x13\x14\x15\x16\x17\x18"
        padded = row0 + b"\xaa\xbb\xcc\xdd" + row1 + b"\xee\xff\x00\x99"
        sample_padded = _FakeGstSample(w, h, padded, expose_memoryview=True)
        glib_padded = _FakeGLib()
        dec_padded = viewer.GstHardwareDecoder(
            output_format="BGRA", gst_module=fake_gst, glib_module=glib_padded
        )
        frame_padded = dec_padded._sample_to_frame(
            sample_padded, _make_encoded(2, width=w, height=h)
        )
        self.assertIsInstance(frame_padded, viewer_core.VideoFrame)
        assert isinstance(frame_padded, viewer_core.VideoFrame)
        self.assertFalse(sample_padded.buffer.is_mapped)
        self.assertEqual(frame_padded.bgra, b"")
        self.assertEqual(glib_padded.calls, [(bytes, len(row0 + row1))])
        resolved_padded = viewer.resolve_frame_glib_bytes(frame_padded, glib_padded)
        self.assertEqual(resolved_padded.get_data(), row0 + row1)
        self.assertEqual(len(glib_padded.calls), 1)

    def test_resolve_frame_glib_bytes_backwards_compatible_with_plain_frames(self) -> None:
        fake_glib = _FakeGLib()

        raw_nv12 = bytes([16] * 16 + [128] * 8)
        plain_nv12 = viewer_core.DecodedNv12Frame(
            sequence=1,
            width=4,
            height=4,
            y_stride=4,
            uv_stride=4,
            uv_offset=16,
            data=raw_nv12,
        )
        gb_nv12 = viewer.resolve_frame_glib_bytes(plain_nv12, fake_glib)
        self.assertEqual(gb_nv12.get_data(), raw_nv12)

        raw_bgra = bytes(range(16))
        plain_bgra = viewer_core.VideoFrame(
            sequence=2,
            width=2,
            height=2,
            capture_to_decode_us=50,
            bgra=raw_bgra,
        )
        gb_bgra = viewer.resolve_frame_glib_bytes(plain_bgra, fake_glib)
        self.assertEqual(gb_bgra.get_data(), raw_bgra)
        self.assertEqual(len(fake_glib.calls), 2)

        # Without glib_module injected alongside fake gst_module, _sample_to_frame keeps bytes payload.
        sample = _FakeGstSample(4, 4, raw_nv12)
        dec_no_glib = viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=_make_fake_gst(set())
        )
        plain_out = dec_no_glib._sample_to_frame(sample, _make_encoded(3, width=4, height=4))
        self.assertIsInstance(plain_out, viewer_core.DecodedNv12Frame)
        assert isinstance(plain_out, viewer_core.DecodedNv12Frame)
        self.assertEqual(plain_out.data, raw_nv12)
        self.assertIsNone(getattr(plain_out, "glib_bytes", None))

    def test_create_blank_cursor_prefers_named_none_with_transparent_fallback(self) -> None:
        fake_glib = _FakeGLib()
        recorded: dict[str, Any] = {}

        class _FakeMemFormat:
            B8G8R8A8 = "bgra8"

        class _FakeMemoryTexture:
            @staticmethod
            def new(w: int, h: int, fmt: Any, gbytes: Any, stride: int) -> dict[str, Any]:
                return {"w": w, "h": h, "fmt": fmt, "data": gbytes.get_data(), "stride": stride}

        class _FakeCursor:
            @staticmethod
            def new_from_texture(tex: Any, hx: int, hy: int, fb: Any) -> dict[str, Any]:
                c = {"kind": "texture", "tex": tex, "hx": hx, "hy": hy, "fb": fb}
                recorded["fallback"] = c
                return c

            @staticmethod
            def new_from_name(name: str, fb: Any) -> dict[str, Any]:
                return {"kind": "named", "name": name, "fb": fb}

        class _FakeGdk:
            MemoryFormat = _FakeMemFormat
            MemoryTexture = _FakeMemoryTexture
            Cursor = _FakeCursor

        cursor = viewer.create_blank_cursor(_FakeGdk, fake_glib)
        self.assertEqual(cursor["kind"], "named")
        self.assertEqual(cursor["name"], "none")
        self.assertIs(cursor["fb"], recorded["fallback"])
        self.assertEqual(cursor["fb"]["tex"]["data"], b"\x00\x00\x00\x00")

        # When new_from_name returns None, cleanly falls back to the 1x1 transparent texture cursor.
        class _FakeCursorNoneName(_FakeCursor):
            @staticmethod
            def new_from_name(_name: str, _fb: Any) -> Any:
                return None

        class _FakeGdkNoName(_FakeGdk):
            Cursor = _FakeCursorNoneName

        fallback_cursor = viewer.create_blank_cursor(_FakeGdkNoName, fake_glib)
        self.assertEqual(fallback_cursor["kind"], "texture")


if __name__ == "__main__":
    unittest.main()
