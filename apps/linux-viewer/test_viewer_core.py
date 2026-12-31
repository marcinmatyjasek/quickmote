"""Unit tests for Quickmote Linux viewer core protocol, input, and UI logic."""

from __future__ import annotations

import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import threading
import time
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
    build_audio_playback_caps,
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
    """Slice 2: Big-endian QM3P and QM3I wire framing matching quickmote-cli."""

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
        self.assertEqual(en.mute_audio, "Mute Audio")
        self.assertEqual(en.unmute_audio, "Unmute Audio")
        self.assertEqual(pl.mute_audio, "Wycisz dźwięk")
        self.assertEqual(pl.unmute_audio, "Włącz dźwięk")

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

    def test_video_hit_test_excludes_bars_but_clamps_drag_releases(self) -> None:
        viewport = ViewportState()
        for w, h, x, y, edge in (
            (1280, 720, 63, 360, (0, 32768)),
            (1280, 720, 1216, 360, (65535, 32768)),
            (960, 720, 480, 59, (32768, 0)),
            (960, 720, 480, 660, (32768, 65535)),
        ):
            args = x, y, w, h, 1920, 1200, viewport
            with self.subTest(view=(w, h), pointer=(x, y)):
                self.assertIsNone(map_view_to_normalized_viewport(*args, clamp_to_edges=False))
                self.assertEqual(map_view_to_normalized_viewport(*args), edge)
        self.assertEqual(
            map_view_to_normalized_viewport(
                64, 0, 1280, 720, 1920, 1200, viewport, clamp_to_edges=False
            ),
            (0, 0),
        )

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


def make_qm2h_packet(
    sequence: int,
    width: int,
    height: int,
    flags: int,
    capture_us: int,
    encode_us: int,
    au_payload: bytes,
) -> bytes:
    subheader = struct.pack(
        "!QIIIQQ", sequence, width, height, flags, capture_us, encode_us
    )
    payload = subheader + au_payload
    return b"QM2H" + struct.pack("!I", len(payload)) + payload


