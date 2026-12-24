#!/usr/bin/env python3
"""Minimal click-to-color-flip target for Quickmote M3 click-to-display latency benchmarks.

Alternates the full window background immediately between dark gray (#101010) and bright
green (#10F010) on every left mouse press so `quickmote-cli click-latency-bench --connect ...`
can measure single-clock click-to-display latency against a live Ubuntu Wayland or macOS host.

Prefers GTK3 (PyGObject / `gi`) on Linux Wayland and falls back to Tkinter when GTK3 is
unavailable. Press Escape or `q` to close.
"""

from __future__ import annotations

import argparse
import sys

DARK_HEX = "#101010"
GREEN_HEX = "#10F010"
DARK_RGB = (16 / 255.0, 16 / 255.0, 16 / 255.0)
GREEN_RGB = (16 / 255.0, 240 / 255.0, 16 / 255.0)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Quickmote M3 click-to-color-flip latency target window."
    )
    parser.add_argument(
        "--backend",
        choices=("auto", "gtk", "tk"),
        default="auto",
        help="GUI toolkit backend to use (default: auto = GTK3 then Tkinter).",
    )
    parser.add_argument(
        "--windowed",
        action="store_true",
        help="Open as a centered window instead of fullscreen.",
    )
    parser.add_argument(
        "--width",
        type=int,
        default=640,
        help="Window width in pixels when --windowed is used (default: 640).",
    )
    parser.add_argument(
        "--height",
        type=int,
        default=480,
        help="Window height in pixels when --windowed is used (default: 480).",
    )
    parser.add_argument(
        "--title",
        default="Quickmote Click Latency Target",
        help="Window title.",
    )
    return parser.parse_args(argv)


def run_gtk(args: argparse.Namespace) -> int:
    import gi  # type: ignore[import-not-found]

    gi.require_version("Gtk", "3.0")
    from gi.repository import Gdk, Gtk  # type: ignore[import-not-found]

    state = {"clicks": 0, "is_green": False}

    window = Gtk.Window(title=args.title)
    window.set_default_size(max(160, args.width), max(160, args.height))
    window.connect("destroy", Gtk.main_quit)

    area = Gtk.DrawingArea()
    area.add_events(Gdk.EventMask.BUTTON_PRESS_MASK)

    def on_draw(_widget: object, cr: object) -> bool:
        r, g, b = GREEN_RGB if state["is_green"] else DARK_RGB
        cr.set_source_rgb(r, g, b)
        cr.paint()
        return False

    def on_button_press(widget: object, event: object) -> bool:
        if getattr(event, "button", None) == 1:
            state["clicks"] += 1
            state["is_green"] = not state["is_green"]
            widget.queue_draw()
            color = GREEN_HEX if state["is_green"] else DARK_HEX
            print(f"click={state['clicks']} color={color}", flush=True)
            return True
        return False

    def on_key_press(_widget: object, event: object) -> bool:
        keyval = getattr(event, "keyval", 0)
        if keyval in (Gdk.KEY_Escape, Gdk.KEY_q, Gdk.KEY_Q):
            Gtk.main_quit()
            return True
        return False

    area.connect("draw", on_draw)
    area.connect("button-press-event", on_button_press)
    window.connect("key-press-event", on_key_press)
    window.add(area)

    if args.windowed:
        window.set_position(Gtk.WindowPosition.CENTER)
    else:
        window.fullscreen()

    window.show_all()
    print(f"ready backend=gtk color={DARK_HEX}", flush=True)
    Gtk.main()
    return 0


def run_tk(args: argparse.Namespace) -> int:
    import tkinter as tk

    state = {"clicks": 0, "is_green": False}

    root = tk.Tk()
    root.title(args.title)
    if args.windowed:
        width = max(160, args.width)
        height = max(160, args.height)
        screen_w = root.winfo_screenwidth()
        screen_h = root.winfo_screenheight()
        pos_x = max(0, (screen_w - width) // 2)
        pos_y = max(0, (screen_h - height) // 2)
        root.geometry(f"{width}x{height}+{pos_x}+{pos_y}")
    else:
        root.attributes("-fullscreen", True)

    canvas = tk.Canvas(root, bg=DARK_HEX, highlightthickness=0, bd=0)
    canvas.pack(fill=tk.BOTH, expand=True)
    root.configure(bg=DARK_HEX)

    def on_left_press(_event: object) -> None:
        state["clicks"] += 1
        state["is_green"] = not state["is_green"]
        color = GREEN_HEX if state["is_green"] else DARK_HEX
        root.configure(bg=color)
        canvas.configure(bg=color)
        root.update_idletasks()
        print(f"click={state['clicks']} color={color}", flush=True)

    def on_quit(_event: object) -> None:
        root.destroy()

    canvas.bind("<Button-1>", on_left_press)
    root.bind("<Escape>", on_quit)
    root.bind("q", on_quit)
    root.bind("Q", on_quit)

    print(f"ready backend=tk color={DARK_HEX}", flush=True)
    root.mainloop()
    return 0


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.backend == "gtk":
        return run_gtk(args)
    if args.backend == "tk":
        return run_tk(args)

    try:
        return run_gtk(args)
    except Exception:
        return run_tk(args)


if __name__ == "__main__":
    sys.exit(main())
