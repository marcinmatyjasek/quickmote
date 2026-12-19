"""Unit tests for Quickmote Linux viewer core protocol, input, and UI logic."""

from __future__ import annotations

import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import unittest

import viewer_core
from viewer_core import (
    EndOfStream,
    InputPipeEncoder,
    InputPipeError,
    LatestFrameMailbox,
    LocalShortcutMatcher,
    Localization,
    MODIFIER_ALT,
    MODIFIER_ALT_GR,
    MODIFIER_CAPS_LOCK,
    MODIFIER_CTRL,
    MODIFIER_SHIFT,
    MODIFIER_SUPER,
    PIPE_FRAME_SUBHEADER_BYTES,
    PIPE_MAGIC_END_OF_STREAM,
    PIPE_MAGIC_FRAME,
    PIPE_MAGIC_INPUT_EVENT,
    PIPE_MAGIC_INPUT_POINTER,
    PIPE_MAGIC_INPUT_TOUCHPAD,
    PIPE_MAGIC_TELEMETRY,
    PIPE_MAX_FRAME_PAYLOAD_BYTES,
    PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES,
    PIPE_MAX_JSON_PAYLOAD_BYTES,
    PipeProtocolDecoder,
    PipeProtocolError,
    TelemetrySnapshot,
    TouchpadGestureSynthesizer,
    VIEW_MODE_FIT,
    VIEW_MODE_FIT_HEIGHT,
    VideoFrame,
    ViewerConfig,
    ViewportState,
    bgra_viewport_slice_bounds,
    format_diagnostics_overlay,
    gdk_button_to_mouse_button,
    gdk_state_to_modifier_flags,
    map_view_to_normalized,
    map_view_to_normalized_viewport,
    parse_cli_args,
    run_self_test,
    scroll_deltas_to_120,
    should_auto_fit_height,
    xkb_hardware_keycode_to_evdev,
)


def make_qm2f_packet(
    sequence: int,
    width: int,
    height: int,
    capture_to_decode_us: int,
    bgra: bytes,
) -> bytes:
    payload = struct.pack("!QIIQ", sequence, width, height, capture_to_decode_us) + bgra
    return PIPE_MAGIC_FRAME + struct.pack("!I", len(payload)) + payload


def make_qm2m_packet(payload_dict: dict) -> bytes:
    raw = json.dumps(payload_dict, separators=(",", ":")).encode("utf-8")
    return PIPE_MAGIC_TELEMETRY + struct.pack("!I", len(raw)) + raw


def make_qm2e_packet() -> bytes:
    return PIPE_MAGIC_END_OF_STREAM + struct.pack("!I", 0)


SAMPLE_TELEMETRY_DICT = {
    "width": 1920,
    "height": 1080,
    "fps": 59.94,
    "codec": "h264",
    "decoder_backend": "vaapi",
    "hardware_accelerated": True,
    "bitrate_kbps": 12400.5,
    "network_path": "tailscale-direct",
    "rtt_ms": 4.2,
    "dropped_frames": 1,
    "capture_p50_ms": 2.1,
    "encode_p50_ms": 3.4,
    "decode_p50_ms": 1.8,
    "render_p50_ms": 0.9,
    "status_text": "Streaming",
    "input_enabled": True,
    "input_events_sent": 42,
    "click_to_display_p50_ms": 14.5,
}