class TestQm2hPassthroughAndNv12Core(unittest.TestCase):
    """Phase 1: QM2H wire decoding, DecodedNv12Frame, mailbox, Gst selector, async InputPipeWriter."""

    def test_qm2h_constants_match_rust_sink_rs(self) -> None:
        self.assertEqual(viewer_core.PIPE_MAGIC_H264, b"QM2H")
        self.assertEqual(viewer_core.PIPE_H264_SUBHEADER_BYTES, 36)
        self.assertEqual(viewer_core.PIPE_H264_FLAG_KEYFRAME, 0x01)
        self.assertEqual(viewer_core.PIPE_H264_FLAG_HEVC, 0x02)
        self.assertEqual(viewer_core.PIPE_MAX_H264_PAYLOAD_BYTES, 16 * 1024 * 1024)

    def test_decode_qm2h_h264_keyframe_delta_and_hevc_chunked_and_stream(self) -> None:
        h264_idr = b"\x00\x00\x00\x01\x67\x64\x00\x1f\x00\x00\x00\x01\x65\x88\x84"
        h264_delta = b"\x00\x00\x00\x01\x41\x9a\x22\x11"
        hevc_idr = b"\x00\x00\x00\x01\x40\x01\x0c\x01\x00\x00\x00\x01\x26\x01\xaf"

        wire = (
            make_qm2h_packet(
                10,
                1920,
                1080,
                viewer_core.PIPE_H264_FLAG_KEYFRAME,
                1_250,
                3_400,
                h264_idr,
            )
            + make_qm2h_packet(11, 1920, 1080, 0, 1_100, 2_100, h264_delta)
            + make_qm2h_packet(
                12,
                5120,
                1440,
                viewer_core.PIPE_H264_FLAG_KEYFRAME | viewer_core.PIPE_H264_FLAG_HEVC,
                2_000,
                4_500,
                hevc_idr,
            )
            + make_qm2e_packet()
        )

        # 1. Incremental chunked decoding via push()
        decoder = PipeProtocolDecoder()
        packets = []
        for idx in range(0, len(wire), 5):
            packets.extend(decoder.push(wire[idx : idx + 5]))

        self.assertFalse(decoder.has_pending_bytes())
        self.assertEqual(len(packets), 4)

        p0, p1, p2, p3 = packets
        self.assertIsInstance(p0, viewer_core.EncodedVideoFrame)
        self.assertEqual(p0.sequence, 10)
        self.assertEqual(p0.width, 1920)
        self.assertEqual(p0.height, 1080)
        self.assertTrue(p0.is_keyframe)
        self.assertFalse(p0.is_hevc)
        self.assertEqual(p0.capture_us, 1_250)
        self.assertEqual(p0.encode_us, 3_400)
        self.assertEqual(p0.payload, h264_idr)
        self.assertEqual(p0.kind, "encoded_frame")

        self.assertIsInstance(p1, viewer_core.EncodedVideoFrame)
        self.assertEqual(p1.sequence, 11)
        self.assertFalse(p1.is_keyframe)
        self.assertFalse(p1.is_hevc)
        self.assertEqual(p1.payload, h264_delta)

        self.assertIsInstance(p2, viewer_core.EncodedVideoFrame)
        self.assertEqual(p2.sequence, 12)
        self.assertEqual((p2.width, p2.height), (5120, 1440))
        self.assertTrue(p2.is_keyframe)
        self.assertTrue(p2.is_hevc)
        self.assertEqual(p2.capture_us, 2_000)
        self.assertEqual(p2.encode_us, 4_500)
        self.assertEqual(p2.payload, hevc_idr)

        self.assertIsInstance(p3, EndOfStream)

        # 2. Stream decoding via read_next_packet()
        stream = io.BytesIO(wire)
        self.assertEqual(PipeProtocolDecoder.read_next_packet(stream), p0)
        self.assertEqual(PipeProtocolDecoder.read_next_packet(stream), p1)
        self.assertEqual(PipeProtocolDecoder.read_next_packet(stream), p2)
        self.assertEqual(PipeProtocolDecoder.read_next_packet(stream), p3)
        self.assertIsNone(PipeProtocolDecoder.read_next_packet(stream))

    def test_qm2h_rejects_empty_undersized_oversized_and_zero_dimension_packets(
        self,
    ) -> None:
        # Smaller than 36-byte subheader
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(b"QM2H" + struct.pack("!I", 35))

        # Exact 36-byte subheader with empty Annex-B payload
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(make_qm2h_packet(1, 1920, 1080, 1, 10, 20, b""))

        # Oversized (> 16 MiB) rejected immediately on header
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(
                b"QM2H" + struct.pack("!I", viewer_core.PIPE_MAX_H264_PAYLOAD_BYTES + 1)
            )

        # Zero dimensions rejected
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(
                make_qm2h_packet(1, 0, 1080, 1, 10, 20, b"\x00\x00\x00\x01\x65")
            )
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder().push(
                make_qm2h_packet(1, 1920, 0, 1, 10, 20, b"\x00\x00\x00\x01\x65")
            )

        # Truncated payload in stream
        truncated = make_qm2h_packet(1, 320, 240, 1, 10, 20, b"\x00\x00\x00\x01\x65")[:-2]
        with self.assertRaises(PipeProtocolError):
            PipeProtocolDecoder.read_next_packet(io.BytesIO(truncated))

    def test_decoded_nv12_frame_and_mailbox_mixed_bgra_nv12(self) -> None:
        nv12_data = bytes(304 * 200 + 304 * 100)
        nv12 = viewer_core.DecodedNv12Frame(
            sequence=5,
            width=302,
            height=200,
            y_stride=304,
            uv_stride=304,
            uv_offset=304 * 200,
            data=nv12_data,
        )
        self.assertEqual(nv12.kind, "nv12_frame")
        self.assertEqual((nv12.width, nv12.height), (302, 200))
        self.assertEqual((nv12.y_stride, nv12.uv_stride, nv12.uv_offset), (304, 304, 60800))

        bgra = VideoFrame(sequence=4, width=2, height=2, capture_to_decode_us=50, bgra=bytes(16))

        mailbox = LatestFrameMailbox()
        mailbox.put_frame(bgra)
        mailbox.put_frame(nv12)
        self.assertEqual(mailbox.dropped_ui_frames, 1)

        frame, telemetry, ended, error = mailbox.take_pending()
        self.assertEqual(frame, nv12)
        self.assertIsNone(telemetry)
        self.assertFalse(ended)
        self.assertIsNone(error)

        # NV12 even-aligned viewport crop helper
        crop_w, crop_h, y_off, uv_off = viewer_core.nv12_viewport_crop(
            nv12, src_x=41, src_y=11, src_w=121, src_h=101
        )
        self.assertEqual((crop_w, crop_h), (120, 100))
        self.assertEqual(y_off, 10 * 304 + 40)
        self.assertEqual(uv_off, 60800 + 5 * 304 + 40)

    def test_select_gst_decoder_spec_priority_and_missing_elements(self) -> None:
        base_h264 = {"appsrc", "appsink", "h264parse", "cudadownload", "videoconvert"}
        base_hevc = {"appsrc", "appsink", "h265parse", "cudadownload", "videoconvert"}

        # 1. NVDEC preferred over VA-API, Vulkan, and libav
        spec = viewer_core.select_gst_decoder_spec(
            "h264",
            base_h264 | {"nvh264dec", "vah264dec", "vulkanh264dec", "avdec_h264"},
        )
        self.assertIsNotNone(spec)
        assert spec is not None
        self.assertEqual(spec.codec, "h264")
        self.assertEqual(spec.parser, "h264parse")
        self.assertEqual(spec.decoder, "nvh264dec")
        self.assertTrue(spec.hardware_accelerated)
        self.assertTrue(spec.needs_cuda_download)
        self.assertEqual(spec.decoder_props["max-display-delay"], 0)
        self.assertIs(spec.decoder_props["discard-corrupted-frames"], True)
        self.assertEqual(spec.decoder_props["max-errors"], -1)

        # HEVC NVDEC
        spec_hevc = viewer_core.select_gst_decoder_spec(
            "hevc",
            base_hevc | {"nvh265dec", "vah265dec", "vulkanh265dec", "avdec_h265"},
        )
        self.assertIsNotNone(spec_hevc)
        assert spec_hevc is not None
        self.assertEqual(spec_hevc.codec, "hevc")
        self.assertEqual(spec_hevc.parser, "h265parse")
        self.assertEqual(spec_hevc.decoder, "nvh265dec")
        self.assertTrue(spec_hevc.needs_cuda_download)
        self.assertEqual(spec_hevc.decoder_props["max-display-delay"], 0)
        self.assertIs(spec_hevc.decoder_props["discard-corrupted-frames"], True)
        self.assertEqual(spec_hevc.decoder_props["max-errors"], -1)

        # 2. VA-API next when NVDEC absent
        spec_va = viewer_core.select_gst_decoder_spec(
            "h264", base_h264 | {"vah264dec", "vulkanh264dec", "avdec_h264"}
        )
        assert spec_va is not None
        self.assertEqual(spec_va.decoder, "vah264dec")
        self.assertTrue(spec_va.hardware_accelerated)
        self.assertFalse(spec_va.needs_cuda_download)

        spec_va_hevc = viewer_core.select_gst_decoder_spec(
            "hevc", base_hevc | {"vah265dec", "vulkanh265dec", "avdec_h265"}
        )
        assert spec_va_hevc is not None
        self.assertEqual(spec_va_hevc.decoder, "vah265dec")

        # 3. Vulkan next when NVDEC and VA-API absent
        spec_vk = viewer_core.select_gst_decoder_spec(
            "h264", base_h264 | {"vulkanh264dec", "avdec_h264"}
        )
        assert spec_vk is not None
        self.assertEqual(spec_vk.decoder, "vulkanh264dec")
        self.assertTrue(spec_vk.hardware_accelerated)

        spec_vk_hevc = viewer_core.select_gst_decoder_spec(
            "hevc", base_hevc | {"vulkanh265dec", "avdec_h265"}
        )
        assert spec_vk_hevc is not None
        self.assertEqual(spec_vk_hevc.decoder, "vulkanh265dec")

        # 4. Software libav fallback with max-threads=1
        spec_sw = viewer_core.select_gst_decoder_spec("h264", base_h264 | {"avdec_h264"})
        assert spec_sw is not None
        self.assertEqual(spec_sw.decoder, "avdec_h264")
        self.assertFalse(spec_sw.hardware_accelerated)
        self.assertEqual(spec_sw.decoder_props["max-threads"], 1)

        spec_sw_hevc = viewer_core.select_gst_decoder_spec(
            "hevc", base_hevc | {"avdec_h265"}
        )
        assert spec_sw_hevc is not None
        self.assertEqual(spec_sw_hevc.decoder, "avdec_h265")
        self.assertFalse(spec_sw_hevc.hardware_accelerated)
        self.assertEqual(spec_sw_hevc.decoder_props["max-threads"], 1)

        # 5. Missing appsrc, parser, decoder, or unknown codec -> None
        self.assertIsNone(
            viewer_core.select_gst_decoder_spec("h264", {"h264parse", "nvh264dec"})
        )
        self.assertIsNone(
            viewer_core.select_gst_decoder_spec("h264", {"appsrc", "nvh264dec"})
        )
        self.assertIsNone(
            viewer_core.select_gst_decoder_spec("h264", {"appsrc", "h264parse"})
        )
        self.assertIsNone(
            viewer_core.select_gst_decoder_spec("vp9", base_h264 | {"nvh264dec"})
        )

    def test_async_input_pipe_writer_coalesces_qm3p_preserves_order_and_never_blocks(
        self,
    ) -> None:
        first_write_started = threading.Event()
        release_first_write = threading.Event()
        chunks: list[bytes] = []

        class _GatedStream:
            def __init__(self) -> None:
                self._first = True

            def write(self, data: bytes) -> int:
                if self._first:
                    self._first = False
                    first_write_started.set()
                    release_first_write.wait(timeout=2.0)
                chunks.append(bytes(data))
                return len(data)

            def flush(self) -> None:
                return None

        writer = viewer_core.InputPipeWriter(_GatedStream())  # type: ignore[arg-type]
        try:
            p0 = InputPipeEncoder.encode_pointer(100, 100, 1)
            p1 = InputPipeEncoder.encode_pointer(200, 200, 2)
            p2 = InputPipeEncoder.encode_pointer(300, 300, 3)
            p3 = InputPipeEncoder.encode_pointer(400, 400, 4)
            click = InputPipeEncoder.encode_mouse_button("left", "pressed", 400, 400, 5)
            p4 = InputPipeEncoder.encode_pointer(500, 500, 6)
            p5 = InputPipeEncoder.encode_pointer(600, 600, 7)
            touch = InputPipeEncoder.encode_touchpad_frame([(0, 1000, 2000)], 8)

            # Enqueue p0 and wait until the background thread starts writing it
            self.assertTrue(writer.write_packet(p0))
            self.assertTrue(first_write_started.wait(timeout=1.0))

            # While background thread is blocked in write(), caller enqueues burst without blocking
            t0 = time.monotonic()
            for pkt in (p1, p2, p3, click, p4, p5, touch):
                self.assertTrue(writer.write_packet(pkt))
            elapsed_ms = (time.monotonic() - t0) * 1000.0
            self.assertLess(elapsed_ms, 50.0)

            release_first_write.set()
            self.assertTrue(writer.flush(timeout=2.0))
        finally:
            release_first_write.set()
            writer.close(timeout=2.0)

        # Verify exact wire output: p0, p3 (p1 & p2 coalesced), click, p5 (p4 coalesced), touch
        expected = p0 + p3 + click + p5 + touch
        self.assertEqual(b"".join(chunks), expected)
        self.assertEqual(writer.events_sent, 5)
        self.assertEqual(writer.coalesced_pointers, 3)

    def test_async_input_pipe_writer_handles_broken_pipe_cleanly(self) -> None:
        class _BrokenStream:
            def write(self, _data: bytes) -> int:
                raise BrokenPipeError("pipe closed")

            def flush(self) -> None:
                return None

        writer = viewer_core.InputPipeWriter(_BrokenStream())  # type: ignore[arg-type]
        try:
            writer.write_packet(InputPipeEncoder.encode_release_all(1))
            writer.flush(timeout=2.0)
            self.assertTrue(writer.is_closed)
            self.assertFalse(writer.write_packet(InputPipeEncoder.encode_release_all(2)))
        finally:
            writer.close(timeout=2.0)

    def test_viewer_core_has_zero_gi_gtk_or_gst_imports(self) -> None:
        import ast

        core_path = Path(__file__).resolve().parent / "viewer_core.py"
        tree = ast.parse(core_path.read_text(encoding="utf-8"))
        imported_roots: set[str] = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    imported_roots.add(alias.name.split(".")[0])
            elif isinstance(node, ast.ImportFrom) and node.module:
                imported_roots.add(node.module.split(".")[0])

        self.assertNotIn("gi", imported_roots)
        self.assertNotIn("Gtk", imported_roots)
        self.assertNotIn("Gdk", imported_roots)
        self.assertNotIn("Gst", imported_roots)

    def test_linux_viewer_exports_async_input_pipe_writer_and_gst_decoder(self) -> None:
        import quickmote_linux_viewer

        self.assertIs(quickmote_linux_viewer.InputPipeWriter, viewer_core.InputPipeWriter)
        # GstHardwareDecoder drops non-keyframe deltas before first keyframe without importing GI
        dec = quickmote_linux_viewer.GstHardwareDecoder()
        delta = viewer_core.EncodedVideoFrame(
            sequence=1,
            width=1920,
            height=1080,
            is_keyframe=False,
            is_hevc=False,
            capture_us=100,
            encode_us=200,
            payload=b"\x00\x00\x00\x01\x41\x9a",
        )
        self.assertIsNone(dec.decode(delta))
        self.assertTrue(dec.awaiting_keyframe)
        self.assertIsNone(dec.active_codec)
        dec.close()


class _FakeGstBus:
    def __init__(self, pop_fn) -> None:
        self._pop_fn = pop_fn

    def pop_filtered(self, mask: int):
        return self._pop_fn(mask)


class _FakeGstStructure:
    def __init__(self, width: int, height: int, colorimetry: str | None = "bt709") -> None:
        self._width = width
        self._height = height
        self._colorimetry = colorimetry

    def get_int(self, name: str) -> tuple[bool, int]:
        if name == "width":
            return (True, self._width)
        if name == "height":
            return (True, self._height)
        return (False, 0)

    def get_string(self, name: str) -> str | None:
        if name == "colorimetry":
            return self._colorimetry
        return None


class _FakeGstCaps:
    def __init__(self, width: int, height: int, colorimetry: str | None = "bt709") -> None:
        self._s = _FakeGstStructure(width, height, colorimetry)

    def get_structure(self, idx: int) -> _FakeGstStructure:
        return self._s


class _FakeMapInfo:
    def __init__(self, data: bytes) -> None:
        self.data = data


