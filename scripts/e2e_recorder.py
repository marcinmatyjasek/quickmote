#!/usr/bin/env python3
"""Sanitized viewer/display recorder for Quickmote Video E2E runs.

Supports writing real H.264 MP4 recordings from rendered client RGB24 frames, native macOS
window/region capture, or Linux Xvfb/Wayland displays while storing only synthetic test content
and cleaning up test-owned processes reliably.
"""

from __future__ import annotations

import json
from pathlib import Path
import subprocess
from typing import Any, Sequence


def encode_rgb_frames_to_mp4(
    frames_rgb: Sequence[bytes],
    output_mp4: Path,
    *,
    width: int,
    height: int,
    fps: int = 10,
) -> dict[str, Any]:
    """Encodes a sequence of rendered RGB24 frames into an H.264 MP4 clip with coverage metadata."""
    output_mp4.parent.mkdir(parents=True, exist_ok=True)
    if not frames_rgb:
        raise ValueError("cannot encode empty frame list")

    cmd = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-preset",
        "ultrafast",
        "-movflags",
        "+faststart",
        str(output_mp4),
    ]
    raw_blob = b"".join(frames_rgb)
    proc = subprocess.run(cmd, input=raw_blob, capture_output=True, check=False, timeout=60)
    if proc.returncode != 0:
        raise RuntimeError(f"ffmpeg failed ({proc.returncode}): {proc.stderr.decode('utf-8', 'replace')}")

    return {
        "output": str(output_mp4),
        "width": width,
        "height": height,
        "fps": fps,
        "frames_encoded": len(frames_rgb),
        "duration_ms": round(((len(frames_rgb) - 1) * 1000.0) / max(1, fps), 2),
        "bytes": output_mp4.stat().st_size,
    }


def save_frame_as_png(frame_rgb: bytes, output_png: Path, *, width: int, height: int) -> None:
    """Saves a single sanitized RGB24 frame as a PNG screenshot via ffmpeg."""
    output_png.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-i",
        "-",
        "-frames:v",
        "1",
        str(output_png),
    ]
    proc = subprocess.run(cmd, input=frame_rgb, capture_output=True, check=False, timeout=30)
    if proc.returncode != 0:
        raise RuntimeError(f"ffmpeg png export failed: {proc.stderr.decode('utf-8', 'replace')}")


def write_evidence_bundle(
    out_dir: Path,
    *,
    frames_rgb: Sequence[bytes],
    width: int,
    height: int,
    fps: int,
    events: Sequence[dict[str, Any]],
    assertions: Sequence[dict[str, Any]],
    metadata: dict[str, Any],
) -> dict[str, Any]:
    """Writes a complete sanitized Video E2E evidence directory (`viewer.mp4`, `events.jsonl`, `assertions.json`)."""
    out_dir.mkdir(parents=True, exist_ok=True)
    mp4_path = out_dir / "viewer.mp4"
    coverage = encode_rgb_frames_to_mp4(frames_rgb, mp4_path, width=width, height=height, fps=fps)

    events_path = out_dir / "events.jsonl"
    events_path.write_text(
        "".join(json.dumps(ev, ensure_ascii=False) + "\n" for ev in events),
        encoding="utf-8",
    )

    payload = {
        "metadata": metadata,
        "coverage": coverage,
        "assertions": list(assertions),
    }
    (out_dir / "assertions.json").write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return payload