class TestPipeProtocolDecoder(unittest.TestCase):
    """Slice 1: Incremental and stream decoding of QM2F / QM2M / QM2E."""

    def test_decode_frame_telemetry_and_eos_byte_by_byte(self) -> None:
        bgra = bytes(range(16))  # 2x2 * 4 bytes
        wire = (
            make_qm2f_packet(7, 2, 2, 12_345, bgra)
            + make_qm2m_packet(SAMPLE_TELEMETRY_DICT)
            + make_qm2e_packet()
        )

        decoder = PipeProtocolDecoder()
        packets = []
        for idx in range(len(wire)):
            packets.extend(decoder.push(wire[idx : idx + 1]))

        self.assertFalse(decoder.has_pending_bytes())
        self.assertEqual(len(packets), 3)

        frame = packets[0]
        self.assertIsInstance(frame, VideoFrame)
        self.assertEqual(frame.sequence, 7)
        self.assertEqual(frame.width, 2)
        self.assertEqual(frame.height, 2)
        self.assertEqual(frame.capture_to_decode_us, 12_345)
        self.assertEqual(frame.bgra, bgra)

        telemetry = packets[1]
        self.assertIsInstance(telemetry, TelemetrySnapshot)
        self.assertEqual(telemetry.width, 1920)
        self.assertEqual(telemetry.height, 1080)
        self.assertAlmostEqual(telemetry.fps, 59.94, places=3)
        self.assertEqual(telemetry.codec, "h264")
        self.assertEqual(telemetry.decoder_backend, "vaapi")
        self.assertTrue(telemetry.hardware_accelerated)
        self.assertEqual(telemetry.dropped_frames, 1)
        self.assertEqual(telemetry.status_text, "Streaming")
        self.assertTrue(telemetry.input_enabled)
        self.assertEqual(telemetry.input_events_sent, 42)
        self.assertAlmostEqual(telemetry.click_to_display_p50_ms, 14.5, places=3)

        self.assertIsInstance(packets[2], EndOfStream)

    def test_decode_telemetry_without_optional_m3_fields(self) -> None:
        minimal = {
            k: v
            for k, v in SAMPLE_TELEMETRY_DICT.items()
            if k not in ("input_enabled", "input_events_sent", "click_to_display_p50_ms")
        }
        decoder = PipeProtocolDecoder()
        packets = decoder.push(make_qm2m_packet(minimal))
        self.assertEqual(len(packets), 1)
        snap = packets[0]
        self.assertIsInstance(snap, TelemetrySnapshot)
        self.assertIsNone(snap.input_enabled)
        self.assertIsNone(snap.input_events_sent)
        self.assertIsNone(snap.click_to_display_p50_ms)
        self.assertIsNone(snap.encoder_backend)
        self.assertIsNone(snap.encoder_hardware_accelerated)
        self.assertIsNone(snap.queue_wait_p50_ms)
        self.assertIsNone(snap.network_dropped_frames)
        self.assertIsNone(snap.dependency_dropped_frames)
        self.assertIsNone(snap.render_skipped_frames)
        self.assertIsNone(snap.keyframe_requests)
        self.assertIsNone(snap.quality_mode)
        self.assertIsNone(snap.content_mode)
        self.assertIsNone(snap.passthrough_handoff)
        self.assertIsNone(snap.frame_interval_p95_ms)
        self.assertIsNone(snap.frame_interval_p99_ms)
        self.assertIsNone(snap.stutter_count_100ms)
        self.assertIsNone(snap.source_pause_count_100ms)
        self.assertIsNone(snap.nack_requests_sent)
        self.assertIsNone(snap.nack_recovered_frames)
        self.assertIsNone(snap.fec_recovered_frames)

    def test_decode_telemetry_with_extended_m7_diagnostics_fields(self) -> None:
        extended = {
            **SAMPLE_TELEMETRY_DICT,
            "encoder_backend": "videotoolbox-hevc",
            "encoder_hardware_accelerated": True,
            "queue_wait_p50_ms": 0.45,
            "network_dropped_frames": 2,
            "dependency_dropped_frames": 5,
            "render_skipped_frames": 3,
            "keyframe_requests": 4,
            "nack_requests_sent": 7,
            "nack_recovered_frames": 5,
            "fec_recovered_frames": 2,
            "quality_mode": "coding",
            "content_mode": "video",
            "passthrough_handoff": True,
            "frame_interval_p95_ms": 17.4,
            "frame_interval_p99_ms": 23.8,
            "stutter_count_100ms": 1,
        }
        snap = TelemetrySnapshot.from_dict(extended)
        self.assertEqual(snap.encoder_backend, "videotoolbox-hevc")
        self.assertTrue(snap.encoder_hardware_accelerated)
        self.assertAlmostEqual(snap.queue_wait_p50_ms or 0.0, 0.45, places=3)
        self.assertEqual(snap.network_dropped_frames, 2)
        self.assertEqual(snap.dependency_dropped_frames, 5)
        self.assertEqual(snap.render_skipped_frames, 3)
        self.assertEqual(snap.keyframe_requests, 4)
        self.assertEqual(snap.nack_requests_sent, 7)
        self.assertEqual(snap.nack_recovered_frames, 5)
        self.assertEqual(snap.fec_recovered_frames, 2)
        self.assertEqual(snap.quality_mode, "coding")
        self.assertEqual(snap.content_mode, "video")
        self.assertTrue(snap.passthrough_handoff)
        self.assertAlmostEqual(snap.frame_interval_p95_ms or 0.0, 17.4, places=3)
        self.assertAlmostEqual(snap.frame_interval_p99_ms or 0.0, 23.8, places=3)
        self.assertEqual(snap.stutter_count_100ms, 1)

        # Reject invalid types for extended optional fields
        invalid_cases = [
            ("encoder_backend", 123),
            ("encoder_hardware_accelerated", "yes"),
            ("queue_wait_p50_ms", True),
            ("network_dropped_frames", -1),
            ("dependency_dropped_frames", -2),
            ("dependency_dropped_frames", True),
            ("render_skipped_frames", False),
            ("keyframe_requests", "4"),
            ("quality_mode", 99),
            ("content_mode", 42),
            ("passthrough_handoff", 1),
            ("frame_interval_p95_ms", False),
            ("frame_interval_p99_ms", "20ms"),
            ("stutter_count_100ms", -1),
            ("source_pause_count_100ms", -1),
            ("nack_requests_sent", -1),
            ("nack_requests_sent", True),
            ("nack_recovered_frames", -1),
            ("nack_recovered_frames", True),
            ("nack_recovered_frames", "5"),
            ("fec_recovered_frames", -1),
            ("fec_recovered_frames", "2"),
        ]
        for key, bad_val in invalid_cases:
            with self.subTest(key=key, bad_val=bad_val):
                bad = {**SAMPLE_TELEMETRY_DICT, key: bad_val}
                with self.assertRaises(PipeProtocolError):
                    TelemetrySnapshot.from_dict(bad)

    def test_read_next_packet_from_stream_and_clean_eof(self) -> None:
        bgra = b"\x01\x02\x03\x04"
        stream = io.BytesIO(
            make_qm2f_packet(1, 1, 1, 500, bgra) + make_qm2e_packet()
        )
        p1 = PipeProtocolDecoder.read_next_packet(stream)
        p2 = PipeProtocolDecoder.read_next_packet(stream)
        p3 = PipeProtocolDecoder.read_next_packet(stream)

        self.assertIsInstance(p1, VideoFrame)
        self.assertEqual(p1.bgra, bgra)
        self.assertIsInstance(p2, EndOfStream)
        self.assertIsNone(p3)

    def test_rejects_corrupt_magic_immediately(self) -> None:
        decoder = PipeProtocolDecoder()
        with self.assertRaises(PipeProtocolError):
            decoder.push(b"BAD!" + struct.pack("!I", 0))

    def test_rejects_oversized_frame_header_immediately(self) -> None:
        decoder = PipeProtocolDecoder()
        with self.assertRaises(PipeProtocolError):
            decoder.push(
                PIPE_MAGIC_FRAME + struct.pack("!I", PIPE_MAX_FRAME_PAYLOAD_BYTES + 1)
            )

    def test_rejects_frame_smaller_than_subheader(self) -> None:
        decoder = PipeProtocolDecoder()
        with self.assertRaises(PipeProtocolError):
            decoder.push(
                PIPE_MAGIC_FRAME + struct.pack("!I", PIPE_FRAME_SUBHEADER_BYTES - 1)
            )

    def test_rejects_frame_bgra_size_mismatch(self) -> None:
        # Declares 4x4 (64 bytes BGRA) but provides only 4 bytes
        bad = make_qm2f_packet(1, 4, 4, 100, b"\x00\x00\x00\xff")
        decoder = PipeProtocolDecoder()
        with self.assertRaises(PipeProtocolError):
            decoder.push(bad)

    def test_rejects_frame_zero_dimensions(self) -> None:
        bad = make_qm2f_packet(1, 0, 10, 100, b"")
        decoder = PipeProtocolDecoder()
        with self.assertRaises(PipeProtocolError):
            decoder.push(bad)

    def test_rejects_empty_or_oversized_telemetry(self) -> None:
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(PIPE_MAGIC_TELEMETRY + struct.pack("!I", 0))
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(
                PIPE_MAGIC_TELEMETRY
                + struct.pack("!I", PIPE_MAX_JSON_PAYLOAD_BYTES + 1)
            )

    def test_rejects_invalid_utf8_or_json_telemetry(self) -> None:
        bad_utf8 = PIPE_MAGIC_TELEMETRY + struct.pack("!I", 2) + b"\xff\xfe"
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(bad_utf8)

        bad_json = PIPE_MAGIC_TELEMETRY + struct.pack("!I", 4) + b"{bad"
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(bad_json)

    def test_rejects_nonzero_eos_length(self) -> None:
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(PIPE_MAGIC_END_OF_STREAM + struct.pack("!I", 1))

    def test_read_next_packet_rejects_truncated_header_and_payload(self) -> None:
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder.read_next_packet(io.BytesIO(b"QM2"))

        truncated_frame = make_qm2f_packet(1, 2, 2, 10, bytes(16))[:-3]
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder.read_next_packet(io.BytesIO(truncated_frame))