class _FakeGstBuffer:
    def __init__(self, data: bytes) -> None:
        self._data = data

    def map(self, _flags: int) -> tuple[bool, _FakeMapInfo]:
        return (True, _FakeMapInfo(self._data))

    def unmap(self, _info: _FakeMapInfo) -> None:
        return None


class _FakeGstSample:
    def __init__(
        self, width: int, height: int, data: bytes, colorimetry: str | None = "bt709"
    ) -> None:
        self._caps = _FakeGstCaps(width, height, colorimetry)
        self._buf = _FakeGstBuffer(data)

    def get_caps(self) -> _FakeGstCaps:
        return self._caps

    def get_buffer(self) -> _FakeGstBuffer:
        return self._buf


def _make_fake_gst(
    available_elements: set[str],
    on_push=None,
    on_pull=None,
    on_bus_pop=None,
    fail_play_decoders: set[str] | None = None,
):
    """Builds a minimal fake GStreamer module for deterministic GstHardwareDecoder tests."""
    fail_play = fail_play_decoders or set()
    state_log: list[tuple[str, str]] = []

    class _FakeElement:
        def __init__(self, factory_name: str, name: str) -> None:
            self.factory_name = factory_name
            self.name = name
            self.props: dict[str, object] = {}
            self.pipeline_decoder: str = ""

        def set_property(self, key: str, value: object) -> None:
            self.props[key] = value

        def find_property(self, _key: str) -> object:
            return object()

        def link(self, _other: object) -> bool:
            return True

        def emit(self, signal: str, arg: object):
            if signal == "push-buffer":
                if on_push is not None:
                    return on_push(self.pipeline_decoder, arg)
                return _FakeGst.FlowReturn.OK
            if signal == "try-pull-sample":
                if on_pull is not None:
                    return on_pull(self.pipeline_decoder, arg)
                return None
            return None

    class _FakePipeline:
        def __init__(self, name: str) -> None:
            self.name = name
            self.elements: list[_FakeElement] = []
            self.decoder_name = ""

        def add(self, el: _FakeElement) -> None:
            self.elements.append(el)
            if el.name == "decoder":
                self.decoder_name = el.factory_name
            for e in self.elements:
                e.pipeline_decoder = self.decoder_name

        def set_state(self, state: str) -> str:
            state_log.append((self.decoder_name, state))
            if state == _FakeGst.State.PLAYING and self.decoder_name in fail_play:
                return _FakeGst.StateChangeReturn.FAILURE
            return _FakeGst.StateChangeReturn.SUCCESS

        def get_bus(self) -> _FakeGstBus:
            def _pop(mask: int):
                if on_bus_pop is not None:
                    return on_bus_pop(self.decoder_name, mask)
                return None

            return _FakeGstBus(_pop)

    class _FakeGst:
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
            def find(name: str):
                return name if name in available_elements else None

            @staticmethod
            def make(factory_name: str, name: str):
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
        def init(_argv) -> None:
            return None

    return _FakeGst


