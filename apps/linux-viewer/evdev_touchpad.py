"""Linux evdev multitouch touchpad 3/4-finger gesture capture for Quickmote.

On GNOME Wayland (Mutter), 3- and 4-finger touchpad swipes are consumed by the
compositor before Wayland delivers them to GTK4 applications. This module
mirrors macOS's ``CGEventTap`` approach: when the Quickmote viewer window has
active focus and keyboard capture is enabled, it listens to the laptop's
physical MT-B touchpad via ``/dev/input/event*`` and acquires ``EVIOCGRAB``
only while 3 or more fingers are touching the pad so GNOME never triggers
local Overview/Workspaces, while 1-finger cursor motion and 2-finger
scroll/pinch remain untouched by GTK4/Wayland.

Requires read access to ``/dev/input/event*`` (e.g. membership in the ``input``
group). If unavailable, fails silently with a single stderr hint and leaves
GTK4 pointer/scroll/pinch intact.
"""

from __future__ import annotations

import errno
import fcntl
import glob
import os
import select
import struct
import sys
import threading
from typing import Callable, Optional, TextIO

from viewer_core import MAX_TOUCHPAD_CONTACTS

# Linux input event constants (linux/input-event-codes.h)
EV_SYN = 0x00
EV_KEY = 0x01
EV_ABS = 0x03

SYN_REPORT = 0x00
SYN_DROPPED = 0x03

BTN_TOOL_TRIPLETAP = 0x14E

ABS_MT_SLOT = 0x2F
ABS_MT_POSITION_X = 0x35
ABS_MT_POSITION_Y = 0x36
ABS_MT_TRACKING_ID = 0x39

INPUT_PROP_POINTER = 0x00

# Linux evdev ioctls (x86_64 / arm64 generic _IOC encoding)
_IOC_WRITE = 1
_IOC_READ = 2


def _ioc(direction: int, ioc_type: int, nr: int, size: int) -> int:
    return (direction << 30) | (size << 16) | (ioc_type << 8) | nr


def _eviocgname(length: int) -> int:
    return _ioc(_IOC_READ, ord("E"), 0x06, length)


def _eviocgprop(length: int) -> int:
    return _ioc(_IOC_READ, ord("E"), 0x09, length)


def _eviocgbit(ev: int, length: int) -> int:
    return _ioc(_IOC_READ, ord("E"), 0x20 + ev, length)


def _eviocgabs(axis: int) -> int:
    # struct input_absinfo { s32 value, minimum, maximum, fuzz, flat, resolution; } (24 bytes)
    return _ioc(_IOC_READ, ord("E"), 0x40 + axis, 24)


EVIOCGRAB = _ioc(_IOC_WRITE, ord("E"), 0x90, 4)

_INPUT_EVENT_FMT = "llHHi"
_INPUT_EVENT_SIZE = struct.calcsize(_INPUT_EVENT_FMT)
_U16_MAX = 0xFFFF

VIRTUAL_TOUCHPAD_NAME = "Quickmote Virtual Touchpad"


def _bit_is_set(buf: bytes, bit: int) -> bool:
    byte_idx = bit // 8
    if byte_idx >= len(buf):
        return False
    return bool(buf[byte_idx] & (1 << (bit % 8)))


def _norm_axis(val: int, lo: int, hi: int) -> int:
    span = hi - lo
    if span <= 0:
        return _U16_MAX // 2
    ratio = max(0.0, min(1.0, (val - lo) / float(span)))
    return max(0, min(_U16_MAX, int(round(ratio * _U16_MAX))))


