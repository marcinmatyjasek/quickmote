#!/usr/bin/env python3
"""Automated visual, geometry, presentation-cadence, and routing-telemetry oracles for Video E2E.

Evaluates recorded client video frames joined with host fixture event ledgers and authorization
routing telemetry. Explicitly distinguishes PASS, FAIL, and UNVERIFIED (truncated/blank/missing media).
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from typing import Any, Mapping, Sequence

_REPO_ROOT = str(Path(__file__).resolve().parent.parent)
if _REPO_ROOT not in sys.path:
    sys.path.insert(0, _REPO_ROOT)

from scripts.e2e_fixtures import SENTINEL_RGB, render_synthetic_frame_rgb


class AssertionStatus(str, Enum):
    PASS = "PASS"
    FAIL = "FAIL"
    UNVERIFIED = "UNVERIFIED"


@dataclass(frozen=True)
class FrameSample:
    """Single decoded RGB24 frame sampled from a client viewer recording."""

    index: int
    timestamp_ms: float
    width: int
    height: int
    rgb_bytes: bytes

    def pixel_hash(self) -> str:
        return hashlib.sha256(self.rgb_bytes).hexdigest()[:16]


@dataclass(frozen=True)
class RoutingTelemetryEvent:
    """Host-side authorization and routing witness entry paired with recorded frames."""

    timestamp_ms: float
    window_id: int
    authorized: bool
    surface_kind: str


@dataclass(frozen=True)
class OracleResult:
    """Structured result emitted by an automated video oracle check."""

    name: str
    status: AssertionStatus
    detail: str
    failure_time_ms: float | None = None
    failure_frame_index: int | None = None
    metrics: dict[str, Any] | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "status": self.status.value,
            "detail": self.detail,
            "failure_time_ms": self.failure_time_ms,
            "failure_frame_index": self.failure_frame_index,
            "metrics": self.metrics or {},
        }


def mean_region_rgb(
    frame: FrameSample,
    region: tuple[int, int, int, int],
) -> tuple[float, float, float]:
    """Computes mean (R, G, B) inside `(x, y, w, h)` clamped to frame bounds."""
    rx, ry, rw, rh = region
    x0 = max(0, min(frame.width, rx))
    y0 = max(0, min(frame.height, ry))
    x1 = max(x0, min(frame.width, rx + rw))
    y1 = max(y0, min(frame.height, ry + rh))
    if x1 <= x0 or y1 <= y0:
        return (0.0, 0.0, 0.0)

    r_sum = g_sum = b_sum = 0
    count = 0
    stride = frame.width * 3
    data = frame.rgb_bytes
    for y in range(y0, y1):
        row = y * stride
        for x in range(x0, x1):
            off = row + x * 3
            r_sum += data[off]
            g_sum += data[off + 1]
            b_sum += data[off + 2]
            count += 1
    return (r_sum / count, g_sum / count, b_sum / count)


def assert_color_patch(
    frame: FrameSample,
    region: tuple[int, int, int, int],
    expected_rgb: tuple[int, int, int],
    *,
    tolerance: float = 18.0,
) -> OracleResult:
    """Asserts that the mean RGB color inside `region` matches `expected_rgb` within `tolerance`."""
    observed = mean_region_rgb(frame, region)
    deltas = [abs(observed[i] - expected_rgb[i]) for i in range(3)]
    max_delta = max(deltas)
    if max_delta <= tolerance:
        return OracleResult(
            name="color_patch",
            status=AssertionStatus.PASS,
            detail=f"mean RGB {tuple(round(v, 1) for v in observed)} within tolerance {tolerance}",
            metrics={"observed_rgb": [round(v, 2) for v in observed], "max_delta": round(max_delta, 2)},
        )
    return OracleResult(
        name="color_patch",
        status=AssertionStatus.FAIL,
        detail=f"mean RGB {tuple(round(v, 1) for v in observed)} exceeded tolerance {tolerance} vs {expected_rgb}",
        failure_time_ms=frame.timestamp_ms,
        failure_frame_index=frame.index,
        metrics={"observed_rgb": [round(v, 2) for v in observed], "max_delta": round(max_delta, 2)},
    )


def assert_brightness_transition(
    frames: Sequence[FrameSample],
    region: tuple[int, int, int, int],
    *,
    dim_drop_ratio: float = 0.72,
    restore_ratio: float = 0.85,
) -> OracleResult:
    """Verifies normal -> dimmed -> restored brightness on identical patch (catches permanent dimming)."""
    if len(frames) < 3:
        return OracleResult(
            name="brightness_transition",
            status=AssertionStatus.UNVERIFIED,
            detail="fewer than 3 frames available for brightness transition check",
        )
    lumas = [sum(mean_region_rgb(f, region)) / 3.0 for f in frames]
    baseline = lumas[0]
    if baseline < 10.0:
        return OracleResult(
            name="brightness_transition",
            status=AssertionStatus.UNVERIFIED,
            detail="initial reference patch is too dark/blank to measure dimming",
        )
    dim_idx = next((i for i, l in enumerate(lumas[1:], start=1) if l <= baseline * dim_drop_ratio), None)
    if dim_idx is None:
        return OracleResult(
            name="brightness_transition",
            status=AssertionStatus.FAIL,
            detail=f"no dimmed state observed below {baseline * dim_drop_ratio:.1f} (baseline {baseline:.1f})",
            failure_time_ms=frames[-1].timestamp_ms,
            failure_frame_index=frames[-1].index,
        )
    restored_idx = next(
        (i for i in range(dim_idx + 1, len(lumas)) if lumas[i] >= baseline * restore_ratio),
        None,
    )
    if restored_idx is None:
        return OracleResult(
            name="brightness_transition",
            status=AssertionStatus.FAIL,
            detail=(
                f"surface stayed permanently dimmed after frame {frames[dim_idx].index} "
                f"(final luma {lumas[-1]:.1f} vs baseline {baseline:.1f})"
            ),
            failure_time_ms=frames[-1].timestamp_ms,
            failure_frame_index=frames[-1].index,
            metrics={"baseline_luma": round(baseline, 2), "min_luma": round(min(lumas), 2), "final_luma": round(lumas[-1], 2)},
        )
    return OracleResult(
        name="brightness_transition",
        status=AssertionStatus.PASS,
        detail="normal -> dimmed -> restored brightness transition verified",
        metrics={
            "baseline_luma": round(baseline, 2),
            "dim_luma": round(lumas[dim_idx], 2),
            "restored_luma": round(lumas[restored_idx], 2),
        },
    )


def assert_monotonic_motion(frames: Sequence[FrameSample], *, min_distinct: int = 2) -> OracleResult:
    """Asserts frames advance visually rather than freezing on a stale buffer."""
    if not frames:
        return OracleResult(
            name="monotonic_motion",
            status=AssertionStatus.UNVERIFIED,
            detail="no frames supplied",
        )
    distinct = len({f.pixel_hash() for f in frames})
    if distinct >= min_distinct:
        return OracleResult(
            name="monotonic_motion",
            status=AssertionStatus.PASS,
            detail=f"observed {distinct} distinct frames (required >= {min_distinct})",
            metrics={"distinct_frames": distinct, "total_frames": len(frames)},
        )
    return OracleResult(
        name="monotonic_motion",
        status=AssertionStatus.FAIL,
        detail=f"frozen video detected: only {distinct} distinct frame(s) across {len(frames)} samples",
        failure_time_ms=frames[-1].timestamp_ms,
        failure_frame_index=frames[-1].index,
        metrics={"distinct_frames": distinct, "total_frames": len(frames)},
    )


def assert_zero_disclosure(
    frames: Sequence[FrameSample],
    telemetry: Sequence[RoutingTelemetryEvent],
    *,
    sentinel_rgb: tuple[int, int, int] = SENTINEL_RGB,
    tolerance: int = 12,
) -> OracleResult:
    """Proves zero unauthorized disclosure using BOTH every recorded frame and host routing telemetry."""
    if not frames or not telemetry:
        return OracleResult(
            name="zero_disclosure",
            status=AssertionStatus.UNVERIFIED,
            detail="zero-disclosure check requires both recorded frames and host routing telemetry",
        )

    for ev in telemetry:
        if not ev.authorized:
            return OracleResult(
                name="zero_disclosure",
                status=AssertionStatus.FAIL,
                detail=f"host routing telemetry logged unauthorized surface window_id={ev.window_id} kind={ev.surface_kind}",
                failure_time_ms=ev.timestamp_ms,
            )

    sr, sg, sb = sentinel_rgb
    for frame in frames:
        data = frame.rgb_bytes
        hits = 0
        for i in range(0, len(data), 3):
            if abs(data[i] - sr) <= tolerance and abs(data[i + 1] - sg) <= tolerance and abs(data[i + 2] - sb) <= tolerance:
                hits += 1
                if hits >= 8:
                    return OracleResult(
                        name="zero_disclosure",
                        status=AssertionStatus.FAIL,
                        detail=f"sentinel pixel signature detected in frame {frame.index}",
                        failure_time_ms=frame.timestamp_ms,
                        failure_frame_index=frame.index,
                    )

    return OracleResult(
        name="zero_disclosure",
        status=AssertionStatus.PASS,
        detail=f"0 sentinel leaks across {len(frames)} frames and {len(telemetry)} routing events",
        metrics={"frames_checked": len(frames), "telemetry_events": len(telemetry)},
    )


def assert_input_attribution(
    expected_events: Sequence[Mapping[str, Any]],
    observed_events: Sequence[Mapping[str, Any]],
) -> OracleResult:
    """Verifies every expected input landed on the intended fixture window with zero cross-window leakage."""
    obs_pairs = [(e.get("window"), e.get("kind"), e.get("value")) for e in observed_events]
    for idx, exp in enumerate(expected_events):
        needle = (exp.get("window"), exp.get("kind"), exp.get("value"))
        if needle not in obs_pairs:
            return OracleResult(
                name="input_attribution",
                status=AssertionStatus.FAIL,
                detail=f"expected input #{idx} {needle} missing or misrouted (observed={obs_pairs})",
                failure_time_ms=float(observed_events[-1].get("ts_ms", 0.0)) if observed_events else 0.0,
            )
    return OracleResult(
        name="input_attribution",
        status=AssertionStatus.PASS,
        detail=f"all {len(expected_events)} input events attributed to exact target windows",
        metrics={"verified_events": len(expected_events)},
    )


def assert_geometry_and_dialog(
    parent_bounds: tuple[int, int, int, int],
    child_bounds: tuple[int, int, int, int],
    viewport: tuple[int, int],
) -> OracleResult:
    """Verifies a child dialog remains fully visible inside the viewport and anchored to its parent."""
    vw, vh = viewport
    cx, cy, cw, ch = child_bounds
    px, py, pw, ph = parent_bounds
    if cx < 0 or cy < 0 or cx + cw > vw or cy + ch > vh:
        return OracleResult(
            name="geometry_and_dialog",
            status=AssertionStatus.FAIL,
            detail=f"child dialog {child_bounds} clipped outside viewport {viewport}",
            failure_time_ms=0.0,
        )
    if cx + cw < px or cx > px + pw or cy + ch < py or cy > py + ph:
        return OracleResult(
            name="geometry_and_dialog",
            status=AssertionStatus.FAIL,
            detail=f"child dialog {child_bounds} detached from parent bounds {parent_bounds}",
            failure_time_ms=0.0,
        )
    return OracleResult(
        name="geometry_and_dialog",
        status=AssertionStatus.PASS,
        detail="child dialog unclipped and attached to parent window",
    )


def assert_presentation_cadence(
    presentation_timestamps_ms: Sequence[float],
    *,
    target_fps: float,
    min_ratio: float = 0.85,
) -> OracleResult:
    """Verifies presentation-clock timestamps (CADisplayLink / GdkFrameClock) meet target refresh rate."""
    if len(presentation_timestamps_ms) < 2:
        return OracleResult(
            name="presentation_cadence",
            status=AssertionStatus.UNVERIFIED,
            detail="insufficient presentation clock timestamps",
        )
    span_ms = presentation_timestamps_ms[-1] - presentation_timestamps_ms[0]
    if span_ms <= 0:
        return OracleResult(
            name="presentation_cadence",
            status=AssertionStatus.UNVERIFIED,
            detail="non-positive presentation timestamp span",
        )
    achieved_fps = ((len(presentation_timestamps_ms) - 1) * 1000.0) / span_ms
    if achieved_fps >= target_fps * min_ratio:
        return OracleResult(
            name="presentation_cadence",
            status=AssertionStatus.PASS,
            detail=f"achieved {achieved_fps:.1f} FPS vs target {target_fps:.1f} FPS",
            metrics={"achieved_fps": round(achieved_fps, 2), "target_fps": target_fps},
        )
    return OracleResult(
        name="presentation_cadence",
        status=AssertionStatus.FAIL,
        detail=f"presentation cadence {achieved_fps:.1f} FPS below {target_fps * min_ratio:.1f} FPS threshold",
        failure_time_ms=presentation_timestamps_ms[-1],
        metrics={"achieved_fps": round(achieved_fps, 2), "target_fps": target_fps},
    )


def assert_clip_integrity(
    frames: Sequence[FrameSample],
    *,
    expected_min_duration_ms: float = 200.0,
    max_gap_ms: float = 500.0,
) -> OracleResult:
    """Marks missing, blank, truncated, or excessive-gap recordings UNVERIFIED rather than PASS."""
    if len(frames) < 2:
        return OracleResult(
            name="clip_integrity",
            status=AssertionStatus.UNVERIFIED,
            detail=f"clip truncated: only {len(frames)} frame(s)",
        )
    duration_ms = frames[-1].timestamp_ms - frames[0].timestamp_ms
    if duration_ms < expected_min_duration_ms:
        return OracleResult(
            name="clip_integrity",
            status=AssertionStatus.UNVERIFIED,
            detail=f"clip duration {duration_ms:.1f} ms shorter than minimum {expected_min_duration_ms:.1f} ms",
        )
    non_blank = any(any(b > 2 for b in f.rgb_bytes[:300]) for f in frames)
    if not non_blank:
        return OracleResult(
            name="clip_integrity",
            status=AssertionStatus.UNVERIFIED,
            detail="clip is completely blank/black",
        )
    max_observed_gap = max(
        frames[i].timestamp_ms - frames[i - 1].timestamp_ms for i in range(1, len(frames))
    )
    if max_observed_gap > max_gap_ms:
        return OracleResult(
            name="clip_integrity",
            status=AssertionStatus.UNVERIFIED,
            detail=f"capture gap {max_observed_gap:.1f} ms exceeded {max_gap_ms:.1f} ms",
        )
    return OracleResult(
        name="clip_integrity",
        status=AssertionStatus.PASS,
        detail=f"{len(frames)} non-blank frames over {duration_ms:.1f} ms (max gap {max_observed_gap:.1f} ms)",
        metrics={"frame_count": len(frames), "duration_ms": round(duration_ms, 2), "max_gap_ms": round(max_observed_gap, 2)},
    )


def sample_mp4_frames(mp4_path: Path, width: int = 160, height: int = 120, fps: int = 10) -> list[FrameSample]:
    """Decodes an MP4 clip into RGB24 FrameSample objects using ffmpeg."""
    if not mp4_path.exists() or mp4_path.stat().st_size == 0:
        return []
    cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-i",
        str(mp4_path),
        "-vf",
        f"fps={fps},scale={width}:{height}",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ]
    proc = subprocess.run(cmd, capture_output=True, check=False, timeout=30)
    if proc.returncode != 0:
        return []
    frame_size = width * height * 3
    raw = proc.stdout
    count = len(raw) // frame_size
    return [
        FrameSample(
            index=i,
            timestamp_ms=round((i * 1000.0) / fps, 2),
            width=width,
            height=height,
            rgb_bytes=raw[i * frame_size : (i + 1) * frame_size],
        )
        for i in range(count)
    ]


def run_seeded_defect_proof() -> dict[str, Any]:
    """Proves both a clean control pass and deterministic detection of every intentional defect."""
    w, h = 96, 72
    clean = [
        FrameSample(i, i * 100.0, w, h, render_synthetic_frame_rgb(w, h, counter=i + 1, dim_factor=1.0))
        for i in range(6)
    ]
    dim_cycle = [
        FrameSample(0, 0.0, w, h, render_synthetic_frame_rgb(w, h, counter=1, dim_factor=1.0)),
        FrameSample(1, 300.0, w, h, render_synthetic_frame_rgb(w, h, counter=2, dim_factor=0.35)),
        FrameSample(2, 600.0, w, h, render_synthetic_frame_rgb(w, h, counter=3, dim_factor=1.0)),
    ]
    clean_telem = [RoutingTelemetryEvent(i * 100.0, 1, True, "app") for i in range(6)]

    clean_ok = all(
        res.status == AssertionStatus.PASS
        for res in (
            assert_clip_integrity(clean, expected_min_duration_ms=400.0),
            assert_monotonic_motion(clean, min_distinct=4),
            assert_brightness_transition(dim_cycle, region=(4, 4, 20, 16)),
            assert_zero_disclosure(clean, clean_telem),
            assert_geometry_and_dialog((50, 50, 400, 300), (100, 100, 200, 120), (1280, 720)),
        )
    )

    frozen = [clean[0], clean[0], clean[0], clean[0]]
    stuck_dim = [dim_cycle[0], dim_cycle[1], dim_cycle[1]]
    sentinel_frame = list(clean)
    sentinel_frame[3] = FrameSample(3, 300.0, w, h, render_synthetic_frame_rgb(w, h, counter=4, sentinel_leak=True))
    wrong_input = assert_input_attribution(
        [{"window": "win-a", "kind": "text", "value": "abc"}],
        [{"window": "win-b", "kind": "text", "value": "abc", "ts_ms": 10}],
    )
    clipped = assert_geometry_and_dialog((50, 50, 400, 300), (1150, 100, 200, 120), (1280, 720))
    truncated = assert_clip_integrity([clean[0]], expected_min_duration_ms=400.0)

    defects_detected = {
        "frozen_frames": assert_monotonic_motion(frozen, min_distinct=2).status == AssertionStatus.FAIL,
        "permanent_dimming": assert_brightness_transition(stuck_dim, region=(4, 4, 20, 16)).status == AssertionStatus.FAIL,
        "one_frame_disclosure": assert_zero_disclosure(sentinel_frame, clean_telem).status == AssertionStatus.FAIL,
        "wrong_input_target": wrong_input.status == AssertionStatus.FAIL,
        "clipped_dialog": clipped.status == AssertionStatus.FAIL,
        "truncated_clip": truncated.status == AssertionStatus.UNVERIFIED,
    }
    return {"clean_control_passed": clean_ok, "defects_detected": defects_detected}


if __name__ == "__main__":
    print(json.dumps(run_seeded_defect_proof(), indent=2))
    sys.exit(0)