class TestReviewFixesLinuxViewer(unittest.TestCase):
    """Regression tests for Linux viewer review findings (#1, #3, #4, #9)."""

    def test_parse_gst_colorimetry_presets_and_colon_tuples(self) -> None:
        # Defaults to BT.709 narrow
        self.assertEqual(viewer_core.parse_gst_colorimetry(None), (1, 1, 1, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry(""), (1, 1, 1, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("bt709"), (1, 1, 1, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("BT709"), (1, 1, 1, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("unknown"), (1, 1, 1, False))

        # BT.601 / SMPTE 170M narrow (matrix=6)
        self.assertEqual(viewer_core.parse_gst_colorimetry("bt601"), (6, 6, 6, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("smpte170m"), (6, 6, 6, False))

        # Full-range named aliases and sRGB
        self.assertEqual(viewer_core.parse_gst_colorimetry("bt709-full"), (1, 1, 1, True))
        self.assertEqual(viewer_core.parse_gst_colorimetry("bt601-full"), (6, 6, 6, True))
        self.assertEqual(viewer_core.parse_gst_colorimetry("srgb"), (1, 13, 1, True))
        self.assertEqual(viewer_core.parse_gst_colorimetry("bt2020"), (9, 14, 9, False))

        # GStreamer 4-field colon format: range:matrix:transfer:primaries
        # 2=narrow(16-235), 1=full(0-255); matrix 3=BT709(1), 4=BT601(6), 6=BT2020(9)
        self.assertEqual(viewer_core.parse_gst_colorimetry("2:3:5:1"), (1, 1, 1, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("1:3:5:1"), (1, 1, 1, True))
        self.assertEqual(viewer_core.parse_gst_colorimetry("2:4:16:4"), (6, 6, 6, False))
        self.assertEqual(viewer_core.parse_gst_colorimetry("1:4:7:1"), (1, 13, 6, True))
        self.assertEqual(viewer_core.parse_gst_colorimetry("2:4:5:4"), (6, 1, 6, False))

    def test_gdk_supports_nv12_requires_cicp_params(self) -> None:
        import quickmote_linux_viewer

        class _OldGdk:
            class MemoryTextureBuilder:
                pass

            class MemoryFormat:
                G8_B8R8_420 = 1

        class _ModernGdk(_OldGdk):
            class CicpParams:
                pass

            class CicpRange:
                NARROW = 0
                FULL = 1

        self.assertFalse(quickmote_linux_viewer.gdk_supports_nv12(_OldGdk))
        self.assertTrue(quickmote_linux_viewer.gdk_supports_nv12(_ModernGdk))

    def test_build_nv12_color_state_caches_and_falls_back_on_error(self) -> None:
        import quickmote_linux_viewer

        created: list[tuple[int, int, int, int]] = []

        class _FakeCicp:
            def __init__(self) -> None:
                self.p = 0
                self.t = 0
                self.m = 0
                self.r = 0

            @classmethod
            def new(cls) -> _FakeCicp:
                return cls()

            def set_color_primaries(self, v: int) -> None:
                self.p = v

            def set_transfer_function(self, v: int) -> None:
                self.t = v

            def set_matrix_coefficients(self, v: int) -> None:
                self.m = v

            def set_range(self, v: int) -> None:
                self.r = v

            def build_color_state(self):
                if self.m == 9:
                    raise RuntimeError("unsupported bt2020")
                key = (self.p, self.t, self.m, self.r)
                created.append(key)
                return ("ColorState", key)

        class _FakeGdk:
            CicpParams = _FakeCicp

            class CicpRange:
                NARROW = 0
                FULL = 1

        cache: dict[tuple[int, int, int, bool], object] = {}
        cs1 = quickmote_linux_viewer.build_nv12_color_state(_FakeGdk, "bt709", cache=cache)
        cs2 = quickmote_linux_viewer.build_nv12_color_state(_FakeGdk, None, cache=cache)
        self.assertEqual(cs1, cs2)
        self.assertEqual(created, [(1, 1, 1, 0)])

        cs_601 = quickmote_linux_viewer.build_nv12_color_state(_FakeGdk, "bt601", cache=cache)
        self.assertEqual(cs_601, ("ColorState", (6, 6, 6, 0)))

        # Unsupported colorimetry falls back to cached BT.709 narrow without raising
        cs_fallback = quickmote_linux_viewer.build_nv12_color_state(
            _FakeGdk, "bt2020", cache=cache
        )
        self.assertEqual(cs_fallback, ("ColorState", (1, 1, 1, 0)))

    def test_live_gtk4_nv12_builder_renders_true_black_and_white_pixels(self) -> None:
        import quickmote_linux_viewer

        try:
            import gi

            gi.require_version("Gdk", "4.0")
            from gi.repository import Gdk, GLib
        except Exception as exc:
            self.skipTest(f"GTK4/GDK4 not available: {exc}")

        if not quickmote_linux_viewer.gdk_supports_nv12(Gdk):
            self.skipTest("GTK4 build does not support NV12 + CicpParams")

        w, h = 4, 4
        cache: dict[tuple[int, int, int, bool], object] = {}

        def _render_pixel(y_val: int, u_val: int, v_val: int, y_offset: int = 0) -> tuple[int, ...]:
            pad = bytes([77]) * y_offset
            y_plane = bytes([y_val]) * (w * h)
            uv_plane = bytes([u_val, v_val]) * ((w // 2) * (h // 2))
            data = pad + y_plane + uv_plane
            frame = viewer_core.DecodedNv12Frame(
                sequence=1,
                width=w,
                height=h,
                y_stride=w,
                uv_stride=w,
                uv_offset=y_offset + w * h,
                data=data,
                y_offset=y_offset,
                colorimetry="bt709",
            )
            crop_w, crop_h, y_off, uv_off = viewer_core.nv12_viewport_crop(frame, 0, 0, w, h)
            tex = quickmote_linux_viewer.build_nv12_texture(
                Gdk,
                frame,
                GLib.Bytes.new(frame.data),
                crop_w,
                crop_h,
                y_off,
                uv_off,
                color_state_cache=cache,
            )
            dl = Gdk.TextureDownloader.new(tex)
            dl.set_format(Gdk.MemoryFormat.R8G8B8A8)
            raw, _stride = dl.download_bytes()
            return tuple(raw.get_data()[:4])

        # Limited-range BT.709 black (Y=16, U=128, V=128) -> (0, 0, 0, 255), NOT purple
        self.assertEqual(_render_pixel(16, 128, 128), (0, 0, 0, 255))
        # Limited-range BT.709 white (Y=235, U=128, V=128) -> (255, 255, 255, 255), NOT green
        self.assertEqual(_render_pixel(235, 128, 128), (255, 255, 255, 255))
        # Non-zero plane 0 offset renders true white too
        self.assertEqual(_render_pixel(235, 128, 128, y_offset=64), (255, 255, 255, 255))

    def test_gst_hardware_decoder_close_is_thread_safe_and_blocks_subsequent_decode(
        self,
    ) -> None:
        import quickmote_linux_viewer

        pull_entered = threading.Event()
        allow_pull_finish = threading.Event()
        w, h = 4, 4
        nv12_bytes = bytes([16] * (w * h) + [128] * (w * (h // 2)))

        def on_pull(_dec: str, timeout_ns: int):
            if timeout_ns == 0:
                return None
            pull_entered.set()
            allow_pull_finish.wait(timeout=2.0)
            return _FakeGstSample(w, h, nv12_bytes)

        fake_gst = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "nvh264dec"},
            on_pull=on_pull,
        )
        decoder = quickmote_linux_viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst
        )
        kf = viewer_core.EncodedVideoFrame(
            sequence=1,
            width=w,
            height=h,
            is_keyframe=True,
            is_hevc=False,
            capture_us=10,
            encode_us=20,
            payload=b"\x00\x00\x00\x01\x65\x88",
        )

        decode_result: list[object] = []
        decode_exc: list[BaseException] = []

        def run_decode() -> None:
            try:
                decode_result.append(decoder.decode(kf))
            except BaseException as exc:
                decode_exc.append(exc)

        t_decode = threading.Thread(target=run_decode)
        t_decode.start()
        self.assertTrue(pull_entered.wait(timeout=1.0))

        # Call close() concurrently from another thread while decode() holds the lock
        close_done = threading.Event()

        def run_close() -> None:
            decoder.close()
            close_done.set()

        t_close = threading.Thread(target=run_close)
        t_close.start()
        # close() must block on the decoder lock until decode() finishes
        self.assertFalse(close_done.wait(timeout=0.05))
        allow_pull_finish.set()

        t_decode.join(timeout=2.0)
        t_close.join(timeout=2.0)
        self.assertTrue(close_done.is_set())
        self.assertEqual(decode_exc, [])
        self.assertEqual(len(decode_result), 1)
        self.assertIsInstance(decode_result[0], viewer_core.DecodedNv12Frame)
        self.assertEqual(decode_result[0].colorimetry, "bt709")

        # After close(), subsequent decode() calls must immediately return None
        self.assertIsNone(decoder.decode(kf))
        self.assertIsNone(decoder.active_codec)

    def test_gst_hardware_decoder_recovers_after_bad_keyframe_timeout_or_bus_error(
        self,
    ) -> None:
        import quickmote_linux_viewer

        w, h = 4, 4
        nv12_bytes = bytes([235] * (w * h) + [128] * (w * (h // 2)))
        bad_payload = b"\x00\x00\x00\x01\x65BAD"
        good_payload = b"\x00\x00\x00\x01\x65GOOD"

        # Case A: First keyframe times out (returns None, no bus error) on all decoders.
        # Timeout must NOT blacklist nvh264dec; next valid keyframe recovers on nvh264dec.
        last_pushed: dict[str, bytes] = {}

        def on_push_a(dec: str, payload: bytes):
            last_pushed[dec] = payload
            return fake_gst_a.FlowReturn.OK

        def on_pull_a(dec: str, timeout_ns: int):
            if timeout_ns == 0:
                return None
            if last_pushed.get(dec) == good_payload:
                return _FakeGstSample(w, h, nv12_bytes, colorimetry="bt601")
            return None

        fake_gst_a = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "nvh264dec", "avdec_h264", "videoconvert"},
            on_push=on_push_a,
            on_pull=on_pull_a,
        )
        dec_a = quickmote_linux_viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst_a
        )
        bad_kf = viewer_core.EncodedVideoFrame(1, w, h, True, False, 10, 20, bad_payload)
        good_kf = viewer_core.EncodedVideoFrame(2, w, h, True, False, 30, 40, good_payload)

        self.assertIsNone(dec_a.decode(bad_kf))
        self.assertEqual(dec_a._failed_decoders["h264"], set())

        recovered_a = dec_a.decode(good_kf)
        self.assertIsInstance(recovered_a, viewer_core.DecodedNv12Frame)
        assert isinstance(recovered_a, viewer_core.DecodedNv12Frame)
        self.assertEqual(recovered_a.colorimetry, "bt601")
        self.assertIsNotNone(dec_a.active_spec)
        assert dec_a.active_spec is not None
        self.assertEqual(dec_a.active_spec.decoder, "nvh264dec")
        dec_a.close()

        # Case B: First keyframe triggers GStreamer bus ERROR on ALL decoders.
        # Exhausting all candidates must clear _failed_decoders so frame 2 recovers!
        last_pushed_b: dict[str, bytes] = {}
        bus_err_pending: dict[str, bool] = {}

        def on_push_b(dec: str, payload: bytes):
            last_pushed_b[dec] = payload
            bus_err_pending[dec] = payload == bad_payload
            return fake_gst_b.FlowReturn.OK

        def on_bus_pop_b(dec: str, mask: int):
            if (mask & fake_gst_b.MessageType.ERROR) and bus_err_pending.get(dec):
                bus_err_pending[dec] = False
                return object()
            return None

        def on_pull_b(dec: str, timeout_ns: int):
            if timeout_ns == 0:
                return None
            if last_pushed_b.get(dec) == good_payload:
                return _FakeGstSample(w, h, nv12_bytes)
            return None

        fake_gst_b = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "nvh264dec", "avdec_h264", "videoconvert"},
            on_push=on_push_b,
            on_pull=on_pull_b,
            on_bus_pop=on_bus_pop_b,
        )
        dec_b = quickmote_linux_viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst_b
        )
        self.assertIsNone(dec_b.decode(bad_kf))
        # Exhaustion cleared failed decoders so subsequent keyframes can recover
        self.assertEqual(dec_b._failed_decoders["h264"], set())

        recovered_b = dec_b.decode(good_kf)
        self.assertIsInstance(recovered_b, viewer_core.DecodedNv12Frame)
        dec_b.close()

        # Case C: Permanent bus ERROR on HW decoder only, while SW decoder succeeds on same keyframe.
        # HW decoder stays blacklisted so future pipeline resets skip it.
        hw_err_pending: dict[str, bool] = {}

        def on_push_c(dec: str, _payload: bytes):
            hw_err_pending[dec] = dec == "nvh264dec"
            return fake_gst_c.FlowReturn.OK

        def on_bus_pop_c(dec: str, mask: int):
            if (mask & fake_gst_c.MessageType.ERROR) and hw_err_pending.get(dec):
                hw_err_pending[dec] = False
                return object()
            return None

        def on_pull_c(dec: str, timeout_ns: int):
            if timeout_ns == 0:
                return None
            if dec == "avdec_h264":
                return _FakeGstSample(w, h, nv12_bytes)
            return None

        fake_gst_c = _make_fake_gst(
            {"appsrc", "appsink", "capsfilter", "h264parse", "nvh264dec", "avdec_h264", "videoconvert"},
            on_push=on_push_c,
            on_pull=on_pull_c,
            on_bus_pop=on_bus_pop_c,
        )
        dec_c = quickmote_linux_viewer.GstHardwareDecoder(
            output_format="NV12", gst_module=fake_gst_c
        )
        decoded_c = dec_c.decode(good_kf)
        self.assertIsInstance(decoded_c, viewer_core.DecodedNv12Frame)
        self.assertEqual(dec_c._failed_decoders["h264"], {"nvh264dec"})
        assert dec_c.active_spec is not None
        self.assertEqual(dec_c.active_spec.decoder, "avdec_h264")
        dec_c.close()

    def test_extract_nv12_layout_prefers_gst_video_meta_and_guards_ctypes_and_offset0(
        self,
    ) -> None:
        import quickmote_linux_viewer

        class _FakeMeta:
            def __init__(self, n_planes: int, offset: list[int], stride: list[int]) -> None:
                self.n_planes = n_planes
                self.offset = offset
                self.stride = stride

        class _FakeGstVideo:
            def __init__(self, meta) -> None:
                self._meta = meta
                self.calls = 0

            def buffer_get_video_meta(self, _buf):
                self.calls += 1
                return self._meta

        # 1. Prefers GstVideo.buffer_get_video_meta and handles non-zero offset[0]
        w, h = 302, 16
        y_off = 64
        stride = 320
        uv_off = y_off + stride * h
        total = uv_off + stride * (h // 2)
        gv = _FakeGstVideo(_FakeMeta(2, [y_off, uv_off, 0, 0], [stride, stride, 0, 0]))
        layout = quickmote_linux_viewer._extract_nv12_layout(
            object(), w, h, total, gst_video_module=gv
        )
        self.assertEqual(gv.calls, 1)
        self.assertEqual(layout, (y_off, stride, stride, uv_off))

        # nv12_viewport_crop preserves non-zero y_offset
        frame_with_offset = viewer_core.DecodedNv12Frame(
            sequence=1,
            width=w,
            height=h,
            y_stride=stride,
            uv_stride=stride,
            uv_offset=uv_off,
            data=bytes(total),
            y_offset=y_off,
        )
        self.assertEqual(
            viewer_core.nv12_viewport_crop(frame_with_offset, 0, 0, w, h),
            (w, h, y_off, uv_off),
        )
        self.assertEqual(
            viewer_core.nv12_viewport_crop(frame_with_offset, 10, 4, 100, 8),
            (100, 8, y_off + 4 * stride + 10, uv_off + 2 * stride + 10),
        )

        # 2. Overlapping/invalid offset[0] (> offset[1]) falls back safely to standard alignment
        bad_gv = _FakeGstVideo(_FakeMeta(2, [512, 128, 0, 0], [stride, stride, 0, 0]))
        compact_total = w * h + w * (h // 2)
        self.assertEqual(
            quickmote_linux_viewer._extract_nv12_layout(
                object(), w, h, compact_total, gst_video_module=bad_gv
            ),
            (0, w, w, w * h),
        )

        # 3. Ctypes fallback is skipped safely when hash(buf) != boxed pointer or GIL is disabled
        ctypes_called = False

        class _TrapLib:
            def gst_buffer_get_video_meta(self, _ptr):
                nonlocal ctypes_called
                ctypes_called = True
                return None

        # Plain Python object fails buf_ptr == hash(gst_buffer) sanity check -> must NOT call C lib
        plain_obj = object()
        self.assertEqual(
            quickmote_linux_viewer._extract_nv12_layout(
                plain_obj,
                w,
                h,
                compact_total,
                gst_video_module=False,
                ctypes_lib=_TrapLib(),
            ),
            (0, w, w, w * h),
        )
        self.assertFalse(ctypes_called)

        # Free-threaded build (_is_gil_enabled() == False) must skip ctypes fallback entirely
        from unittest import mock

        class _MatchingHashObj:
            def __hash__(self) -> int:
                return int(
                    quickmote_linux_viewer._PyGBoxed.from_address(id(self)).boxed or 0
                )

        with mock.patch.object(sys, "_is_gil_enabled", return_value=False, create=True):
            self.assertEqual(
                quickmote_linux_viewer._extract_nv12_layout(
                    _MatchingHashObj(),
                    w,
                    h,
                    compact_total,
                    gst_video_module=False,
                    ctypes_lib=_TrapLib(),
                ),
                (0, w, w, w * h),
            )
        self.assertFalse(ctypes_called)


class TestLinuxToMacTrackpadGestures(unittest.TestCase):
    """TDD coverage for Linux-to-macOS trackpad gestures (evdev, GTK4, HUD, diagnostics)."""

    def test_evdev_tracker_handles_two_slot_touchpad_with_held_tripletap_and_quadtap(
        self,
    ) -> None:
        import evdev_touchpad as ev

        for proxy_mode in (True, False):
            tracker = ev.EvdevTouchpadTracker(
                min_x=0, max_x=1000, min_y=0, max_y=1000, proxy_mode=proxy_mode
            )
            tracker.set_active(True)

            # Frame 1: 2 hardware MT slots + BTN_TOOL_TRIPLETAP=1 (semi-MT / 2-slot touchpad)
            for slot, x in ((0, 400), (1, 600)):
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, slot + 10)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 700)
            tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_TRIPLETAP, 1)
            grab, _, contacts1 = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
            if not proxy_mode:
                self.assertIs(grab, True)
            self.assertTrue(tracker.is_swallowing)
            assert contacts1 is not None
            self.assertEqual(len(contacts1), 3)
            # Centroid y should match 0.70 (~45875)
            avg_y1 = sum(c[2] for c in contacts1) / len(contacts1)
            self.assertAlmostEqual(avg_y1, round(0.70 * 65535), delta=2)

            # Frame 2: fingers move up WITHOUT repeating BTN_TOOL_TRIPLETAP (evdev only emits changes)
            for slot in (0, 1):
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 450)
            _, proxy_ev2, contacts2 = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
            self.assertEqual(proxy_ev2, [])
            assert contacts2 is not None
            self.assertEqual(len(contacts2), 3)
            avg_y2 = sum(c[2] for c in contacts2) / len(contacts2)
            self.assertAlmostEqual(avg_y2, round(0.45 * 65535), delta=2)

            # Frame 3: upgrade to BTN_TOOL_QUADTAP=1 while moving -> emits 4 contacts
            tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_TRIPLETAP, 0)
            tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_QUADTAP, 1)
            for slot in (0, 1):
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 400)
            _, _, contacts3 = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
            assert contacts3 is not None
            self.assertEqual(len(contacts3), 4)

            # Frame 4: fingers lift + BTN_TOOL_QUADTAP=0 -> emits lift [] and exits swallow
            tracker.feed_event(ev.EV_KEY, ev.BTN_TOOL_QUADTAP, 0)
            for slot in (0, 1):
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
                tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
            grab_end, _, contacts_end = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
            self.assertEqual(contacts_end, [])
            self.assertFalse(tracker.is_swallowing)
            if not proxy_mode:
                self.assertIs(grab_end, False)

    def test_evdev_tracker_initial_slot_pre_tracking_coords_and_grab_failure_rollback(
        self,
    ) -> None:
        import evdev_touchpad as ev

        tracker = ev.EvdevTouchpadTracker(
            min_x=0, max_x=1000, min_y=0, max_y=1000, proxy_mode=True, initial_slot=2
        )
        grab, _, _ = tracker.set_active(True)
        self.assertIs(grab, True)
        self.assertTrue(tracker.is_grabbed)

        # If EVIOCGRAB ioctl fails, rolling back prevents proxy duplication of 1-finger frames.
        tracker.on_grab_failed()
        self.assertFalse(tracker.is_grabbed)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 50)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, 250)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 750)
        _, proxy_ev, _ = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertEqual(proxy_ev, [])

        # Re-enable after lift and verify out-of-order X/Y before TRACKING_ID preserves coordinates.
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
        tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        grab2, _, _ = tracker.set_active(True)
        self.assertIs(grab2, True)

        # Slot-less events target initial_slot=2; X/Y before TRACKING_ID must not fall back to midpoint.
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, 200)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 800)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 60)
        for slot, x, y in ((0, 100, 800), (1, 300, 800)):
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, y)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 61 + slot)
        _, _, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        assert contacts is not None
        self.assertEqual(len(contacts), 3)
        # Slot 2 had (200, 800) -> x_norm ~ 13107, y_norm ~ 52428 (NOT 32768 midpoint)
        self.assertAlmostEqual(contacts[2][1], round(0.20 * 65535), delta=2)
        self.assertAlmostEqual(contacts[2][2], round(0.80 * 65535), delta=2)

    def test_touchpad_candidate_selection_and_status_probe(self) -> None:
        import evdev_touchpad as ev

        candidates = [
            ev.TouchpadDeviceCandidate(
                path="/dev/input/event10",
                name="ELAN Touchpad",
                min_x=0,
                max_x=3000,
                min_y=0,
                max_y=2000,
                has_pointer_prop=True,
                has_direct_prop=False,
                has_tripletap=True,
            ),
            ev.TouchpadDeviceCandidate(
                path="/dev/input/event2",
                name="ELAN Touchscreen",
                min_x=0,
                max_x=4000,
                min_y=0,
                max_y=2500,
                has_pointer_prop=False,
                has_direct_prop=True,
                has_tripletap=True,
            ),
            ev.TouchpadDeviceCandidate(
                path="/dev/input/event3",
                name="Synaptics TouchPad",
                min_x=0,
                max_x=2000,
                min_y=0,
                max_y=1500,
                has_pointer_prop=True,
                has_direct_prop=False,
                has_tripletap=True,
            ),
        ]
        selected = ev.select_physical_touchpad_candidate(candidates)
        assert selected is not None
        # Must ignore INPUT_PROP_DIRECT touchscreen (event2) and sort numerically (event3 < event10).
        self.assertEqual(selected.path, "/dev/input/event3")

        # Pure status classification across all permission/capability combinations
        st_perm = ev.classify_touchpad_status(
            platform="linux",
            device_name=None,
            had_input_permission_error=True,
            uinput_writable=False,
        )
        self.assertEqual(st_perm.mode, "permission-denied")
        self.assertTrue(st_perm.needs_input_group)
        self.assertTrue(st_perm.needs_uinput_access)

        st_fallback = ev.classify_touchpad_status(
            platform="linux",
            device_name="Synaptics TouchPad",
            had_input_permission_error=False,
            uinput_writable=False,
        )
        self.assertEqual(st_fallback.mode, "grab-fallback")
        self.assertFalse(st_fallback.needs_input_group)
        self.assertTrue(st_fallback.needs_uinput_access)

        st_proxy = ev.classify_touchpad_status(
            platform="linux",
            device_name="Synaptics TouchPad",
            had_input_permission_error=False,
            uinput_writable=True,
        )
        self.assertEqual(st_proxy.mode, "uinput-proxy")
        self.assertFalse(st_proxy.needs_input_group)
        self.assertFalse(st_proxy.needs_uinput_access)

    def test_touchpad_synthesizer_prepends_anchor_when_update_arrives_without_begin(
        self,
    ) -> None:
        synth = TouchpadGestureSynthesizer()

        # Pinch update without prior begin must emit [baseline_anchor(0.30), scaled_frame(0.36)]
        pinch_frames = synth.on_pinch_frames("update", 1.20)
        self.assertEqual(len(pinch_frames), 2)
        anchor_spread = (pinch_frames[0][1][1] - pinch_frames[0][0][1]) / 65535.0
        scaled_spread = (pinch_frames[1][1][1] - pinch_frames[1][0][1]) / 65535.0
        self.assertAlmostEqual(anchor_spread, 0.30, places=2)
        self.assertAlmostEqual(scaled_spread, 0.36, places=2)

        # Subsequent update emits only one frame (already active)
        next_pinch = synth.on_pinch_frames("update", 1.40)
        self.assertEqual(len(next_pinch), 1)
        self.assertEqual(synth.on_pinch_frames("end", 1.40), [[]])
        self.assertEqual(synth.on_pinch_frames("end", 1.0), [])

        # Swipe update without prior begin must emit [neutral_anchor(0.5, 0.5), moved_frame]
        swipe_frames = synth.on_swipe_frames("update", 3, 0.0, -40.0)
        self.assertEqual(len(swipe_frames), 2)
        self.assertEqual(len(swipe_frames[0]), 3)
        self.assertAlmostEqual(swipe_frames[0][0][2] / 65535.0, 0.50, places=2)
        self.assertAlmostEqual(swipe_frames[1][0][2] / 65535.0, 0.40, places=2)
        self.assertEqual(synth.on_swipe_frames("end", 3, 0.0, 0.0), [[]])

    def test_evdev_activation_policy_supports_fullscreen_and_hud_diagnostics_en_pl(
        self,
    ) -> None:
        import evdev_touchpad as ev
        import quickmote_linux_viewer

        # Fullscreen activates evdev capture even before pointer_enter fires on picture.
        self.assertTrue(
            viewer_core.should_activate_evdev_touchpad(
                window_active=True,
                keyboard_captured=True,
                is_fullscreen=True,
                pointer_inside=False,
            )
        )
        # Windowed mode still requires pointer inside window so local gestures outside stay intact.
        self.assertFalse(
            viewer_core.should_activate_evdev_touchpad(
                window_active=True,
                keyboard_captured=True,
                is_fullscreen=False,
                pointer_inside=False,
            )
        )
        self.assertTrue(
            viewer_core.should_activate_evdev_touchpad(
                window_active=True,
                keyboard_captured=True,
                is_fullscreen=False,
                pointer_inside=True,
            )
        )
        self.assertFalse(
            viewer_core.should_activate_evdev_touchpad(
                window_active=True,
                keyboard_captured=False,
                is_fullscreen=True,
                pointer_inside=True,
            )
        )

        perm_status = ev.TouchpadCaptureStatus(
            mode="permission-denied",
            needs_input_group=True,
            needs_uinput_access=True,
        )
        proxy_status = ev.TouchpadCaptureStatus(
            mode="uinput-proxy", device_name="ELAN Touchpad"
        )
        hud_en = quickmote_linux_viewer.format_diagnostics_text(
            telemetry=None,
            loc=Localization.for_language("en"),
            rendered_frames=0,
            input_enabled=True,
            keyboard_captured=True,
            local_input_events=0,
            touchpad_status=perm_status,
        )
        self.assertIn("Trackpad gestures:", hud_en)
        self.assertIn("usermod -aG input", hud_en)

        hud_pl = quickmote_linux_viewer.format_diagnostics_text(
            telemetry=None,
            loc=Localization.for_language("pl"),
            rendered_frames=0,
            input_enabled=True,
            keyboard_captured=True,
            local_input_events=0,
            touchpad_status=proxy_status,
        )
        self.assertIn("Gesty gładzika:", hud_pl)
        self.assertIn("uinput-proxy", hud_pl)

        # Pending-relogin status (user already in /etc/group 'input' but session lacks it)
        relogin_status = ev.classify_touchpad_status(
            platform="linux",
            device_name=None,
            had_input_permission_error=True,
            uinput_writable=True,
            in_input_group_pending_relogin=True,
        )
        self.assertTrue(relogin_status.in_input_group_pending_relogin)
        self.assertIn(
            "setup-linux-touchpad-udev.sh",
            viewer_core.format_touchpad_gesture_status(relogin_status, "en"),
        )
        self.assertIn(
            "setup-linux-touchpad-udev.sh",
            viewer_core.format_touchpad_gesture_status(relogin_status, "pl"),
        )

    def test_evdev_tracker_grabs_immediately_when_three_fingers_land_during_pending_grab(
        self,
    ) -> None:
        import evdev_touchpad as ev

        tracker = ev.EvdevTouchpadTracker(
            min_x=0, max_x=1000, min_y=0, max_y=1000, proxy_mode=True
        )
        # Finger 1 is already touching before window becomes active.
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 0)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 1)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, 400)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 500)
        tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)

        grab, _, _ = tracker.set_active(True)
        self.assertIsNone(grab)
        self.assertFalse(tracker.is_grabbed)

        # Two more fingers land without lifting finger 1 -> must grab and swallow immediately.
        for slot, x in ((1, 500), (2, 600)):
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, slot)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, slot + 1)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, x)
            tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 500)
        grab_now, proxy_ev, contacts = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIs(grab_now, True)
        self.assertTrue(tracker.is_grabbed)
        self.assertTrue(tracker.is_swallowing)
        self.assertEqual(proxy_ev, [])
        assert contacts is not None
        self.assertEqual(len(contacts), 3)

    def test_touchpad_udev_setup_script_orders_rule_before_73_seat_late(self) -> None:
        script_path = (
            Path(__file__).resolve().parents[2]
            / "scripts"
            / "setup-linux-touchpad-udev.sh"
        )
        content = script_path.read_text(encoding="utf-8")
        # systemd's 73-seat-late.rules executes RUN{builtin}+="uaccess"; our rule must run
        # after 60-input-id.rules (ID_INPUT_TOUCHPAD=1) and strictly before 73-seat-late.rules.
        self.assertIn('/etc/udev/rules.d/70-quickmote-touchpad.rules', content)
        self.assertIn('ENV{ID_INPUT_TOUCHPAD}=="1", TAG+="uaccess"', content)
        self.assertIn('KERNEL=="uinput", MODE="0660", TAG+="uaccess"', content)

    def test_select_and_apply_default_gsk_renderer_for_nvidia_linux(self) -> None:
        self.assertTrue(
            viewer_core.detect_nvidia_gpu(path_exists=lambda p: p == "/dev/nvidia0")
        )

    def test_evdev_tracker_defers_ungrab_during_clickpad_press_and_releases_btn_left_on_force_stop(
        self,
    ) -> None:
        import evdev_touchpad as ev

        tracker = ev.EvdevTouchpadTracker(
            min_x=0, max_x=1000, min_y=0, max_y=1000, proxy_mode=True
        )
        grab, _, _ = tracker.set_active(True)
        self.assertIs(grab, True)

        # Finger down + physical clickpad BTN_LEFT press + EV_MSC timestamp
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 0)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 7)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_X, 400)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_POSITION_Y, 500)
        tracker.feed_event(ev.EV_KEY, ev.BTN_TOUCH, 1)
        tracker.feed_event(ev.EV_KEY, ev.BTN_LEFT, 1)
        tracker.feed_event(ev.EV_MSC, 5, 123456)
        _, proxy_ev, _ = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIn((ev.EV_KEY, ev.BTN_LEFT, 1), proxy_ev)
        # EV_MSC (MSC_TIMESTAMP) must be stripped so libinput uses monotonic uinput timestamps.
        self.assertFalse(any(t == ev.EV_MSC for t, _, _ in proxy_ev))

        # Focus loss mid-click (e.g. clicking another window) must DEFER EVIOCGRAB(0)
        # until BTN_LEFT and finger release complete on the proxy.
        grab_off, lift_ev, _ = tracker.set_active(False)
        self.assertIsNone(grab_off)
        self.assertEqual(lift_ev, [])
        self.assertTrue(tracker.is_grabbed)

        # Release BTN_LEFT while finger is still touching -> still grabbed, forwarded to proxy.
        tracker.feed_event(ev.EV_KEY, ev.BTN_LEFT, 0)
        grab_mid, rel_btn_ev, _ = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIsNone(grab_mid)
        self.assertIn((ev.EV_KEY, ev.BTN_LEFT, 0), rel_btn_ev)
        self.assertTrue(tracker.is_grabbed)

        # Lift finger -> completes on proxy and releases EVIOCGRAB(0) cleanly.
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)
        tracker.feed_event(ev.EV_KEY, ev.BTN_TOUCH, 0)
        grab_done, lift_done_ev, _ = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertIs(grab_done, False)
        self.assertFalse(tracker.is_grabbed)
        self.assertIn((ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1), lift_done_ev)

        # Re-activate and verify duplicate tracking ID -1 is suppressed and force-stop
        # explicitly releases any held BTN_LEFT on the proxy.
        grab_re, _, _ = tracker.set_active(True)
        self.assertIs(grab_re, True)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_SLOT, 0)
        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1)  # spurious duplicate
        _, dup_ev, _ = tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        self.assertNotIn((ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1), dup_ev)

        tracker.feed_event(ev.EV_ABS, ev.ABS_MT_TRACKING_ID, 8)
        tracker.feed_event(ev.EV_KEY, ev.BTN_LEFT, 1)
        tracker.feed_event(ev.EV_SYN, ev.SYN_REPORT, 0)
        grab_force, force_ev, _ = tracker.set_active(False, force=True)
        self.assertIs(grab_force, False)
        self.assertFalse(tracker.is_grabbed)
        self.assertIn((ev.EV_KEY, ev.BTN_LEFT, 0), force_ev)
        self.assertIn((ev.EV_ABS, ev.ABS_MT_TRACKING_ID, -1), force_ev)
        self.assertTrue(
            viewer_core.detect_nvidia_gpu(
                path_exists=lambda p: p == "/sys/module/nvidia_drm"
            )
        )
        self.assertFalse(viewer_core.detect_nvidia_gpu(path_exists=lambda _p: False))

        self.assertEqual(
            viewer_core.select_default_gsk_renderer(
                {}, platform="linux", nvidia_detected=True
            ),
            "gl",
        )
        self.assertEqual(
            viewer_core.select_default_gsk_renderer(
                {"GSK_RENDERER": "   "}, platform="linux", nvidia_detected=True
            ),
            "gl",
        )
        self.assertIsNone(
            viewer_core.select_default_gsk_renderer(
                {"GSK_RENDERER": "vulkan"}, platform="linux", nvidia_detected=True
            )
        )
        self.assertIsNone(
            viewer_core.select_default_gsk_renderer(
                {}, platform="linux", nvidia_detected=False
            )
        )
        self.assertIsNone(
            viewer_core.select_default_gsk_renderer(
                {}, platform="darwin", nvidia_detected=True
            )
        )

        env: dict[str, str] = {}
        self.assertEqual(
            viewer_core.apply_default_gsk_renderer(
                env, platform="linux", nvidia_detected=True
            ),
            "gl",
        )
        self.assertEqual(env["GSK_RENDERER"], "gl")

        user_env = {"GSK_RENDERER": "vulkan"}
        self.assertIsNone(
            viewer_core.apply_default_gsk_renderer(
                user_env, platform="linux", nvidia_detected=True
            )
        )
        self.assertEqual(user_env["GSK_RENDERER"], "vulkan")