class EvdevTouchpadTracker:
    """Pure MT-B state machine deciding when to grab and emit 3/4-finger ``QM3T`` frames."""

    def __init__(
        self,
        min_x: int,
        max_x: int,
        min_y: int,
        max_y: int,
    ) -> None:
        self._min_x = min_x
        self._max_x = max_x
        self._min_y = min_y
        self._max_y = max_y
        self._current_slot = 0
        self._slots: dict[int, tuple[int, int, int]] = {}  # slot -> (tracking_id, x, y)
        self._grabbed = False
        self._active = False
        self._emitted_gesture = False

    @property
    def is_grabbed(self) -> bool:
        return self._grabbed

    def set_active(self, active: bool) -> tuple[bool, Optional[list[tuple[int, int, int]]]]:
        """Updates window-focus capture state; returns ``(should_grab, optional_contacts)``."""
        self._active = active
        if not active:
            was_grabbed = self._grabbed
            was_emitted = self._emitted_gesture
            self._grabbed = False
            self._emitted_gesture = False
            lift = [] if (was_grabbed or was_emitted) else None
            return (False, lift)
        return (self._grabbed, None)

    def feed_event(
        self, ev_type: int, ev_code: int, value: int
    ) -> tuple[Optional[bool], Optional[list[tuple[int, int, int]]]]:
        """Feeds one Linux ``input_event`` tuple.

        Returns ``(grab_change, contacts_to_emit)`` where ``grab_change`` is
        ``True`` (acquire ``EVIOCGRAB``), ``False`` (release ``EVIOCGRAB``),
        or ``None`` (no change), and ``contacts_to_emit`` is a ``QM3T`` contact
        list (``[]`` on lift) or ``None``.
        """
        if ev_type == EV_ABS:
            if ev_code == ABS_MT_SLOT:
                if value >= 0:
                    self._current_slot = value
            elif ev_code == ABS_MT_TRACKING_ID:
                if value < 0:
                    self._slots.pop(self._current_slot, None)
                else:
                    prev = self._slots.get(self._current_slot)
                    x = prev[1] if prev is not None else (self._min_x + self._max_x) // 2
                    y = prev[2] if prev is not None else (self._min_y + self._max_y) // 2
                    self._slots[self._current_slot] = (value, x, y)
            elif ev_code == ABS_MT_POSITION_X:
                prev = self._slots.get(self._current_slot)
                if prev is not None:
                    self._slots[self._current_slot] = (prev[0], value, prev[2])
            elif ev_code == ABS_MT_POSITION_Y:
                prev = self._slots.get(self._current_slot)
                if prev is not None:
                    self._slots[self._current_slot] = (prev[0], prev[1], value)
            return (None, None)

        if ev_type == EV_SYN and ev_code == SYN_DROPPED:
            self._slots.clear()
            grab_change = False if self._grabbed else None
            self._grabbed = False
            lift = [] if self._emitted_gesture else None
            self._emitted_gesture = False
            return (grab_change, lift)

        if ev_type != EV_SYN or ev_code != SYN_REPORT:
            return (None, None)

        count = len(self._slots)
        if not self._active:
            if self._grabbed or self._emitted_gesture:
                grab_change = False if self._grabbed else None
                self._grabbed = False
                self._emitted_gesture = False
                return (grab_change, [])
            return (None, None)

        if count >= 3:
            grab_change = True if not self._grabbed else None
            self._grabbed = True
            self._emitted_gesture = True
            ordered_slots = sorted(self._slots.keys())[:MAX_TOUCHPAD_CONTACTS]
            contacts = [
                (
                    idx,
                    _norm_axis(self._slots[slot][1], self._min_x, self._max_x),
                    _norm_axis(self._slots[slot][2], self._min_y, self._max_y),
                )
                for idx, slot in enumerate(ordered_slots)
            ]
            return (grab_change, contacts)

        # Fewer than 3 fingers: release grab once down to <= 1 finger so libinput
        # cleanly observes the final touch lift without getting stuck.
        if self._grabbed or self._emitted_gesture:
            grab_change: Optional[bool] = None
            if self._grabbed and count <= 1:
                self._grabbed = False
                grab_change = False
            emit: Optional[list[tuple[int, int, int]]] = None
            if self._emitted_gesture:
                self._emitted_gesture = False
                emit = []
            return (grab_change, emit)

        return (None, None)


def find_physical_touchpad() -> tuple[Optional[tuple[str, str, int, int, int, int]], bool]:
    """Scans ``/dev/input/event*`` for a physical MT-B touchpad.

    Returns ``((path, name, min_x, max_x, min_y, max_y), had_permission_error)``.
    """
    had_perm_error = False
    for path in sorted(glob.glob("/dev/input/event*")):
        fd = -1
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
            name_buf = bytearray(256)
            fcntl.ioctl(fd, _eviocgname(len(name_buf)), name_buf)
            name = name_buf.split(b"\x00", 1)[0].decode("utf-8", errors="replace").strip()
            if name == VIRTUAL_TOUCHPAD_NAME:
                continue

            ev_bits = bytearray(8)
            fcntl.ioctl(fd, _eviocgbit(0, len(ev_bits)), ev_bits)
            if not (_bit_is_set(ev_bits, EV_ABS) and _bit_is_set(ev_bits, EV_KEY)):
                continue

            abs_bits = bytearray(16)
            fcntl.ioctl(fd, _eviocgbit(EV_ABS, len(abs_bits)), abs_bits)
            if not (
                _bit_is_set(abs_bits, ABS_MT_SLOT)
                and _bit_is_set(abs_bits, ABS_MT_POSITION_X)
                and _bit_is_set(abs_bits, ABS_MT_POSITION_Y)
                and _bit_is_set(abs_bits, ABS_MT_TRACKING_ID)
            ):
                continue

            key_bits = bytearray(96)
            fcntl.ioctl(fd, _eviocgbit(EV_KEY, len(key_bits)), key_bits)
            prop_bits = bytearray(8)
            fcntl.ioctl(fd, _eviocgprop(len(prop_bits)), prop_bits)
            if not (
                _bit_is_set(key_bits, BTN_TOOL_TRIPLETAP)
                or _bit_is_set(prop_bits, INPUT_PROP_POINTER)
            ):
                continue

            abs_x = bytearray(24)
            abs_y = bytearray(24)
            fcntl.ioctl(fd, _eviocgabs(ABS_MT_POSITION_X), abs_x)
            fcntl.ioctl(fd, _eviocgabs(ABS_MT_POSITION_Y), abs_y)
            _, min_x, max_x, _, _, _ = struct.unpack("6i", abs_x)
            _, min_y, max_y, _, _, _ = struct.unpack("6i", abs_y)
            if max_x <= min_x or max_y <= min_y:
                continue

            return ((path, name, min_x, max_x, min_y, max_y), False)
        except PermissionError:
            had_perm_error = True
        except OSError:
            continue
        finally:
            if fd >= 0:
                try:
                    os.close(fd)
                except OSError:
                    pass
    return (None, had_perm_error)