class TestInputPipeEncoder(unittest.TestCase):
    """Slice 2: Big-endian QM3P and QM3I wire framing matching quickmote-m2."""

    def test_encode_pointer_exact_20_bytes_big_endian(self) -> None:
        packet = InputPipeEncoder.encode_pointer(32768, 65535, 0x0102030405060708)
        self.assertEqual(len(packet), 20)
        self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_POINTER)
        (payload_len,) = struct.unpack("!I", packet[4:8])
        self.assertEqual(payload_len, 12)
        x_norm, y_norm, ts_us = struct.unpack("!HHQ", packet[8:20])
        self.assertEqual((x_norm, y_norm, ts_us), (32768, 65535, 0x0102030405060708))

    def test_encode_mouse_button_matches_rust_wire_format(self) -> None:
        for button in ("left", "right", "middle", "back", "forward"):
            for state in ("pressed", "released"):
                packet = InputPipeEncoder.encode_mouse_button(
                    button, state, 1000, 2000, 99_999
                )
                self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_EVENT)
                (payload_len,) = struct.unpack("!I", packet[4:8])
                payload = packet[8:]
                self.assertEqual(len(payload), payload_len)
                expected_json = (
                    f'{{"kind":"mouse_button","button":"{button}","state":"{state}",'
                    f'"x_norm":1000,"y_norm":2000,"client_ts_us":99999}}'
                )
                self.assertEqual(payload.decode("utf-8"), expected_json)

    def test_encode_mouse_scroll(self) -> None:
        packet = InputPipeEncoder.encode_mouse_scroll(-120, 240, 123456)
        self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_EVENT)
        (payload_len,) = struct.unpack("!I", packet[4:8])
        payload = packet[8:]
        self.assertEqual(len(payload), payload_len)
        self.assertEqual(
            json.loads(payload.decode("utf-8")),
            {
                "kind": "mouse_scroll",
                "dx_120": -120,
                "dy_120": 240,
                "client_ts_us": 123456,
            },
        )

    def test_encode_linux_key_with_characters_and_null(self) -> None:
        mods = MODIFIER_SHIFT | MODIFIER_ALT_GR
        packet = InputPipeEncoder.encode_linux_key(
            evdev_code=30,
            state="pressed",
            modifiers=mods,
            characters="Ą",
            client_ts_us=555,
        )
        self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_EVENT)
        (payload_len,) = struct.unpack("!I", packet[4:8])
        payload = packet[8:]
        self.assertEqual(len(payload), payload_len)
        self.assertIn("Ą", payload.decode("utf-8"))
        self.assertEqual(
            json.loads(payload.decode("utf-8")),
            {
                "kind": "linux_key",
                "evdev_code": 30,
                "state": "pressed",
                "modifiers": 0x11,
                "characters": "Ą",
                "client_ts_us": 555,
            },
        )

        packet_null = InputPipeEncoder.encode_linux_key(
            evdev_code=1,
            state="released",
            modifiers=0,
            characters=None,
            client_ts_us=777,
        )
        self.assertEqual(
            json.loads(packet_null[8:].decode("utf-8")),
            {
                "kind": "linux_key",
                "evdev_code": 1,
                "state": "released",
                "modifiers": 0,
                "characters": None,
                "client_ts_us": 777,
            },
        )

    def test_encode_unicode_text_preserves_polish_diacritics_utf8(self) -> None:
        polish = "zażółć gęślą jaźń ZAŻÓŁĆ GĘŚLĄ JAŹŃ"
        packet = InputPipeEncoder.encode_unicode_text(polish, 888)
        self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_EVENT)
        (payload_len,) = struct.unpack("!I", packet[4:8])
        payload = packet[8:]
        self.assertEqual(len(payload), payload_len)
        decoded_str = payload.decode("utf-8")
        # Must NOT ASCII-escape UTF-8 Polish characters
        self.assertIn("zażółć gęślą jaźń", decoded_str)
        self.assertNotIn("\\u017c", decoded_str)
        self.assertEqual(
            json.loads(decoded_str),
            {"kind": "unicode_text", "text": polish, "client_ts_us": 888},
        )

    def test_encode_release_all(self) -> None:
        packet = InputPipeEncoder.encode_release_all(42)
        self.assertEqual(packet[:4], PIPE_MAGIC_INPUT_EVENT)
        (payload_len,) = struct.unpack("!I", packet[4:8])
        payload = packet[8:]
        self.assertEqual(len(payload), payload_len)
        self.assertEqual(
            payload.decode("utf-8"),
            '{"kind":"release_all","client_ts_us":42}',
        )

    def test_modifier_flag_bit_constants(self) -> None:
        self.assertEqual(MODIFIER_SHIFT, 0x01)
        self.assertEqual(MODIFIER_CTRL, 0x02)
        self.assertEqual(MODIFIER_ALT, 0x04)
        self.assertEqual(MODIFIER_SUPER, 0x08)
        self.assertEqual(MODIFIER_ALT_GR, 0x10)
        self.assertEqual(MODIFIER_CAPS_LOCK, 0x20)

    def test_validation_rejects_out_of_bounds_and_invalid_enums(self) -> None:
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_pointer(-1, 0, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_pointer(0, 65536, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_pointer(True, 0, 1)  # type: ignore[arg-type]
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_mouse_button("invalid", "pressed", 0, 0, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_mouse_button("left", "held", 0, 0, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_mouse_button("left", "pressed", 70000, 0, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_mouse_scroll(2**31, 0, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_linux_key(70000, "pressed", 0, None, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_linux_key(30, "held", 0, None, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_linux_key(30, "pressed", 256, None, 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_unicode_text("", 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_unicode_text(
                "a" * (PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES + 1), 1
            )


class TestCoordinateAndInputMapping(unittest.TestCase):
    """Slice 3: Coordinate mapping, XKB->evdev, GDK modifiers, scroll deltas."""

    def test_map_view_to_normalized_exact_aspect_match(self) -> None:
        self.assertEqual(map_view_to_normalized(0, 0, 1920, 1080, 1920, 1080), (0, 0))
        self.assertEqual(
            map_view_to_normalized(1920, 1080, 1920, 1080, 1920, 1080),
            (65535, 65535),
        )
        self.assertEqual(
            map_view_to_normalized(960, 540, 1920, 1080, 1920, 1080),
            (32768, 32768),
        )

    def test_map_view_to_normalized_letterboxing_vertical_bars(self) -> None:
        # 16:9 video (1600x900) inside tall 1600x1100 view -> 100px top & bottom bars
        self.assertEqual(
            map_view_to_normalized(800, 100, 1600, 1100, 1600, 900),
            (32768, 0),
        )
        self.assertEqual(
            map_view_to_normalized(800, 1000, 1600, 1100, 1600, 900),
            (32768, 65535),
        )
        # Clicks inside top/bottom letterbox bars clamp cleanly to edges
        self.assertEqual(
            map_view_to_normalized(800, 20, 1600, 1100, 1600, 900),
            (32768, 0),
        )
        self.assertEqual(
            map_view_to_normalized(800, 1090, 1600, 1100, 1600, 900),
            (32768, 65535),
        )

    def test_map_view_to_normalized_pillarboxing_horizontal_bars(self) -> None:
        # 4:3 video (800x600) inside wide 1000x600 view -> 100px left & right bars
        self.assertEqual(
            map_view_to_normalized(100, 300, 1000, 600, 800, 600),
            (0, 32768),
        )
        self.assertEqual(
            map_view_to_normalized(900, 300, 1000, 600, 800, 600),
            (65535, 32768),
        )
        # Clicks inside left/right pillarbox bars clamp cleanly
        self.assertEqual(
            map_view_to_normalized(10, 300, 1000, 600, 800, 600),
            (0, 32768),
        )
        self.assertEqual(
            map_view_to_normalized(990, 300, 1000, 600, 800, 600),
            (65535, 32768),
        )

    def test_map_view_to_normalized_handles_zero_dimensions(self) -> None:
        self.assertEqual(map_view_to_normalized(10, 10, 0, 100, 1920, 1080), (0, 0))
        self.assertEqual(map_view_to_normalized(10, 10, 100, 100, 0, 1080), (0, 0))

    def test_xkb_hardware_keycode_to_evdev(self) -> None:
        # ESC: evdev 1 -> XKB 9; KEY_A: evdev 30 -> XKB 38; KEY_Q: evdev 16 -> XKB 24
        self.assertEqual(xkb_hardware_keycode_to_evdev(8), 0)
        self.assertEqual(xkb_hardware_keycode_to_evdev(9), 1)
        self.assertEqual(xkb_hardware_keycode_to_evdev(38), 30)
        self.assertEqual(xkb_hardware_keycode_to_evdev(767), 759)
        # Out of bounds
        self.assertIsNone(xkb_hardware_keycode_to_evdev(7))
        self.assertIsNone(xkb_hardware_keycode_to_evdev(0))
        self.assertIsNone(xkb_hardware_keycode_to_evdev(-1))
        self.assertIsNone(xkb_hardware_keycode_to_evdev(768))
        self.assertIsNone(xkb_hardware_keycode_to_evdev(True))  # type: ignore[arg-type]

    def test_gdk_state_to_modifier_flags(self) -> None:
        self.assertEqual(
            gdk_state_to_modifier_flags(False, False, False, False, False, False),
            0,
        )
        self.assertEqual(
            gdk_state_to_modifier_flags(True, False, False, False, False, False),
            MODIFIER_SHIFT,
        )
        self.assertEqual(
            gdk_state_to_modifier_flags(True, True, True, True, True, True),
            MODIFIER_SHIFT
            | MODIFIER_CTRL
            | MODIFIER_ALT
            | MODIFIER_SUPER
            | MODIFIER_ALT_GR
            | MODIFIER_CAPS_LOCK,
        )
        self.assertEqual(
            gdk_state_to_modifier_flags(False, True, False, False, True, False),
            0x12,
        )

    def test_scroll_deltas_to_120_standard_and_fine_trackpad(self) -> None:
        self.assertEqual(scroll_deltas_to_120(0.0, 0.0), (0, 0))
        # GTK4 positive dy = scroll down -> negated to negative wire dy_120
        self.assertEqual(scroll_deltas_to_120(1.0, -2.5), (-120, 300))
        # Touchpad surface pixel units scale by 12 instead of 120
        self.assertEqual(scroll_deltas_to_120(0.0, 10.0, unit="surface"), (0, -120))
        # Tiny non-zero smooth trackpad deltas preserve inverted sign as +/-1 instead of 0
        self.assertEqual(scroll_deltas_to_120(0.001, -0.002), (-1, 1))
        # Non-finite floats become 0 safely
        self.assertEqual(scroll_deltas_to_120(float("nan"), float("inf")), (0, 0))

    def test_gdk_button_to_mouse_button(self) -> None:
        self.assertEqual(gdk_button_to_mouse_button(1), "left")
        self.assertEqual(gdk_button_to_mouse_button(2), "middle")
        self.assertEqual(gdk_button_to_mouse_button(3), "right")
        self.assertEqual(gdk_button_to_mouse_button(8), "back")
        self.assertEqual(gdk_button_to_mouse_button(9), "forward")
        self.assertIsNone(gdk_button_to_mouse_button(4))
        self.assertIsNone(gdk_button_to_mouse_button(0))


class TestLocalizationShortcutsCliAndSelfTest(unittest.TestCase):
    """Slice 4: EN/PL localization, local shortcuts, CLI args, mailbox, self-test."""

    def test_localization_en_and_pl_match_macos_viewer_conventions(self) -> None:
        en = Localization.for_language("en")
        pl = Localization.for_language("PL")

        self.assertEqual(en.window_title, "Quickmote Viewer")
        self.assertEqual(pl.window_title, "Podgląd Quickmote")
        self.assertEqual(en.resolution, "Resolution")
        self.assertEqual(pl.resolution, "Rozdzielczość")
        self.assertEqual(en.hardware_acceleration, "Hardware acceleration")
        self.assertEqual(pl.hardware_acceleration, "Akceleracja sprzętowa")
        self.assertEqual(en.yes_no(True), "Yes")
        self.assertEqual(en.yes_no(False), "No")
        self.assertEqual(pl.yes_no(True), "Tak")
        self.assertEqual(pl.yes_no(False), "Nie")
        self.assertTrue(en.fullscreen)
        self.assertTrue(pl.fullscreen)
        self.assertTrue(en.disconnect)
        self.assertTrue(pl.disconnect)
        self.assertTrue(en.release_keyboard)
        self.assertTrue(pl.release_keyboard)

        with self.assertRaises(ValueError):
            Localization.for_language("de")

    def test_local_shortcut_matcher_defaults_and_non_interference(self) -> None:
        matcher = LocalShortcutMatcher()
        cas = MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT

        self.assertEqual(matcher.match(cas, 16), "disconnect")
        self.assertEqual(matcher.match(cas, 33), "toggle_fullscreen")
        self.assertEqual(matcher.match(cas, 31), "toggle_diagnostics")
        self.assertEqual(matcher.match(cas, 37), "toggle_keyboard_capture")

        # Caps Lock active does not break local shortcuts
        self.assertEqual(matcher.match(cas | MODIFIER_CAPS_LOCK, 16), "disconnect")

        # Normal remote shortcuts must NOT be hijacked
        self.assertIsNone(matcher.match(MODIFIER_CTRL, 46))  # Ctrl+C
        self.assertIsNone(matcher.match(MODIFIER_CTRL | MODIFIER_SHIFT, 46))  # Ctrl+Shift+C
        self.assertIsNone(matcher.match(MODIFIER_CTRL | MODIFIER_ALT, 16))  # Ctrl+Alt+Q
        self.assertIsNone(matcher.match(MODIFIER_SUPER, 16))  # Super+Q
        self.assertIsNone(matcher.match(cas | MODIFIER_SUPER, 16))  # Extra Super

    def test_local_shortcut_matcher_custom_bindings(self) -> None:
        custom = LocalShortcutMatcher(
            bindings={(MODIFIER_CTRL | MODIFIER_ALT, 1): "disconnect"}
        )
        self.assertEqual(custom.match(MODIFIER_CTRL | MODIFIER_ALT, 1), "disconnect")
        self.assertIsNone(
            custom.match(MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT, 16)
        )

    def test_parse_cli_args_defaults_and_options(self) -> None:
        cfg_default = parse_cli_args([])
        self.assertIsInstance(cfg_default, ViewerConfig)
        self.assertEqual(cfg_default.lang, "en")
        self.assertIsNone(cfg_default.title)
        self.assertEqual(cfg_default.resolved_title(), "Quickmote Viewer")
        self.assertFalse(cfg_default.enable_input)
        self.assertEqual(cfg_default.input_mode, "auto-translate")
        self.assertFalse(cfg_default.self_test)

        cfg_custom = parse_cli_args(
            [
                "--lang",
                "pl",
                "--title",
                "Mac Studio",
                "--enable-input",
                "--input-mode",
                "physical",
                "--self-test",
            ]
        )
        self.assertEqual(cfg_custom.lang, "pl")
        self.assertEqual(cfg_custom.resolved_title(), "Mac Studio")
        self.assertTrue(cfg_custom.enable_input)
        self.assertEqual(cfg_custom.input_mode, "physical")
        self.assertTrue(cfg_custom.self_test)

        cfg_pl_default_title = parse_cli_args(["--lang", "pl"])
        self.assertEqual(cfg_pl_default_title.resolved_title(), "Podgląd Quickmote")

    def test_latest_frame_mailbox_drops_stale_frames(self) -> None:
        mailbox = LatestFrameMailbox()
        f1 = VideoFrame(1, 1, 1, 100, b"\x01\x02\x03\x04")
        f2 = VideoFrame(2, 1, 1, 200, b"\x05\x06\x07\x08")
        mailbox.put_frame(f1)
        mailbox.put_frame(f2)

        frame, telemetry, ended, error = mailbox.take_pending()
        self.assertEqual(frame, f2)
        self.assertIsNone(telemetry)
        self.assertFalse(ended)
        self.assertIsNone(error)
        self.assertEqual(mailbox.dropped_ui_frames, 1)

        # Second take has nothing pending
        self.assertEqual(mailbox.take_pending(), (None, None, False, None))

    def test_run_self_test_passes_offline(self) -> None:
        result = run_self_test()
        self.assertEqual(result["status"], "ok")
        self.assertGreaterEqual(result["checks_passed"], 6)


class TestLinuxViewerCliAndHelpers(unittest.TestCase):
    """Slice 5: Executable CLI --self-test, GTK4 fallback, and viewer helpers."""

    SCRIPT_PATH = Path(__file__).resolve().parent / "quickmote_linux_viewer.py"

    def test_script_is_executable_and_self_test_passes_without_gtk(self) -> None:
        self.assertTrue(self.SCRIPT_PATH.is_file())
        self.assertTrue(os.access(self.SCRIPT_PATH, os.X_OK))

        proc = subprocess.run(
            [sys.executable, str(self.SCRIPT_PATH), "--self-test"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
        self.assertGreaterEqual(len(lines), 2)
        self.assertEqual(lines[0], "SELF_TEST_OK")
        summary = json.loads(lines[1])
        self.assertEqual(summary["status"], "ok")
        self.assertGreaterEqual(summary["checks_passed"], 6)

    def test_script_self_test_accepts_all_documented_flags(self) -> None:
        proc = subprocess.run(
            [
                sys.executable,
                str(self.SCRIPT_PATH),
                "--lang",
                "pl",
                "--title",
                "Test Mac",
                "--enable-input",
                "--input-mode",
                "physical",
                "--self-test",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        self.assertIn("SELF_TEST_OK", proc.stdout)

    def test_missing_gtk_prints_apt_install_hint_and_exits_2(self) -> None:
        import quickmote_linux_viewer

        stderr = io.StringIO()
        code = quickmote_linux_viewer.load_gtk_or_report(
            importer=lambda _name: (_ for _ in ()).throw(
                ModuleNotFoundError("No module named 'gi'")
            ),
            err_stream=stderr,
        )
        self.assertEqual(code, 2)
        self.assertIn("sudo apt install python3-gi gir1.2-gtk-4.0", stderr.getvalue())

    def test_load_gtk_imports_dynamic_repository_namespaces(self) -> None:
        import quickmote_linux_viewer

        required: list[tuple[str, str]] = []
        imported: list[str] = []

        class _FakeGi:
            @staticmethod
            def require_version(ns: str, ver: str) -> None:
                required.append((ns, ver))

        sentinels = {
            "gi": _FakeGi,
            "gi.repository.Gtk": object(),
            "gi.repository.Gdk": object(),
            "gi.repository.GLib": object(),
            "gi.repository.Gio": object(),
        }

        def fake_importer(name: str) -> object:
            imported.append(name)
            return sentinels[name]

        stderr = io.StringIO()
        result = quickmote_linux_viewer.load_gtk_or_report(
            importer=fake_importer,
            err_stream=stderr,
        )
        self.assertEqual(stderr.getvalue(), "")
        self.assertEqual(required, [("Gtk", "4.0"), ("Gdk", "4.0")])
        self.assertEqual(
            imported,
            [
                "gi",
                "gi.repository.Gtk",
                "gi.repository.Gdk",
                "gi.repository.GLib",
                "gi.repository.Gio",
            ],
        )
        self.assertEqual(
            result,
            (
                sentinels["gi.repository.Gtk"],
                sentinels["gi.repository.Gdk"],
                sentinels["gi.repository.GLib"],
                sentinels["gi.repository.Gio"],
            ),
        )

    def test_unicode_codepoint_filter_keeps_polish_and_drops_controls(self) -> None:
        import quickmote_linux_viewer

        self.assertEqual(quickmote_linux_viewer.unicode_codepoint_to_char(ord("ą")), "ą")
        self.assertEqual(quickmote_linux_viewer.unicode_codepoint_to_char(ord("Ż")), "Ż")
        self.assertEqual(quickmote_linux_viewer.unicode_codepoint_to_char(ord("a")), "a")
        self.assertIsNone(quickmote_linux_viewer.unicode_codepoint_to_char(0))
        self.assertIsNone(quickmote_linux_viewer.unicode_codepoint_to_char(0x1B))  # ESC
        self.assertIsNone(quickmote_linux_viewer.unicode_codepoint_to_char(0x7F))  # DEL

    def test_diagnostics_formatter_en_and_pl(self) -> None:
        import quickmote_linux_viewer

        snap = TelemetrySnapshot.from_dict(SAMPLE_TELEMETRY_DICT)
        en_text = quickmote_linux_viewer.format_diagnostics_text(
            snap,
            Localization.for_language("en"),
            rendered_frames=120,
            input_enabled=True,
            keyboard_captured=True,
            local_input_events=42,
        )
        self.assertIn("1920 x 1080", en_text)
        self.assertIn("59.9", en_text)
        self.assertIn("h264", en_text)
        self.assertIn("vaapi", en_text)
        self.assertIn("tailscale-direct", en_text)
        self.assertIn("42", en_text)

        pl_text = quickmote_linux_viewer.format_diagnostics_text(
            snap,
            Localization.for_language("pl"),
            rendered_frames=120,
            input_enabled=True,
            keyboard_captured=False,
            local_input_events=42,
        )
        self.assertIn("Rozdzielczość", pl_text)
        self.assertIn("Akceleracja sprzętowa", pl_text)
        self.assertIn("Zwolnione", pl_text)

    def test_format_diagnostics_overlay_en_and_pl(self) -> None:
        extended = TelemetrySnapshot.from_dict(
            {
                **SAMPLE_TELEMETRY_DICT,
                "codec": "hevc",
                "encoder_backend": "nvenc-cuda",
                "encoder_hardware_accelerated": True,
                "queue_wait_p50_ms": 0.6,
                "network_dropped_frames": 1,
                "dependency_dropped_frames": 4,
                "render_skipped_frames": 2,
                "keyframe_requests": 3,
                "nack_requests_sent": 5,
                "nack_recovered_frames": 4,
                "fec_recovered_frames": 2,
                "quality_mode": "coding",
                "content_mode": "desktop",
                "passthrough_handoff": True,
                "frame_interval_p95_ms": 17.2,
                "frame_interval_p99_ms": 24.9,
                "stutter_count_100ms": 2,
            }
        )

        en_overlay = format_diagnostics_overlay(extended, "en")
        self.assertIn("Diagnostics", en_overlay)
        self.assertIn("1920 x 1080 @ 59.9 FPS", en_overlay)
        self.assertIn("Codec: hevc", en_overlay)
        self.assertIn("Encoder: nvenc-cuda (HW)", en_overlay)
        self.assertIn("Decoder: vaapi (HW)", en_overlay)
        self.assertIn("Queue wait (p50): 0.60 ms", en_overlay)
        self.assertIn("Frame interval (p95/p99): 17.2 / 24.9 ms", en_overlay)
        self.assertIn("Stutters (>100 ms): 2", en_overlay)
        self.assertIn(
            "Dropped frames: 1 (network: 1, dependency: 4, render skipped: 2)",
            en_overlay,
        )
        self.assertIn("Keyframe requests: 3", en_overlay)
        self.assertIn("Recovery (NACK ok/sent / FEC): 4/5 / 2", en_overlay)
        self.assertIn("Quality mode: coding", en_overlay)
        self.assertIn("Content mode: desktop", en_overlay)
        self.assertIn("Passthrough handoff: Yes", en_overlay)
        self.assertIn("Network path: tailscale-direct", en_overlay)

        pl_overlay = format_diagnostics_overlay(extended, "pl")
        self.assertIn("Diagnostyka", pl_overlay)
        self.assertIn("Rozdzielczość: 1920 x 1080 @ 59.9 FPS", pl_overlay)
        self.assertIn("Kodek: hevc", pl_overlay)
        self.assertIn("Enkoder: nvenc-cuda (HW)", pl_overlay)
        self.assertIn("Dekoder: vaapi (HW)", pl_overlay)
        self.assertIn("Oczekiwanie w kolejce (p50): 0.60 ms", pl_overlay)
        self.assertIn("Interwał klatek (p95/p99): 17.2 / 24.9 ms", pl_overlay)
        self.assertIn("Zacięcia (>100 ms): 2", pl_overlay)
        self.assertIn(
            "Pominięte klatki: 1 (sieć: 1, zależności: 4, pominięte w renderze: 2)",
            pl_overlay,
        )
        self.assertIn("Żądania klatek kluczowych: 3", pl_overlay)
        self.assertIn("Odzyskiwanie (NACK ok/wysł / FEC): 4/5 / 2", pl_overlay)
        self.assertIn("Tryb jakości: coding", pl_overlay)
        self.assertIn("Tryb treści: desktop", pl_overlay)
        self.assertIn("Przekazanie passthrough: Tak", pl_overlay)
        self.assertIn("Ścieżka sieciowa: tailscale-direct", pl_overlay)

        split = TelemetrySnapshot.from_dict(
            {**SAMPLE_TELEMETRY_DICT, "stutter_count_100ms": 1907, "source_pause_count_100ms": 1905}
        )
        self.assertIn("Delivery stalls / source gaps (>100 ms): 2 / 1905",
                      format_diagnostics_overlay(split, "en"))
        self.assertIn("Zacięcia transmisji / przerwy źródła (>100 ms): 2 / 1905",
                      format_diagnostics_overlay(split, "pl"))

        # Snapshot with NACK sent + FEC but without nack_recovered_frames keeps legacy label
        without_nack_ok = TelemetrySnapshot.from_dict(
            {
                **SAMPLE_TELEMETRY_DICT,
                "nack_requests_sent": 5,
                "fec_recovered_frames": 2,
            }
        )
        self.assertIn(
            "Recovery (NACK / FEC): 5 / 2",
            format_diagnostics_overlay(without_nack_ok, "en"),
        )
        self.assertIn(
            "Odzyskiwanie (NACK / FEC): 5 / 2",
            format_diagnostics_overlay(without_nack_ok, "pl"),
        )

        # Legacy snapshot without NACK/FEC counters omits the recovery line cleanly
        legacy = TelemetrySnapshot.from_dict(SAMPLE_TELEMETRY_DICT)
        self.assertNotIn("Recovery (NACK", format_diagnostics_overlay(legacy, "en"))
        self.assertNotIn("Odzyskiwanie (NACK", format_diagnostics_overlay(legacy, "pl"))

        # None snapshot renders waiting banner cleanly in both languages
        self.assertIn("Waiting for video stream...", format_diagnostics_overlay(None, "en"))
        self.assertIn("Oczekiwanie na strumień wideo...", format_diagnostics_overlay(None, "pl"))


class TestTouchpadQm3tAndUltrawideViewport(unittest.TestCase):
    def test_encode_touchpad_frame_matches_rust_qm3t_wire_layout(self) -> None:
        pkt = InputPipeEncoder.encode_touchpad_frame(
            [(0, 1000, 2000), (1, 50000, 60000)], 987654321
        )
        self.assertEqual(pkt[:4], PIPE_MAGIC_INPUT_TOUCHPAD)
        (payload_len,) = struct.unpack("!I", pkt[4:8])
        self.assertEqual(payload_len, 9 + 2 * 5)
        ts, count = struct.unpack("!QB", pkt[8:17])
        self.assertEqual(ts, 987654321)
        self.assertEqual(count, 2)
        self.assertEqual(struct.unpack("!BHH", pkt[17:22]), (0, 1000, 2000))
        self.assertEqual(struct.unpack("!BHH", pkt[22:27]), (1, 50000, 60000))

        lift = InputPipeEncoder.encode_touchpad_frame([], 42)
        self.assertEqual(len(lift), 8 + 9)
        self.assertEqual(struct.unpack("!QB", lift[8:17]), (42, 0))

        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_touchpad_frame([(0, 1, 2), (0, 3, 4)], 1)
        with self.assertRaises(InputPipeError):
            InputPipeEncoder.encode_touchpad_frame([(5, 1, 2)], 1)

    def test_touchpad_gesture_synthesizer_pinch_and_swipe(self) -> None:
        synth = TouchpadGestureSynthesizer()
        begin = synth.on_pinch("begin", 1.0)
        self.assertIsNotNone(begin)
        assert begin is not None
        self.assertEqual(len(begin), 2)
        spread_begin = begin[1][1] - begin[0][1]

        zoomed = synth.on_pinch("update", 1.5)
        assert zoomed is not None
        spread_zoomed = zoomed[1][1] - zoomed[0][1]
        self.assertGreater(spread_zoomed, spread_begin)
        self.assertEqual(synth.on_pinch("end", 1.5), [])

        swipe_start = synth.on_swipe("begin", 4, 0.0, 0.0)
        assert swipe_start is not None
        self.assertEqual(len(swipe_start), 4)
        swipe_up = synth.on_swipe("update", 4, 0.0, -80.0)
        assert swipe_up is not None
        self.assertLess(swipe_up[0][2], swipe_start[0][2])
        self.assertEqual(synth.on_swipe("end", 4, 0.0, 0.0), [])

    def test_ultrawide_viewport_crop_zones_edge_pan_and_mouse_mapping(self) -> None:
        self.assertTrue(should_auto_fit_height(3840, 1080, 1280, 800))
        self.assertTrue(should_auto_fit_height(3440, 1440, 1280, 800))
        self.assertFalse(should_auto_fit_height(1920, 1080, 1280, 800))

        vp = ViewportState(mode=VIEW_MODE_FIT_HEIGHT, pan_x=0.5)
        # 3840x1080 inside 1280x800 => scale=800/1080 => src_w=1728, centered src_x=1056
        self.assertEqual(vp.compute_crop(1280, 800, 3840, 1080), (1056, 0, 1728, 1080))
        self.assertTrue(vp.can_pan_horizontal(1280, 800, 3840, 1080))

        # Center of window maps to exact center of full ultrawide display
        self.assertEqual(
            map_view_to_normalized_viewport(640, 400, 1280, 800, 3840, 1080, vp),
            (32768, 32768),
        )

        # Left zone maps left edge of window to x=0 and right edge to 1728/3840
        vp.set_zone("left")
        self.assertEqual(vp.compute_crop(1280, 800, 3840, 1080), (0, 0, 1728, 1080))
        self.assertEqual(
            map_view_to_normalized_viewport(0, 0, 1280, 800, 3840, 1080, vp),
            (0, 0),
        )

        # Right zone maps right edge of window to x=65535
        vp.set_zone("right")
        self.assertEqual(vp.compute_crop(1280, 800, 3840, 1080), (2112, 0, 1728, 1080))
        self.assertEqual(
            map_view_to_normalized_viewport(1280, 800, 1280, 800, 3840, 1080, vp),
            (65535, 65535),
        )

        # Edge panning near left edge moves pan_x left; middle does nothing
        self.assertTrue(vp.edge_pan_step(10.0, 1280.0, 0.1))
        self.assertLess(vp.pan_x, 1.0)
        self.assertFalse(vp.edge_pan_step(640.0, 1280.0, 0.1))

        # Zero-copy BGRA slice bounds
        start, length, stride = bgra_viewport_slice_bounds(3840, 1080, 1056, 0, 1728, 1080)
        self.assertEqual(start, 1056 * 4)
        self.assertEqual(stride, 3840 * 4)
        self.assertEqual(length, (1079 * 3840 + 1056 + 1728) * 4 - 1056 * 4)

        # Toggle back to Fit returns full frame
        self.assertEqual(vp.toggle_mode(), VIEW_MODE_FIT)
        self.assertEqual(vp.compute_crop(1280, 800, 3840, 1080), (0, 0, 3840, 1080))

    def test_view_mode_shortcuts_and_en_pl_labels(self) -> None:
        matcher = LocalShortcutMatcher()
        self.assertEqual(
            matcher.match(viewer_core.DEFAULT_SHORTCUT_MODIFIERS, viewer_core.EVDEV_KEY_Z),
            "toggle_view_mode",
        )
        self.assertEqual(
            matcher.match(viewer_core.DEFAULT_SHORTCUT_MODIFIERS, viewer_core.EVDEV_KEY_1),
            "pan_zone_left",
        )
        self.assertEqual(
            matcher.match(viewer_core.DEFAULT_SHORTCUT_MODIFIERS, viewer_core.EVDEV_KEY_2),
            "pan_zone_center",
        )
        self.assertEqual(
            matcher.match(viewer_core.DEFAULT_SHORTCUT_MODIFIERS, viewer_core.EVDEV_KEY_3),
            "pan_zone_right",
        )
        en = Localization.for_language("en")
        pl = Localization.for_language("pl")
        self.assertEqual(en.fit_height, "Fit Height")
        self.assertEqual(pl.fit_height, "Pełna wysokość")
        self.assertEqual(pl.zone_center, "Środek")

    def test_cli_hide_local_cursor_flag_and_evdev_touchpad_tracker(self) -> None:
        cfg_default = parse_cli_args(["--enable-input"])
        self.assertFalse(cfg_default.hide_local_cursor)
        cfg_hidden = parse_cli_args(["--enable-input", "--hide-local-cursor"])
        self.assertTrue(cfg_hidden.hide_local_cursor)

        import evdev_touchpad as ev

        # 1. Zero-race proxy mode (evdev -> uinput clone)
        tracker = ev.EvdevTouchpadTracker(
            min_x=0, max_x=1000, min_y=0, max_y=500, proxy_mode=True
        )
        grab, proxy_ev, lift = tracker.set_active(True)
        self.assertIs(grab, True)
        self.assertEqual(proxy_ev, [])
        self.assertIsNone(lift)
        self.assertTrue(tracker.is_grabbed)

        # 2 fingers forward verbatim to uinput proxy and emit no QM3T swipe
        for slot, x in ((0, 300), (1, 700)):
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, slot + 10)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 250)
        grab, proxy_ev, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIsNone(grab)
        self.assertTrue(len(proxy_ev) > 0 and proxy_ev[-1] == (ev.EV_SYN, ev.SYN_REPORT, 0))
        self.assertIsNone(contacts)

        # 3rd finger touches -> cleanly lifts slots 0 & 1 on proxy, swallows 3-finger frame,
        # and emits normalized 3-finger QM3T contacts to macOS
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 2)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 12)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, 500)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 250)
        grab, proxy_ev, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIsNone(grab)
        self.assertTrue(tracker.is_swallowing)
        # Proxy must cancel active slots via MT_TOOL_PALM before lifting (prevents
        # spurious libinput 2-finger tap right-click) and NEVER forward slot 2.
        self.assertIn((ev.EV_ABS, ev.ABS_MT_TOOL_TYPE, ev.MT_TOOL_PALM), proxy_ev)
        self.assertIn((ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1), proxy_ev)
        self.assertLess(
            proxy_ev.index((ev.EV_ABS, ev.ABS_MT_TOOL_TYPE, ev.MT_TOOL_PALM)),
            proxy_ev.index((ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)),
        )
        self.assertNotIn((ev.EV_ABS, ev.ABS_MT_SLOT, 2), proxy_ev)
        assert contacts is not None
        self.assertEqual(len(contacts), 3)
        self.assertEqual(contacts[2][1], 32768)
        self.assertEqual(contacts[2][2], 32768)

        # Trailing lift (3 -> 1 -> 0) stays swallowed from proxy (no cursor jump)
        for slot in (1, 2):
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
        _, proxy_ev, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertEqual(proxy_ev, [])
        self.assertEqual(contacts, [])
        self.assertTrue(tracker.is_swallowing)

        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 0)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
        _, proxy_ev, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertEqual(proxy_ev, [])
        self.assertIsNone(contacts)
        self.assertFalse(tracker.is_swallowing)

        # Focus loss releases EVIOCGRAB immediately
        grab, _, _ = tracker.set_active(False)
        self.assertIs(grab, False)
        self.assertFalse(tracker.is_grabbed)


if __name__ == "__main__":
    unittest.main()