def _make_fake_audio_gst(
    available_elements: set[str],
    *,
    fail_play_sinks: set[str] | None = None,
    no_sync_sinks: set[str] | None = None,
    on_push=None,
    on_bus_pop=None,
):
    """Builds a deterministic fake GStreamer module for GstAudioPlayer unit tests."""
    fail_play = fail_play_sinks or set()
    no_sync = no_sync_sinks if no_sync_sinks is not None else {"autoaudiosink"}
    created_pipelines: list[object] = []
    pushed_buffers: list[bytes] = []
    eos_count = [0]

    class _FakeAudioElement:
        def __init__(self, factory_name: str, name: str) -> None:
            self.factory_name = factory_name
            self.name = name
            self.props: dict[str, object] = {}
            self.linked_to: list[str] = []
            self.signals: dict[str, list[object]] = {}

        def find_property(self, key: str):
            if key == "sync" and self.factory_name in no_sync:
                return None
            return object()

        def set_property(self, key: str, value: object) -> None:
            if key == "sync" and self.factory_name in no_sync:
                raise TypeError(f"{self.factory_name} does not have property 'sync'")
            self.props[key] = value

        def connect(self, signal_name: str, callback) -> int:
            self.signals.setdefault(signal_name, []).append(callback)
            return len(self.signals[signal_name])

        def link(self, other: _FakeAudioElement) -> bool:
            self.linked_to.append(other.name)
            return True

        def emit(self, signal: str, *args: object):
            if signal == "push-buffer":
                payload = args[0]
                pushed_buffers.append(payload)  # type: ignore[arg-type]
                if on_push is not None:
                    return on_push(payload)
                return _FakeAudioGst.FlowReturn.OK
            if signal == "end-of-stream":
                eos_count[0] += 1
                return _FakeAudioGst.FlowReturn.OK
            return None

    class _FakeAudioPipeline:
        def __init__(self, name: str) -> None:
            self.name = name
            self.elements: list[_FakeAudioElement] = []
            self.by_name: dict[str, _FakeAudioElement] = {}
            self.states: list[str] = []
            self.sink_factory_name: str = ""
            created_pipelines.append(self)

        def add(self, el: _FakeAudioElement) -> None:
            self.elements.append(el)
            self.by_name[el.name] = el
            if el.name == "audiosink":
                self.sink_factory_name = el.factory_name

        def get_by_name(self, name: str):
            return self.by_name.get(name)

        def set_state(self, state: str) -> str:
            self.states.append(state)
            if state == _FakeAudioGst.State.PLAYING:
                sink_el = self.by_name.get("audiosink")
                if sink_el is not None and sink_el.factory_name == "autoaudiosink":
                    # Simulate autoaudiosink dynamically adding a child sink on state change
                    child = _FakeAudioElement("pulsesink", "actual-sink")
                    for cb in sink_el.signals.get("element-added", []):
                        cb(sink_el, child)  # type: ignore[operator]
                    sink_el.props["_child"] = child
                if self.sink_factory_name in fail_play:
                    return _FakeAudioGst.StateChangeReturn.FAILURE
            return _FakeAudioGst.StateChangeReturn.SUCCESS

        def get_bus(self):
            return _FakeGstBus(
                lambda mask: on_bus_pop(mask) if on_bus_pop is not None else None
            )

    class _FakeAudioGst:
        pipelines = created_pipelines
        pushed = pushed_buffers
        eos_events = eos_count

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

        class Pipeline:
            @staticmethod
            def new(name: str) -> _FakeAudioPipeline:
                return _FakeAudioPipeline(name)

        class ElementFactory:
            @staticmethod
            def find(name: str):
                return name if name in available_elements else None

            @staticmethod
            def make(factory_name: str, name: str):
                if factory_name not in available_elements:
                    return None
                return _FakeAudioElement(factory_name, name)

        class Caps:
            @staticmethod
            def from_string(text: str) -> str:
                return text

        class Buffer:
            @staticmethod
            def new_wrapped(payload: bytes) -> bytes:
                return payload

        @staticmethod
        def init(_argv) -> None:
            return None

    return _FakeAudioGst