class EvdevTouchpadReader:
    """Background reader that intercepts 3/4-finger touchpad gestures on Linux Wayland."""

    def __init__(
        self,
        on_contacts: Callable[[list[tuple[int, int, int]]], None],
        err_stream: TextIO = sys.stderr,
    ) -> None:
        self._on_contacts = on_contacts
        self._err_stream = err_stream
        self._fd: Optional[int] = None
        self._tracker: Optional[EvdevTouchpadTracker] = None
        self._lock = threading.Lock()
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._device_name: Optional[str] = None

    @property
    def active(self) -> bool:
        return self._fd is not None and not self._stop_event.is_set()

    def start(self) -> bool:
        """Discovers the physical touchpad and starts the background reader thread."""
        if not sys.platform.startswith("linux"):
            return False
        found, had_perm_error = find_physical_touchpad()
        if found is None:
            if had_perm_error:
                self._err_stream.write(
                    "Note: 3/4-finger touchpad gesture capture over GNOME Wayland requires "
                    "read access to /dev/input/event* (run: sudo usermod -aG input $USER "
                    "and log out/in). 2-finger scroll/pinch and keyboard shortcuts remain active.\n"
                )
                self._err_stream.flush()
            return False

        path, name, min_x, max_x, min_y, max_y = found
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        except OSError:
            return False

        self._fd = fd
        self._device_name = name
        self._tracker = EvdevTouchpadTracker(min_x, max_x, min_y, max_y)
        self._stop_event.clear()
        self._thread = threading.Thread(
            target=self._loop,
            name="quickmote-evdev-touchpad",
            daemon=True,
        )
        self._thread.start()
        self._err_stream.write(
            f"Touchpad evdev 3/4-finger capture active: {name} ({path})\n"
        )
        self._err_stream.flush()
        return True

    def _set_grab(self, grab: bool) -> None:
        fd = self._fd
        if fd is None:
            return
        try:
            # Linux evdev EVIOCGRAB takes an integer flag directly (1 = grab, 0 = ungrab),
            # NOT a pointer to packed bytes (a non-NULL pointer is always treated as grab=1).
            fcntl.ioctl(fd, EVIOCGRAB, 1 if grab else 0)
        except OSError:
            pass

    def set_window_active(self, active: bool) -> None:
        """Enables or disables 3/4-finger gesture capture according to viewer window focus."""
        with self._lock:
            if self._tracker is None:
                return
            should_grab, lift = self._tracker.set_active(active)
            if not should_grab:
                self._set_grab(False)
        if lift is not None:
            self._on_contacts(lift)

    def stop(self) -> None:
        """Releases any grab, stops the reader thread, and closes the evdev descriptor."""
        self._stop_event.set()
        with self._lock:
            if self._tracker is not None:
                self._tracker.set_active(False)
            self._set_grab(False)
        thread = self._thread
        if thread is not None and thread.is_alive():
            thread.join(timeout=0.5)
        self._thread = None
        fd = self._fd
        self._fd = None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass

    def _loop(self) -> None:
        fd = self._fd
        if fd is None:
            return
        try:
            while not self._stop_event.is_set():
                try:
                    ready, _, _ = select.select([fd], [], [], 0.1)
                except OSError:
                    break
                if not ready:
                    continue
                try:
                    data = os.read(fd, _INPUT_EVENT_SIZE * 64)
                except OSError as exc:
                    if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                        continue
                    break
                if not data:
                    break

                count = len(data) // _INPUT_EVENT_SIZE
                for idx in range(count):
                    offset = idx * _INPUT_EVENT_SIZE
                    _, _, ev_type, ev_code, value = struct.unpack_from(
                        _INPUT_EVENT_FMT, data, offset
                    )
                    emit_contacts: Optional[list[tuple[int, int, int]]] = None
                    with self._lock:
                        if self._tracker is None:
                            break
                        grab_change, emit_contacts = self._tracker.feed_event(
                            ev_type, ev_code, value
                        )
                        if grab_change is not None:
                            self._set_grab(grab_change)
                    if emit_contacts is not None:
                        self._on_contacts(emit_contacts)
        finally:
            with self._lock:
                self._set_grab(False)
