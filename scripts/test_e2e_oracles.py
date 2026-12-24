"""TDD unit tests for Quickmote Video E2E fixtures, recording integrity, and visual oracles."""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
import unittest

from scripts.e2e_fixtures import (
    FixtureSession,
    FixtureWindowSpec,
    SENTINEL_RGB,
    render_synthetic_frame_rgb,
)
from scripts.e2e_oracles import (
    AssertionStatus,
    FrameSample,
    RoutingTelemetryEvent,
    assert_brightness_transition,
    assert_clip_integrity,
    assert_color_patch,
    assert_geometry_and_dialog,
    assert_input_attribution,
    assert_monotonic_motion,
    assert_presentation_cadence,
    assert_zero_disclosure,
    run_seeded_defect_proof,
)


def _solid_frame(index: int, timestamp_ms: float, rgb: tuple[int, int, int], width: int = 64, height: int = 48) -> FrameSample:
    r, g, b = rgb
    data = bytes([r, g, b]) * (width * height)
    return FrameSample(index=index, timestamp_ms=timestamp_ms, width=width, height=height, rgb_bytes=data)


class VideoOracleTests(unittest.TestCase):
    def test_color_patch_passes_within_tolerance_and_fails_outside(self):
        frame = _solid_frame(0, 0.0, (20, 220, 40))
        ok = assert_color_patch(frame, region=(4, 4, 20, 20), expected_rgb=(16, 224, 36), tolerance=10)
        self.assertEqual(ok.status, AssertionStatus.PASS)

        bad = assert_color_patch(frame, region=(4, 4, 20, 20), expected_rgb=(220, 20, 20), tolerance=10)
        self.assertEqual(bad.status, AssertionStatus.FAIL)
        self.assertIsNotNone(bad.failure_time_ms)

    def test_brightness_transition_detects_normal_dimmed_restored_and_catches_stuck_dim(self):
        normal = _solid_frame(0, 0.0, (200, 200, 200))
        dimmed = _solid_frame(1, 500.0, (80, 80, 80))
        restored = _solid_frame(2, 1200.0, (198, 198, 198))

        passed = assert_brightness_transition([normal, dimmed, restored], region=(8, 8, 24, 24))
        self.assertEqual(passed.status, AssertionStatus.PASS)

        stuck_dim = assert_brightness_transition([normal, dimmed, dimmed], region=(8, 8, 24, 24))
        self.assertEqual(stuck_dim.status, AssertionStatus.FAIL)
        self.assertIn("dimmed", stuck_dim.detail.lower())

    def test_monotonic_motion_catches_frozen_frames(self):
        f0 = FrameSample(0, 0.0, 64, 48, render_synthetic_frame_rgb(64, 48, counter=1, patch_rgb=(30, 180, 30)))
        f1 = FrameSample(1, 33.3, 64, 48, render_synthetic_frame_rgb(64, 48, counter=2, patch_rgb=(30, 180, 30)))
        f2 = FrameSample(2, 66.6, 64, 48, render_synthetic_frame_rgb(64, 48, counter=3, patch_rgb=(30, 180, 30)))
        self.assertEqual(assert_monotonic_motion([f0, f1, f2], min_distinct=3).status, AssertionStatus.PASS)

        frozen = assert_monotonic_motion([f0, f0, f0], min_distinct=2)
        self.assertEqual(frozen.status, AssertionStatus.FAIL)

    def test_zero_disclosure_catches_single_frame_sentinel_and_telemetry_leak(self):
        clean_frames = [_solid_frame(i, i * 16.6, (20, 40, 80)) for i in range(5)]
        clean_telemetry = [
            RoutingTelemetryEvent(timestamp_ms=i * 16.6, window_id=1, authorized=True, surface_kind="app")
            for i in range(5)
        ]
        self.assertEqual(
            assert_zero_disclosure(clean_frames, clean_telemetry, sentinel_rgb=SENTINEL_RGB).status,
            AssertionStatus.PASS,
        )

        # Single-frame pixel disclosure must FAIL
        leaked_frames = list(clean_frames)
        leaked_frames[2] = _solid_frame(2, 33.2, SENTINEL_RGB)
        res_pixel = assert_zero_disclosure(leaked_frames, clean_telemetry, sentinel_rgb=SENTINEL_RGB)
        self.assertEqual(res_pixel.status, AssertionStatus.FAIL)
        self.assertAlmostEqual(res_pixel.failure_time_ms or -1.0, 33.2, places=1)

        # Telemetry-only unauthorized leak (even if missed by 60 FPS video) must FAIL
        leaked_telemetry = list(clean_telemetry) + [
            RoutingTelemetryEvent(timestamp_ms=40.0, window_id=99, authorized=False, surface_kind="sentinel")
        ]
        res_telem = assert_zero_disclosure(clean_frames, leaked_telemetry, sentinel_rgb=SENTINEL_RGB)
        self.assertEqual(res_telem.status, AssertionStatus.FAIL)

    def test_input_attribution_catches_wrong_target_and_missing_events(self):
        expected = [
            {"window": "win-a", "kind": "text", "value": "zażółć"},
            {"window": "win-b", "kind": "text", "value": "gęślą"},
        ]
        observed_ok = [
            {"window": "win-a", "kind": "text", "value": "zażółć", "ts_ms": 10},
            {"window": "win-b", "kind": "text", "value": "gęślą", "ts_ms": 20},
        ]
        self.assertEqual(assert_input_attribution(expected, observed_ok).status, AssertionStatus.PASS)

        observed_leak = [
            {"window": "win-a", "kind": "text", "value": "zażółć", "ts_ms": 10},
            {"window": "win-a", "kind": "text", "value": "gęślą", "ts_ms": 20},
        ]
        bad = assert_input_attribution(expected, observed_leak)
        self.assertEqual(bad.status, AssertionStatus.FAIL)

    def test_geometry_and_dialog_catches_clipped_child(self):
        ok = assert_geometry_and_dialog(
            parent_bounds=(100, 100, 800, 600),
            child_bounds=(200, 200, 400, 300),
            viewport=(1920, 1080),
        )
        self.assertEqual(ok.status, AssertionStatus.PASS)

        clipped = assert_geometry_and_dialog(
            parent_bounds=(100, 100, 800, 600),
            child_bounds=(1700, 200, 400, 300),
            viewport=(1920, 1080),
        )
        self.assertEqual(clipped.status, AssertionStatus.FAIL)

    def test_presentation_cadence_verifies_60hz_and_120hz_clocks(self):
        timestamps_120 = [i * 8.333 for i in range(60)]
        ok_120 = assert_presentation_cadence(timestamps_120, target_fps=120.0, min_ratio=0.90)
        self.assertEqual(ok_120.status, AssertionStatus.PASS)

        timestamps_60 = [i * 16.666 for i in range(30)]
        fail_120 = assert_presentation_cadence(timestamps_60, target_fps=120.0, min_ratio=0.90)
        self.assertEqual(fail_120.status, AssertionStatus.FAIL)

    def test_clip_integrity_marks_truncated_or_blank_unverified(self):
        blank = [_solid_frame(i, i * 16.6, (0, 0, 0)) for i in range(5)]
        self.assertEqual(assert_clip_integrity(blank, expected_min_duration_ms=50.0).status, AssertionStatus.UNVERIFIED)

        short = [_solid_frame(0, 0.0, (40, 80, 120))]
        self.assertEqual(assert_clip_integrity(short, expected_min_duration_ms=500.0).status, AssertionStatus.UNVERIFIED)

        good = [_solid_frame(i, i * 33.3, (40, 80, 120)) for i in range(20)]
        self.assertEqual(assert_clip_integrity(good, expected_min_duration_ms=500.0).status, AssertionStatus.PASS)

    def test_fixture_session_tracks_two_windows_and_detects_accidental_close(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td) / "events.jsonl"
            session = FixtureSession(
                windows=[
                    FixtureWindowSpec(window_id="win-a", title="Fixture A", shape="circle"),
                    FixtureWindowSpec(window_id="win-b", title="Fixture B", shape="diamond"),
                ],
                ledger_path=ledger,
            )
            session.type_text("win-a", "zażółć gęślą jaźń")
            session.type_text("win-b", "local actor text")
            session.open_modal("win-a", "unsaved-dialog")
            session.close_window("win-a", intentional=True)
            self.assertFalse(session.window("win-a").is_open)
            self.assertTrue(session.window("win-b").is_open)
            self.assertEqual(session.window("win-b").text, "local actor text")
            self.assertEqual(session.accidental_closes, 0)

            session.close_window("win-b", intentional=False)
            self.assertEqual(session.accidental_closes, 1)
            lines = [json.loads(line) for line in ledger.read_text(encoding="utf-8").splitlines()]
            self.assertGreaterEqual(len(lines), 5)

    def test_seeded_defect_proof_catches_every_intentional_defect(self):
        proof = run_seeded_defect_proof()
        self.assertTrue(proof["clean_control_passed"])
        for name, detected in proof["defects_detected"].items():
            self.assertTrue(detected, f"seeded defect `{name}` was not caught")


if __name__ == "__main__":
    unittest.main()
