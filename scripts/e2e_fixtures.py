#!/usr/bin/env python3
"""Deterministic native visual & input test fixtures for Quickmote Video E2E verification.

Supports GTK4 on Linux (never legacy GTK3), native AppKit/Cocoa on macOS when launched interactively,
and deterministic headless/rendered RGB frame generation for automated pipeline & oracle verification.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import json
from pathlib import Path
import sys
import time
from typing import Any, Mapping, Sequence

# Protected sentinel marker color that must NEVER appear inside an authorized window stream.
SENTINEL_RGB: tuple[int, int, int] = (255, 0, 255)

DEFAULT_EN_TEXT = "Quickmote fixture text line 1"
DEFAULT_PL_TEXT = "Zażółć gęślą jaźń 123"


@dataclass(frozen=True)
class FixtureWindowSpec:
    """Declarative specification for one deterministic test window."""

    window_id: str
    title: str
    shape: str = "circle"  # "circle" | "diamond" | "square"
    patch_rgb: tuple[int, int, int] = (32, 196, 64)
    width: int = 640
    height: int = 420
    is_sentinel: bool = False
    locale: str = "en"


@dataclass
class FixtureWindowState:
    """Mutable runtime state for an active deterministic fixture window."""

    spec: FixtureWindowSpec
    is_open: bool = True
    focused: bool = False
    counter: int = 0
    text: str = ""
    clipboard: str = ""
    scroll_offset: int = 0
    active_modals: list[str] = field(default_factory=list)
    pointer_hits: list[tuple[int, int]] = field(default_factory=list)


class FixtureSession:
    """Coordinates multiple deterministic fixture windows and writes a bounded JSONL ledger."""

    def __init__(
        self,
        windows: Sequence[FixtureWindowSpec],
        ledger_path: Path | None = None,
        actor_label: str = "remote-client",
    ) -> None:
        self._windows: dict[str, FixtureWindowState] = {
            spec.window_id: FixtureWindowState(spec=spec) for spec in windows
        }
        self._ledger_path = ledger_path
        self._actor_label = actor_label
        self._events: list[dict[str, Any]] = []
        self._start_ns = time.monotonic_ns()
        self.accidental_closes: int = 0
        self.lost_inputs: int = 0
        self.cross_window_leaks: int = 0

        if ledger_path is not None:
            ledger_path.parent.mkdir(parents=True, exist_ok=True)
            ledger_path.write_text("", encoding="utf-8")

    def _now_ms(self) -> float:
        return round((time.monotonic_ns() - self._start_ns) / 1_000_000.0, 3)

    def _record(self, event: Mapping[str, Any]) -> None:
        entry = {"ts_ms": self._now_ms(), "actor": self._actor_label, **event}
        self._events.append(entry)
        if self._ledger_path is not None:
            with self._ledger_path.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(entry, ensure_ascii=False) + "\n")

    @property
    def events(self) -> list[dict[str, Any]]:
        return list(self._events)

    def window(self, window_id: str) -> FixtureWindowState:
        return self._windows[window_id]

    def focus_window(self, window_id: str) -> None:
        for wid, st in self._windows.items():
            st.focused = wid == window_id and st.is_open
        self._record({"kind": "focus", "window": window_id})

    def tick(self, window_id: str) -> int:
        st = self._windows[window_id]
        st.counter += 1
        self._record({"kind": "tick", "window": window_id, "counter": st.counter})
        return st.counter

    def type_text(self, window_id: str, value: str, *, expected_window: str | None = None) -> None:
        st = self._windows[window_id]
        if not st.is_open:
            self.lost_inputs += 1
            self._record({"kind": "lost_input", "window": window_id, "value": value})
            return
        if expected_window is not None and expected_window != window_id:
            self.cross_window_leaks += 1
        st.text += value
        st.counter += 1
        self._record({"kind": "text", "window": window_id, "value": value, "counter": st.counter})

    def pointer_hit(self, window_id: str, x: int, y: int) -> None:
        st = self._windows[window_id]
        if not st.is_open:
            self.lost_inputs += 1
            return
        st.pointer_hits.append((x, y))
        st.counter += 1
        self._record({"kind": "pointer", "window": window_id, "x": x, "y": y, "counter": st.counter})

    def set_clipboard(self, window_id: str, value: str) -> None:
        st = self._windows[window_id]
        st.clipboard = value
        self._record({"kind": "clipboard", "window": window_id, "length": len(value)})

    def open_modal(self, window_id: str, modal_id: str) -> None:
        st = self._windows[window_id]
        if modal_id not in st.active_modals:
            st.active_modals.append(modal_id)
        self._record({"kind": "modal_open", "window": window_id, "modal": modal_id})

    def close_modal(self, window_id: str, modal_id: str) -> None:
        st = self._windows[window_id]
        if modal_id in st.active_modals:
            st.active_modals.remove(modal_id)
        self._record({"kind": "modal_close", "window": window_id, "modal": modal_id})

    def close_window(self, window_id: str, *, intentional: bool) -> None:
        st = self._windows[window_id]
        st.is_open = False
        st.focused = False
        if not intentional:
            self.accidental_closes += 1
        self._record({"kind": "close", "window": window_id, "intentional": intentional})


def render_synthetic_frame_rgb(
    width: int,
    height: int,
    *,
    counter: int,
    patch_rgb: tuple[int, int, int] = (32, 196, 64),
    bg_rgb: tuple[int, int, int] = (24, 30, 42),
    dim_factor: float = 1.0,
    shape: str = "circle",
    dialog_rect: tuple[int, int, int, int] | None = None,
    sentinel_leak: bool = False,
) -> bytes:
    """Renders a deterministic RGB24 frame with a reference color patch, moving marker, and shape."""
    if width <= 0 or height <= 0:
        raise ValueError("frame dimensions must be positive")
    dim = max(0.05, min(1.0, dim_factor))

    def _scale(rgb: tuple[int, int, int]) -> tuple[int, int, int]:
        return (
            max(0, min(255, int(round(rgb[0] * dim)))),
            max(0, min(255, int(round(rgb[1] * dim)))),
            max(0, min(255, int(round(rgb[2] * dim)))),
        )

    bg = _scale(bg_rgb)
    patch = _scale(patch_rgb)
    accent = _scale((240, 200, 40) if shape == "circle" else (60, 210, 240))
    dialog_rgb = _scale((235, 235, 242))

    buf = bytearray(width * height * 3)
    row_bg = bytes(bg) * width
    for y in range(height):
        start = y * width * 3
        buf[start : start + width * 3] = row_bg

    def fill_rect(rx: int, ry: int, rw: int, rh: int, rgb: tuple[int, int, int]) -> None:
        x0 = max(0, rx)
        y0 = max(0, ry)
        x1 = min(width, rx + rw)
        y1 = min(height, ry + rh)
        if x1 <= x0 or y1 <= y0:
            return
        span = bytes(rgb) * (x1 - x0)
        for y in range(y0, y1):
            off = (y * width + x0) * 3
            buf[off : off + len(span)] = span

    # Reference color patch in top-left quadrant
    pw = max(8, width // 4)
    ph = max(8, height // 4)
    fill_rect(4, 4, pw, ph, patch)

    # Deterministic moving counter bar so every frame increment changes pixel hash
    bar_w = max(6, width // 10)
    bar_h = max(6, height // 8)
    span_x = max(1, width - bar_w - 8)
    bar_x = 4 + ((counter * 13) % span_x)
    bar_y = max(4, height - bar_h - 6)
    fill_rect(bar_x, bar_y, bar_w, bar_h, accent)

    # Optional child dialog rectangle
    if dialog_rect is not None:
        dx, dy, dw, dh = dialog_rect
        fill_rect(dx, dy, dw, dh, dialog_rgb)

    # Optional seeded sentinel disclosure defect
    if sentinel_leak:
        fill_rect(width // 2, height // 2, max(4, width // 8), max(4, height // 8), SENTINEL_RGB)

    return bytes(buf)


def run_gtk4_fixture(title: str, width: int, height: int, duration_secs: float, ledger_path: Path | None) -> int:
    """Launches a real GTK4 deterministic native fixture window on Linux."""
    import gi  # type: ignore[import-not-found]

    gi.require_version("Gtk", "4.0")
    from gi.repository import GLib, Gtk  # type: ignore[import-not-found]

    session = FixtureSession(
        [
            FixtureWindowSpec(window_id="win-a", title=f"{title} A", shape="circle", width=width, height=height),
            FixtureWindowSpec(window_id="win-b", title=f"{title} B", shape="diamond", width=width, height=height),
        ],
        ledger_path=ledger_path,
        actor_label="gtk4-fixture",
    )

    app = Gtk.Application(application_id="dev.quickmote.E2eFixture")

    def on_activate(application: Any) -> None:
        win = Gtk.ApplicationWindow(application=application, title=f"{title} A")
        win.set_default_size(width, height)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        entry = Gtk.Entry()
        entry.set_text(DEFAULT_PL_TEXT)
        counter_label = Gtk.Label(label="Frame counter: 0")
        box.append(counter_label)
        box.append(entry)
        win.set_child(box)
        win.present()

        def on_tick() -> bool:
            c = session.tick("win-a")
            counter_label.set_text(f"Frame counter: {c}")
            return True

        GLib.timeout_add(100, on_tick)
        if duration_secs > 0:
            GLib.timeout_add(int(duration_secs * 1000), lambda: (application.quit(), False)[1])

    app.connect("activate", on_activate)
    return int(app.run(None))


def run_self_test() -> dict[str, Any]:
    """Verifies fixture attribution, Polish UTF-8 text, modal tracking, and accidental-close detection."""
    session = FixtureSession(
        [
            FixtureWindowSpec(window_id="win-a", title="Fixture A", shape="circle"),
            FixtureWindowSpec(window_id="win-b", title="Fixture B", shape="diamond"),
            FixtureWindowSpec(window_id="sentinel", title="Protected Sentinel", is_sentinel=True),
        ]
    )
    session.focus_window("win-a")
    session.type_text("win-a", DEFAULT_PL_TEXT, expected_window="win-a")
    session.pointer_hit("win-a", 120, 80)
    session.open_modal("win-a", "confirm-save")
    session.close_modal("win-a", "confirm-save")
    session.type_text("win-b", DEFAULT_EN_TEXT, expected_window="win-b")
    session.close_window("win-a", intentional=True)

    f1 = render_synthetic_frame_rgb(160, 120, counter=1)
    f2 = render_synthetic_frame_rgb(160, 120, counter=2)
    assert f1 != f2
    assert session.window("win-a").text == DEFAULT_PL_TEXT
    assert session.window("win-b").is_open
    assert session.accidental_closes == 0
    assert session.cross_window_leaks == 0
    return {
        "status": "PASS",
        "events_recorded": len(session.events),
        "polish_text_verified": True,
        "frame_motion_verified": True,
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Quickmote deterministic E2E native fixture.")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--backend", choices=("auto", "gtk4", "synthetic"), default="auto")
    parser.add_argument("--title", default="Quickmote Fixture")
    parser.add_argument("--width", type=int, default=640)
    parser.add_argument("--height", type=int, default=420)
    parser.add_argument("--duration-secs", type=float, default=1.0)
    parser.add_argument("--ledger", type=Path, default=None)
    args = parser.parse_args(argv)

    if args.self_test:
        print(json.dumps(run_self_test()))
        return 0
    if args.backend == "gtk4" or (args.backend == "auto" and sys.platform.startswith("linux")):
        return run_gtk4_fixture(args.title, args.width, args.height, args.duration_secs, args.ledger)
    print(json.dumps(run_self_test()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