class TestAudioPlaybackCapsAndGstAudioPlayer(unittest.TestCase):
    """Opus playback caps builder and GstAudioPlayer lifecycle/mute/fallback tests."""

    def test_build_audio_playback_caps_valid_and_invalid_inputs(self) -> None:
        self.assertEqual(
            build_audio_playback_caps(48_000, 2),
            "audio/x-opus,rate=48000,channels=2,channel-mapping-family=0",
        )
        self.assertEqual(
            build_audio_playback_caps(48_000, 1),
            "audio/x-opus,rate=48000,channels=1,channel-mapping-family=0",
        )
        self.assertEqual(
            build_audio_playback_caps(8_000, 1),
            "audio/x-opus,rate=8000,channels=1,channel-mapping-family=0",
        )
        self.assertEqual(
            build_audio_playback_caps(48_000, 6),
            "audio/x-opus,rate=48000,channels=6,channel-mapping-family=1",
        )
        self.assertEqual(
            build_audio_playback_caps(192_000, 8),
            "audio/x-opus,rate=192000,channels=8,channel-mapping-family=1",
        )

        invalid_cases = [
            (7_999, 2),
            (192_001, 2),
            (0, 2),
            (-48_000, 2),
            (48_000, 0),
            (48_000, 9),
            (48_000, -1),
            (True, 2),
            (48_000, False),
            ("48000", 2),
            (48_000, "2"),
        ]
        for rate, ch in invalid_cases:
            with self.subTest(rate=rate, ch=ch):
                with self.assertRaises(ValueError):
                    build_audio_playback_caps(rate, ch)  # type: ignore[arg-type]

    def test_gst_audio_player_lazy_init_push_mute_rebuild_and_stop(self) -> None:
        import quickmote_linux_viewer

        core_elements = {
            "appsrc",
            "queue",
            "opusdec",
            "audioconvert",
            "audioresample",
            "volume",
            "autoaudiosink",
        }
        fake_gst = _make_fake_audio_gst(core_elements)
        err = io.StringIO()
        player = quickmote_linux_viewer.GstAudioPlayer(
            gst_module=fake_gst, err_stream=err
        )

        # Lazy: zero pipelines before first valid Opus AudioPacket
        self.assertFalse(player.is_active)
        self.assertEqual(fake_gst.pipelines, [])

        # Toggle mute BEFORE first audio packet arrives -> remembered without starting pipeline
        self.assertFalse(player.is_muted)
        self.assertTrue(player.set_muted(True))
        self.assertTrue(player.is_muted)
        self.assertEqual(fake_gst.pipelines, [])

        # Non-Opus codec or empty payload are ignored without starting pipeline
        self.assertFalse(
            player.push(viewer_core.AudioPacket(1, 48_000, 2, 2, b"\x01\x02"))
        )
        self.assertFalse(
            player.push(viewer_core.AudioPacket(2, 48_000, 2, 1, b""))
        )
        self.assertFalse(
            player.push(viewer_core.AudioPacket(3, 1_000, 2, 1, b"\xfc\x01"))
        )
        self.assertEqual(fake_gst.pipelines, [])

        # First valid Opus packet lazily builds pipeline with pre-configured mute=True
        pkt1 = viewer_core.AudioPacket(4, 48_000, 2, 1, b"\xfc\x01\x02\x03")
        self.assertTrue(player.push(pkt1))
        self.assertTrue(player.is_active)
        self.assertEqual(player.active_format, (48_000, 2))
        self.assertEqual(len(fake_gst.pipelines), 1)
        p1 = fake_gst.pipelines[0]
        self.assertEqual(
            [e.name for e in p1.elements],  # type: ignore[attr-defined]
            [
                "audiosrc",
                "audioqueue",
                "opusdec",
                "audioconvert",
                "audioresample",
                "audiovol",
                "audiosink",
            ],
        )
        audiosrc = p1.get_by_name("audiosrc")  # type: ignore[attr-defined]
        self.assertEqual(
            audiosrc.props["caps"],
            "audio/x-opus,rate=48000,channels=2,channel-mapping-family=0",
        )
        self.assertTrue(audiosrc.props["is-live"])
        self.assertTrue(audiosrc.props["do-timestamp"])
        self.assertEqual(audiosrc.props["format"], fake_gst.Format.TIME)

        audioqueue = p1.get_by_name("audioqueue")  # type: ignore[attr-defined]
        self.assertEqual(audioqueue.props["max-size-buffers"], 8)
        self.assertEqual(audioqueue.props["max-size-time"], 120_000_000)
        self.assertEqual(audioqueue.props["leaky"], 2)

        opusdec = p1.get_by_name("opusdec")  # type: ignore[attr-defined]
        self.assertTrue(opusdec.props["plc"])
        self.assertTrue(opusdec.props["use-inband-fec"])

        audiovol = p1.get_by_name("audiovol")  # type: ignore[attr-defined]
        self.assertIs(audiovol.props["mute"], True)

        # autoaudiosink child receives sync=False via element-added signal
        audiosink = p1.get_by_name("audiosink")  # type: ignore[attr-defined]
        self.assertIs(audiosink.props["_child"].props["sync"], False)

        # Unmuting updates the live volume element immediately
        self.assertFalse(player.set_muted(False))
        self.assertIs(audiovol.props["mute"], False)

        # Second packet with same format reuses existing pipeline
        pkt2 = viewer_core.AudioPacket(5, 48_000, 2, 1, b"\xfc\x04\x05")
        self.assertTrue(player.push(pkt2))
        self.assertEqual(len(fake_gst.pipelines), 1)
        self.assertEqual(fake_gst.pushed, [b"\xfc\x01\x02\x03", b"\xfc\x04\x05"])

        # Mid-stream format change tears down old pipeline and rebuilds with new caps & mute state
        player.set_muted(True)
        pkt3 = viewer_core.AudioPacket(6, 24_000, 1, 1, b"\xfc\x09")
        self.assertTrue(player.push(pkt3))
        self.assertEqual(len(fake_gst.pipelines), 2)
        self.assertEqual(p1.states[-1], fake_gst.State.NULL)  # type: ignore[attr-defined]
        p2 = fake_gst.pipelines[1]
        self.assertEqual(
            p2.get_by_name("audiosrc").props["caps"],  # type: ignore[attr-defined]
            "audio/x-opus,rate=24000,channels=1,channel-mapping-family=0",
        )
        self.assertIs(p2.get_by_name("audiovol").props["mute"], True)  # type: ignore[attr-defined]
        self.assertEqual(player.active_format, (24_000, 1))

        # Idempotent stop sends EOS + NULL once and blocks subsequent pushes
        player.stop()
        player.stop()
        self.assertFalse(player.is_active)
        self.assertEqual(fake_gst.eos_events[0], 1)
        self.assertEqual(p2.states[-1], fake_gst.State.NULL)  # type: ignore[attr-defined]
        self.assertFalse(player.push(pkt3))
        self.assertEqual(err.getvalue(), "")

    def test_gst_audio_player_sink_fallback_and_custom_sink_factory(self) -> None:
        import quickmote_linux_viewer

        # autoaudiosink fails to start, pulsesink missing -> falls back cleanly to pipewiresink
        fake_gst = _make_fake_audio_gst(
            {
                "appsrc",
                "queue",
                "opusdec",
                "audioconvert",
                "audioresample",
                "volume",
                "autoaudiosink",
                "pipewiresink",
            },
            fail_play_sinks={"autoaudiosink"},
        )
        err = io.StringIO()
        player = quickmote_linux_viewer.GstAudioPlayer(
            gst_module=fake_gst, err_stream=err
        )
        pkt = viewer_core.AudioPacket(1, 48_000, 2, 1, b"\xfc\xaa\xbb")
        self.assertTrue(player.push(pkt))
        self.assertEqual(player.sink.factory_name, "pipewiresink")
        self.assertIs(player.sink.props["sync"], False)
        self.assertEqual(err.getvalue(), "")
        player.stop()

        # Custom string sink_factory="fakesink"
        fake_gst2 = _make_fake_audio_gst(
            {
                "appsrc",
                "queue",
                "opusdec",
                "audioconvert",
                "audioresample",
                "volume",
                "fakesink",
            }
        )
        player2 = quickmote_linux_viewer.GstAudioPlayer(
            gst_module=fake_gst2, sink_factory="fakesink", err_stream=err
        )
        self.assertTrue(player2.push(pkt))
        self.assertEqual(player2.sink.factory_name, "fakesink")
        self.assertIs(player2.sink.props["sync"], False)
        player2.stop()

        # Custom callable sink_factory
        fake_gst3 = _make_fake_audio_gst(
            {
                "appsrc",
                "queue",
                "opusdec",
                "audioconvert",
                "audioresample",
                "volume",
                "appsink",
            }
        )
        player3 = quickmote_linux_viewer.GstAudioPlayer(
            gst_module=fake_gst3,
            sink_factory=lambda gst: gst.ElementFactory.make("appsink", "audiosink"),
            err_stream=err,
        )
        self.assertTrue(player3.push(pkt))
        self.assertEqual(player3.sink.factory_name, "appsink")
        player3.stop()

    def test_gst_audio_player_degrades_gracefully_and_logs_once(self) -> None:
        import quickmote_linux_viewer
        from unittest import mock

        pkt = viewer_core.AudioPacket(1, 48_000, 2, 1, b"\xfc\x01\x02")

        # 1. Missing opusdec plugin -> logs once, never raises
        fake_no_opus = _make_fake_audio_gst(
            {"appsrc", "queue", "audioconvert", "audioresample", "volume", "autoaudiosink"}
        )
        err1 = io.StringIO()
        p1 = quickmote_linux_viewer.GstAudioPlayer(
            gst_module=fake_no_opus, err_stream=err1
        )
        self.assertFalse(p1.push(pkt))
        self.assertFalse(p1.push(pkt))
        self.assertEqual(len(err1.getvalue().strip().splitlines()), 1)
        self.assertIn("opusdec", err1.getvalue())
        p1.stop()

        # 2. Missing GStreamer (`gi` import fails) -> logs once, never raises
        err2 = io.StringIO()
        p2 = quickmote_linux_viewer.GstAudioPlayer(err_stream=err2)
        with mock.patch.dict(sys.modules, {"gi": None}):
            self.assertFalse(p2.push(pkt))
            self.assertFalse(p2.push(pkt))
        self.assertEqual(len(err2.getvalue().strip().splitlines()), 1)
        self.assertIn("GStreamer unavailable", err2.getvalue())
        p2.stop()

    def test_live_gst_audio_player_decodes_opus_and_mutes_pcm(self) -> None:
        import quickmote_linux_viewer

        try:
            import gi

            gi.require_version("Gst", "1.0")
            from gi.repository import Gst
        except Exception as exc:
            self.skipTest(f"GStreamer not available: {exc}")

        Gst.init(None)
        for plugin in ("audiotestsrc", "opusenc", "opusdec", "appsrc", "appsink", "volume"):
            if Gst.ElementFactory.find(plugin) is None:
                self.skipTest(f"GStreamer plugin '{plugin}' not available")

        def _encode_opus(rate: int, channels: int, count: int) -> list[bytes]:
            pipe = Gst.parse_launch(
                f"audiotestsrc num-buffers={count} wave=sine freq=440 ! "
                f"audio/x-raw,rate={rate},channels={channels},format=S16LE ! "
                "opusenc frame-size=20 ! appsink name=encsink sync=false"
            )
            sink = pipe.get_by_name("encsink")
            pipe.set_state(Gst.State.PLAYING)
            packets: list[bytes] = []
            try:
                for _ in range(count + 2):
                    sample = sink.emit("try-pull-sample", 500_000_000)
                    if sample is None:
                        break
                    buf = sample.get_buffer()
                    ok, info = buf.map(Gst.MapFlags.READ)
                    if ok:
                        packets.append(bytes(info.data))
                        buf.unmap(info)
            finally:
                pipe.set_state(Gst.State.NULL)
            return packets

        stereo_packets = _encode_opus(48_000, 2, 8)
        self.assertGreaterEqual(len(stereo_packets), 6)

        err = io.StringIO()
        player = quickmote_linux_viewer.GstAudioPlayer(
            sink_factory="appsink", err_stream=err
        )
        try:
            for idx, raw in enumerate(stereo_packets[:4], start=1):
                self.assertTrue(
                    player.push(viewer_core.AudioPacket(idx, 48_000, 2, 1, raw))
                )
            unmuted: list[bytes] = []
            for _ in range(4):
                sample = player.sink.emit("try-pull-sample", 500_000_000)
                if sample is None:
                    break
                buf = sample.get_buffer()
                ok, info = buf.map(Gst.MapFlags.READ)
                self.assertTrue(ok)
                unmuted.append(bytes(info.data))
                buf.unmap(info)
            self.assertGreaterEqual(len(unmuted), 2)
            self.assertTrue(any(b != 0 for b in b"".join(unmuted)))

            player.set_muted(True)
            for idx, raw in enumerate(stereo_packets[4:], start=5):
                self.assertTrue(
                    player.push(viewer_core.AudioPacket(idx, 48_000, 2, 1, raw))
                )
            muted: list[bytes] = []
            for _ in range(len(stereo_packets) - 4):
                sample = player.sink.emit("try-pull-sample", 500_000_000)
                if sample is None:
                    break
                buf = sample.get_buffer()
                ok, info = buf.map(Gst.MapFlags.READ)
                self.assertTrue(ok)
                muted.append(bytes(info.data))
                buf.unmap(info)
            self.assertGreaterEqual(len(muted), 1)
            self.assertTrue(all(b == 0 for b in muted[-1]))
            self.assertEqual(err.getvalue(), "")
        finally:
            player.stop()


if __name__ == "__main__":
    unittest.main()
