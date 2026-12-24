#!/usr/bin/env python3
"""Stdlib-only helper for recording RustDesk click-to-display latency and quality
measurements into the `RustDeskMeasurement` JSON schema consumed by
`quickmote-cli compare-rustdesk`.

Supports:
  - `--template`  : Emit a clean, ready-to-fill `RustDeskMeasurement` JSON template.
  - `--self-test` : Run built-in percentile, schema, and validation self-tests.
  - `--samples`   : Compute P50/P95/P99 latency percentiles from comma-separated ms samples
                    (or `--samples-file` with one sample per line) and emit JSON.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1


def nearest_rank_percentile(sorted_values: list[float], percentile: float) -> float:
    """Compute exact nearest-rank percentile on a non-empty ascending list."""
    if not sorted_values:
        raise ValueError("samples must not be empty")
    rank = math.ceil((percentile / 100.0) * len(sorted_values))
    idx = max(0, min(len(sorted_values) - 1, rank - 1))
    return sorted_values[idx]


def parse_sample_tokens(raw_tokens: list[str]) -> list[float]:
    """Parse finite non-negative millisecond samples from comma/whitespace tokens."""
    values: list[float] = []
    for token in raw_tokens:
        for piece in token.replace(",", " ").split():
            val = float(piece)
            if not math.isfinite(val) or val < 0.0:
                raise ValueError(f"invalid latency sample `{piece}`: must be finite and >= 0")
            values.append(val)
    if not values:
        raise ValueError("at least one latency sample in milliseconds is required")
    return values


def build_template_measurement() -> dict[str, Any]:
    """Return a clean, sanitized ready-to-fill RustDeskMeasurement JSON object."""
    return {
        "schema_version": SCHEMA_VERSION,
        "config": {
            "app_version": "1.x.x",
            "codec": "h264",
            "quality_mode": "balanced",
            "hardware_encode": True,
            "hardware_decode": True,
            "network_path": "tailscale-direct",
            "width": 1280,
            "height": 720,
            "fps": 60,
            "notes": "Record identical <ubuntu-host> -> <mac-host> Tailscale session settings here",
        },
        "p50_ms": 45.0,
        "p95_ms": 65.0,
        "p99_ms": 85.0,
        "longest_freeze_ms": 90.0,
        "quality": {
            "psnr_db": 40.0,
            "ssim": 0.97,
            "reference_edge_energy": 50.0,
            "candidate_edge_energy": 48.0,
            "sharpness_ratio": 0.96,
            "edge_contrast_retention": 0.95,
        },
    }


def build_measurement_from_samples(
    samples_ms: list[float],
    *,
    app_version: str,
    codec: str,
    quality_mode: str,
    hardware_encode: bool,
    hardware_decode: bool,
    network_path: str,
    width: int,
    height: int,
    fps: int,
    notes: str,
    longest_freeze_ms: float | None = None,
    quality: dict[str, float] | None = None,
) -> dict[str, Any]:
    """Aggregate click-to-display samples into a `RustDeskMeasurement` JSON dictionary."""
    if width <= 0 or height <= 0 or fps <= 0:
        raise ValueError("width, height, and fps must be greater than zero")
    ordered = sorted(samples_ms)
    p50 = round(nearest_rank_percentile(ordered, 50.0), 3)
    if p50 <= 0.0:
        raise ValueError("computed p50_ms must be greater than zero")
    p95 = round(nearest_rank_percentile(ordered, 95.0), 3)
    p99 = round(nearest_rank_percentile(ordered, 99.0), 3)
    freeze = round(
        ordered[-1] if longest_freeze_ms is None else longest_freeze_ms,
        3,
    )
    if not math.isfinite(freeze) or freeze < 0.0:
        raise ValueError("longest_freeze_ms must be finite and >= 0")

    return {
        "schema_version": SCHEMA_VERSION,
        "config": {
            "app_version": app_version,
            "codec": codec,
            "quality_mode": quality_mode,
            "hardware_encode": hardware_encode,
            "hardware_decode": hardware_decode,
            "network_path": network_path,
            "width": width,
            "height": height,
            "fps": fps,
            "notes": notes,
        },
        "p50_ms": p50,
        "p95_ms": p95,
        "p99_ms": p99,
        "longest_freeze_ms": freeze,
        "quality": quality,
    }


def run_self_test() -> dict[str, Any]:
    """Run deterministic internal checks covering template schema and percentile calculation."""
    tpl = build_template_measurement()
    assert tpl["schema_version"] == SCHEMA_VERSION
    assert tpl["config"]["width"] == 1280
    assert tpl["config"]["height"] == 720
    assert tpl["config"]["fps"] == 60
    assert tpl["p50_ms"] > 0.0
    assert tpl["quality"] is not None

    samples = parse_sample_tokens(["42.0, 48.0, 44.0, 52.0, 61.0, 45.0, 46.0, 47.0, 50.0, 82.0"])
    record = build_measurement_from_samples(
        samples,
        app_version="1.3.8",
        codec="h264",
        quality_mode="balanced",
        hardware_encode=True,
        hardware_decode=True,
        network_path="tailscale-direct",
        width=1920,
        height=1080,
        fps=60,
        notes="self-test",
        quality={
            "psnr_db": 40.5,
            "ssim": 0.975,
            "reference_edge_energy": 50.0,
            "candidate_edge_energy": 48.5,
            "sharpness_ratio": 0.97,
            "edge_contrast_retention": 0.96,
        },
    )
    assert record["p50_ms"] == 47.0, f"unexpected p50: {record['p50_ms']}"
    assert record["p95_ms"] == 82.0, f"unexpected p95: {record['p95_ms']}"
    assert record["p99_ms"] == 82.0, f"unexpected p99: {record['p99_ms']}"
    assert record["longest_freeze_ms"] == 82.0

    # Round-trip JSON serialization check (strict RFC 8259: allow_nan=False)
    encoded = json.dumps(record, indent=2, allow_nan=False)
    decoded = json.loads(encoded)
    assert decoded == record

    # Verify non-positive p50 is rejected consistently with Rust parser
    try:
        build_measurement_from_samples(
            [0.0, 0.0],
            app_version="1.3.8",
            codec="h264",
            quality_mode="balanced",
            hardware_encode=True,
            hardware_decode=True,
            network_path="tailscale-direct",
            width=1280,
            height=720,
            fps=60,
            notes="zero-check",
        )
        raise AssertionError("expected ValueError for zero p50_ms")
    except ValueError:
        pass

    return {
        "status": "PASS",
        "schema_version": SCHEMA_VERSION,
        "checks_passed": 5,
    }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Record RustDesk click-to-display timing and quality metrics in the "
            "RustDeskMeasurement JSON schema for `quickmote-cli compare-rustdesk`."
        )
    )
    parser.add_argument(
        "--template",
        action="store_true",
        help="Print a ready-to-fill RustDeskMeasurement JSON template to stdout and exit 0.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in verification checks and exit 0 on PASS.",
    )
    parser.add_argument(
        "--samples",
        action="append",
        default=[],
        help="Comma- or space-separated click-to-display latency samples in ms (repeatable).",
    )
    parser.add_argument(
        "--samples-file",
        type=Path,
        help="Optional text file containing latency samples in ms (one per line or comma-separated).",
    )
    parser.add_argument("--app-version", default="1.x.x", help="RustDesk application version.")
    parser.add_argument("--codec", default="h264", help="Active RustDesk codec (e.g. h264, vp9).")
    parser.add_argument(
        "--quality-mode",
        default="balanced",
        help="Active RustDesk quality preset (e.g. balanced, good, low).",
    )
    parser.add_argument(
        "--hardware-encode",
        dest="hardware_encode",
        action="store_true",
        default=True,
        help="Mark RustDesk host hardware encoding as enabled (default).",
    )
    parser.add_argument(
        "--no-hardware-encode",
        dest="hardware_encode",
        action="store_false",
        help="Mark RustDesk host hardware encoding as disabled.",
    )
    parser.add_argument(
        "--hardware-decode",
        dest="hardware_decode",
        action="store_true",
        default=True,
        help="Mark RustDesk client hardware decoding as enabled (default).",
    )
    parser.add_argument(
        "--no-hardware-decode",
        dest="hardware_decode",
        action="store_false",
        help="Mark RustDesk client hardware decoding as disabled.",
    )
    parser.add_argument(
        "--network-path",
        default="tailscale-direct",
        help="Network path label matching Quickmote (default: tailscale-direct).",
    )
    parser.add_argument("--width", type=int, default=1280, help="Stream width in pixels.")
    parser.add_argument("--height", type=int, default=720, help="Stream height in pixels.")
    parser.add_argument("--fps", type=int, default=60, help="Target frame rate in FPS.")
    parser.add_argument(
        "--longest-freeze-ms",
        type=float,
        default=None,
        help="Optional explicit longest visual freeze in ms (defaults to max sample).",
    )
    parser.add_argument("--notes", default="", help="Sanitized measurement notes.")
    parser.add_argument("--psnr-db", type=float, default=None, help="Optional measured PSNR in dB.")
    parser.add_argument("--ssim", type=float, default=None, help="Optional measured SSIM.")
    parser.add_argument(
        "--sharpness-ratio",
        type=float,
        default=None,
        help="Optional measured Sobel text sharpness ratio.",
    )
    parser.add_argument(
        "--edge-contrast-retention",
        type=float,
        default=None,
        help="Optional strong-edge contrast retention in [0.0, 1.0].",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="Optional file path to write JSON output instead of stdout.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    if args.self_test:
        result = run_self_test()
        print(json.dumps(result, indent=2, allow_nan=False))
        return 0

    if args.template:
        payload = json.dumps(build_template_measurement(), indent=2, allow_nan=False) + "\n"
        if args.output is not None:
            args.output.write_text(payload, encoding="utf-8")
        else:
            sys.stdout.write(payload)
        return 0

    raw_tokens = list(args.samples)
    if args.samples_file is not None:
        raw_tokens.append(args.samples_file.read_text(encoding="utf-8"))
    if not raw_tokens:
        sys.stderr.write(
            "error: pass `--template`, `--self-test`, or latency samples via `--samples` / `--samples-file`\n"
        )
        return 2

    try:
        samples = parse_sample_tokens(raw_tokens)
        quality: dict[str, float] | None = None
        quality_fields = (args.psnr_db, args.ssim, args.sharpness_ratio)
        if any(v is not None for v in quality_fields):
            if not all(v is not None for v in quality_fields):
                raise ValueError(
                    "when providing visual quality, specify all of --psnr-db, --ssim, and --sharpness-ratio"
                )
            psnr_db = float(args.psnr_db)
            ssim = float(args.ssim)
            sharpness_ratio = float(args.sharpness_ratio)
            retention = (
                float(args.edge_contrast_retention)
                if args.edge_contrast_retention is not None
                else max(0.0, min(1.0, sharpness_ratio))
            )
            if not math.isfinite(psnr_db) or psnr_db < 0.0:
                raise ValueError("--psnr-db must be finite and >= 0")
            if not math.isfinite(ssim) or not (-1.0 <= ssim <= 1.0):
                raise ValueError("--ssim must be finite and within [-1.0, 1.0]")
            if not math.isfinite(sharpness_ratio) or sharpness_ratio < 0.0:
                raise ValueError("--sharpness-ratio must be finite and >= 0")
            if not math.isfinite(retention) or not (0.0 <= retention <= 1.0):
                raise ValueError("--edge-contrast-retention must be finite and within [0.0, 1.0]")
            quality = {
                "psnr_db": round(psnr_db, 3),
                "ssim": round(ssim, 3),
                "reference_edge_energy": 0.0,
                "candidate_edge_energy": 0.0,
                "sharpness_ratio": round(sharpness_ratio, 3),
                "edge_contrast_retention": round(retention, 3),
            }

        measurement = build_measurement_from_samples(
            samples,
            app_version=args.app_version,
            codec=args.codec,
            quality_mode=args.quality_mode,
            hardware_encode=args.hardware_encode,
            hardware_decode=args.hardware_decode,
            network_path=args.network_path,
            width=args.width,
            height=args.height,
            fps=args.fps,
            notes=args.notes,
            longest_freeze_ms=args.longest_freeze_ms,
            quality=quality,
        )
    except ValueError as exc:
        sys.stderr.write(f"error: {exc}\n")
        return 2

    payload = json.dumps(measurement, indent=2, allow_nan=False) + "\n"
    if args.output is not None:
        args.output.write_text(payload, encoding="utf-8")
    else:
        sys.stdout.write(payload)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
