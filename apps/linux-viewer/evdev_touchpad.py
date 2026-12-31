"""Linux evdev -> uinput selective touchpad proxy for Quickmote.

On GNOME Wayland (Mutter), 3- and 4-finger touchpad swipes are consumed by the
compositor before Wayland delivers them to GTK4 applications. Grabbing the
touchpad only *after* 3 fingers appear still races with Mutter's libinput
thread, causing both Linux and macOS gestures to fire intermittently.

To achieve 100% deterministic, zero-race gesture isolation (mirroring macOS's
``CGEventTap``), this module:
1. Clones the physical MT-B touchpad's exact capabilities and axis geometry
   into a ``/dev/uinput`` proxy device (``"Quickmote Touchpad Proxy"``).
2. Holds ``EVIOCGRAB(1)`` continuously while the Quickmote window has focus
   and keyboard capture is active (acquiring only once the physical pad is idle
   and releasing immediately on focus loss or exit).
3. Forwards 1-finger cursor motion, tap/click, and 2-finger scroll/pinch
   verbatim to the uinput proxy so Mutter/GTK4 handles them natively.
4. Swallows 3- and 4-finger touches completely (lifting any brief 1/2-finger
   landing on the proxy so GNOME never sees a multi-finger gesture) and emits
   the real normalized finger contacts as ``QM3T`` frames to macOS.

Requires read access to ``/dev/input/event*`` (``input`` group) and write
access to ``/dev/uinput`` (already configured for Quickmote host mode).
"""

from __future__ import annotations

from dataclasses import dataclass
import errno
import fcntl
import glob
try:
    import grp
    import pwd
except ImportError:  # pragma: no cover - non-POSIX fallback
    grp = None  # type: ignore[assignment]
    pwd = None  # type: ignore[assignment]
import os
import re
import select
import struct
import sys
import threading
import time
from typing import Callable, Optional, Sequence, TextIO

from viewer_core import MAX_TOUCHPAD_CONTACTS

# Linux input event constants (linux/input-event-codes.h)
EV_SYN = 0x00
EV_KEY = 0x01
EV_ABS = 0x03
EV_MSC = 0x04

SYN_REPORT = 0x00
SYN_DROPPED = 0x03

BTN_LEFT = 0x110
BTN_RIGHT = 0x111
BTN_MIDDLE = 0x112
BTN_TOUCH = 0x14A
BTN_TOOL_FINGER = 0x145
BTN_TOOL_DOUBLETAP = 0x14D
BTN_TOOL_TRIPLETAP = 0x14E
BTN_TOOL_QUADTAP = 0x14F
BTN_TOOL_QUINTTAP = 0x148

_MULTI_FINGER_TOOL_KEYS = frozenset(
    (BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP, BTN_TOOL_QUINTTAP)
)
_MULTI_FINGER_TOOL_COUNTS: dict[int, int] = {
    BTN_TOOL_TRIPLETAP: 3,
    BTN_TOOL_QUADTAP: 4,
    BTN_TOOL_QUINTTAP: 5,
}

ABS_MT_SLOT = 0x2F
ABS_MT_POSITION_X = 0x35
ABS_MT_POSITION_Y = 0x36
ABS_MT_TOOL_TYPE = 0x37
ABS_MT_TRACKING_ID = 0x39
MT_TOOL_FINGER = 0
MT_TOOL_PALM = 2
_ABS_MT_FIRST = 0x2F
_ABS_MT_LAST = 0x3F

INPUT_PROP_POINTER = 0x00
INPUT_PROP_DIRECT = 0x01

# Linux evdev & uinput ioctls (x86_64 / arm64 generic _IOC encoding)
_IOC_NONE = 0
_IOC_WRITE = 1
_IOC_READ = 2


def _ioc(direction: int, ioc_type: int, nr: int, size: int) -> int:
    return (direction << 30) | (size << 16) | (ioc_type << 8) | nr


def _eviocgid() -> int:
    return _ioc(_IOC_READ, ord("E"), 0x02, 8)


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

UI_DEV_CREATE = _ioc(_IOC_NONE, ord("U"), 1, 0)
UI_DEV_DESTROY = _ioc(_IOC_NONE, ord("U"), 2, 0)
UI_DEV_SETUP = _ioc(_IOC_WRITE, ord("U"), 3, 92)
UI_ABS_SETUP = _ioc(_IOC_WRITE, ord("U"), 4, 28)
UI_SET_EVBIT = _ioc(_IOC_WRITE, ord("U"), 100, 4)
UI_SET_KEYBIT = _ioc(_IOC_WRITE, ord("U"), 101, 4)
UI_SET_ABSBIT = _ioc(_IOC_WRITE, ord("U"), 103, 4)
UI_SET_MSCBIT = _ioc(_IOC_WRITE, ord("U"), 104, 4)
UI_SET_PROPBIT = _ioc(_IOC_WRITE, ord("U"), 110, 4)

_INPUT_EVENT_FMT = "llHHi"
_INPUT_EVENT_SIZE = struct.calcsize(_INPUT_EVENT_FMT)
_U16_MAX = 0xFFFF

IGNORED_VIRTUAL_NAMES = frozenset(
    ("Quickmote Virtual Touchpad", "Quickmote Touchpad Proxy")
)
PROXY_DEVICE_NAME = b"Quickmote Touchpad Proxy"


def _bit_is_set(buf: bytes, bit: int) -> bool:
    byte_idx = bit // 8
    if byte_idx >= len(buf):
        return False
    return bool(buf[byte_idx] & (1 << (bit % 8)))


def _iter_set_bits(buf: bytes, max_bits: int) -> list[int]:
    return [bit for bit in range(max_bits) if _bit_is_set(buf, bit)]


def _norm_axis(val: int, lo: int, hi: int) -> int:
    span = hi - lo
    if span <= 0:
        return _U16_MAX // 2
    ratio = max(0.0, min(1.0, (val - lo) / float(span)))
    return max(0, min(_U16_MAX, int(round(ratio * _U16_MAX))))


@dataclass(frozen=True)
class TouchpadDeviceCandidate:
    """Metadata describing a discovered Linux MT-B input device candidate."""

    path: str
    name: str
    min_x: int
    max_x: int
    min_y: int
    max_y: int
    has_pointer_prop: bool
    has_direct_prop: bool
    has_tripletap: bool


@dataclass(frozen=True)
class TouchpadCaptureStatus:
    """Structured status of Linux touchpad gesture capture and system permissions."""

    mode: str
    device_name: Optional[str] = None
    needs_input_group: bool = False
    needs_uinput_access: bool = False
    in_input_group_pending_relogin: bool = False

    @property
    def is_isolated(self) -> bool:
        return self.mode == "uinput-proxy"


def _event_node_sort_key(path: str) -> tuple[int, str]:
    match = re.search(r"event(\d+)$", path)
    if match:
        return (int(match.group(1)), path)
    return (1_000_000, path)


def select_physical_touchpad_candidate(
    candidates: Sequence[TouchpadDeviceCandidate],
) -> Optional[TouchpadDeviceCandidate]:
    """Selects the best physical touchpad from MT-B candidates, excluding direct touchscreens."""
    eligible = [
        c
        for c in candidates
        if not (c.has_direct_prop and not c.has_pointer_prop)
        and (c.has_pointer_prop or c.has_tripletap)
        and c.max_x > c.min_x
        and c.max_y > c.min_y
    ]
    if not eligible:
        return None
    eligible.sort(
        key=lambda c: (
            0 if (c.has_pointer_prop and c.has_tripletap) else 1 if c.has_pointer_prop else 2,
            _event_node_sort_key(c.path),
        )
    )
    return eligible[0]


def classify_touchpad_status(
    platform: str,
    device_name: Optional[str],
    had_input_permission_error: bool,
    uinput_writable: bool,
    in_input_group_pending_relogin: bool = False,
) -> TouchpadCaptureStatus:
    """Classifies Linux touchpad capture readiness from probed permissions and device discovery."""
    if not platform.startswith("linux"):
        return TouchpadCaptureStatus(mode="unsupported-platform")
    if device_name is None:
        if had_input_permission_error:
            return TouchpadCaptureStatus(
                mode="permission-denied",
                needs_input_group=True,
                needs_uinput_access=not uinput_writable,
                in_input_group_pending_relogin=in_input_group_pending_relogin,
            )
        return TouchpadCaptureStatus(mode="no-touchpad")
    if uinput_writable:
        return TouchpadCaptureStatus(mode="uinput-proxy", device_name=device_name)
    return TouchpadCaptureStatus(
        mode="grab-fallback",
        device_name=device_name,
        needs_uinput_access=True,
    )


class EvdevTouchpadTracker:
    """Pure MT-B state machine for race-free 3/4-finger gesture interception.

    In ``proxy_mode=True`` (default when ``/dev/uinput`` is available):
    - Acquires ``EVIOCGRAB(1)`` as soon as the window is active and the pad is idle.
    - Forwards 1/2-finger event packets verbatim to the uinput clone.
    - On 3+ fingers, lifts any active slots on the proxy, suppresses forwarding
      until all fingers lift, and emits normalized ``QM3T`` frames to macOS.
    """

    def __init__(
        self,
        min_x: int,
        max_x: int,
        min_y: int,
        max_y: int,
        proxy_mode: bool = True,
        initial_slot: int = 0,
    ) -> None:
        self._min_x = min_x
        self._max_x = max_x
        self._min_y = min_y
        self._max_y = max_y
        self._proxy_mode = proxy_mode

        safe_slot = max(0, int(initial_slot))
        self._current_slot = safe_slot
        self._packet_start_slot = safe_slot
        self._proxy_last_slot = 0
        self._slots: dict[int, tuple[int, int, int]] = {}  # slot -> (tracking_id, x, y)
        self._pending_coords: dict[int, tuple[Optional[int], Optional[int]]] = {}
        self._proxy_slots: set[int] = set()
        self._proxy_pressed_keys: set[int] = set()
        self._packet_events: list[tuple[int, int, int]] = []
        self._held_multi_tool_keys: set[int] = set()

        self._active = False
        self._grabbed = False
        self._pending_grab = False
        self._pending_ungrab = False
        self._swallowing = False
        self._emitted_gesture = False

    def _held_multi_tool_finger_count(self) -> int:
        if not self._held_multi_tool_keys:
            return 0
        return max(_MULTI_FINGER_TOOL_COUNTS[k] for k in self._held_multi_tool_keys)

    @property
    def is_grabbed(self) -> bool:
        return self._grabbed

    @property
    def is_swallowing(self) -> bool:
        return self._swallowing

    def on_grab_failed(self) -> None:
        """Rolls back grabbed state when ``EVIOCGRAB(1)`` fails so proxy never duplicates input."""
        self._grabbed = False
        self._pending_grab = False
        self._pending_ungrab = False
        self._packet_events.clear()

    def _build_proxy_lift_events(self) -> list[tuple[int, int, int]]:
        if not self._proxy_slots and not self._proxy_pressed_keys:
            return []
        events: list[tuple[int, int, int]] = []
        ordered = sorted(self._proxy_slots)
        last_slot = self._proxy_last_slot
        if ordered:
            # First mark active touches as MT_TOOL_PALM and sync so libinput immediately
            # cancels any in-progress 1- or 2-finger tap-to-click (preventing spurious
            # right-click context menus when a 3rd finger lands 5-15ms after fingers 1 & 2).
            for slot in ordered:
                events.append((EV_ABS, ABS_MT_SLOT, slot))
                events.append((EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM))
                last_slot = slot
            events.append((EV_SYN, SYN_REPORT, 0))
            # Now cleanly lift the palm-cancelled slots.
            for slot in ordered:
                events.append((EV_ABS, ABS_MT_SLOT, slot))
                events.append((EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER))
                events.append((EV_ABS, ABS_MT_TRACKING_ID, -1))
                last_slot = slot
            self._proxy_slots.clear()
            self._proxy_last_slot = last_slot
        # Release every physical button/key forwarded to the proxy (e.g. BTN_LEFT on a
        # clickpad) so focus loss or shutdown can never leave a button stuck down in GNOME.
        release_keys = list(sorted(self._proxy_pressed_keys))
        for default_key in (
            BTN_TOUCH,
            BTN_TOOL_FINGER,
            BTN_TOOL_DOUBLETAP,
            BTN_TOOL_TRIPLETAP,
            BTN_TOOL_QUADTAP,
        ):
            if default_key not in self._proxy_pressed_keys:
                release_keys.append(default_key)
        self._proxy_pressed_keys.clear()
        for key_code in release_keys:
            events.append((EV_KEY, key_code, 0))
        events.append((EV_SYN, SYN_REPORT, 0))
        return events

    def _build_proxy_forward_packet(
        self, packet: list[tuple[int, int, int]]
    ) -> list[tuple[int, int, int]]:
        out_events: list[tuple[int, int, int]] = []
        # Ensure proxy slot matches physical slot before any MT axis update
        first_mt = next(
            (
                (t, c)
                for t, c, _ in packet
                if t == EV_ABS and _ABS_MT_FIRST <= c <= _ABS_MT_LAST
            ),
            None,
        )
        if (
            first_mt is not None
            and first_mt != (EV_ABS, ABS_MT_SLOT)
            and self._packet_start_slot != self._proxy_last_slot
        ):
            out_events.append((EV_ABS, ABS_MT_SLOT, self._packet_start_slot))
            self._proxy_last_slot = self._packet_start_slot

        for t, c, v in packet:
            if t == EV_KEY and c in _MULTI_FINGER_TOOL_KEYS:
                continue
            if t == EV_MSC:
                continue
            if t == EV_KEY:
                if v != 0:
                    self._proxy_pressed_keys.add(c)
                else:
                    self._proxy_pressed_keys.discard(c)
            elif t == EV_ABS and c == ABS_MT_SLOT:
                self._proxy_last_slot = v
            out_events.append((t, c, v))
        out_events.append((EV_SYN, SYN_REPORT, 0))
        self._proxy_slots = set(self._slots.keys())
        return out_events

    def set_active(
        self, active: bool, *, force: bool = False
    ) -> tuple[Optional[bool], list[tuple[int, int, int]], Optional[list[tuple[int, int, int]]]]:
        """Updates viewer focus state.

        Returns ``(grab_change, proxy_events, qm3t_contacts)``.
        """
        self._active = active
        if not active:
            self._pending_grab = False
            if (
                self._proxy_mode
                and self._grabbed
                and not force
                and (self._slots or self._proxy_slots or self._proxy_pressed_keys)
            ):
                # Defer EVIOCGRAB(0) until fingers and clickpad buttons finish lifting on
                # the proxy so libinput on the physical device never receives orphaned
                # half-touches or leaves BTN_LEFT stuck down on the proxy.
                self._pending_ungrab = True
                lift = [] if (self._swallowing or self._emitted_gesture) else None
                self._emitted_gesture = False
                return (None, [], lift)
            self._pending_ungrab = False
            grab_change = False if self._grabbed else None
            self._grabbed = False
            proxy_events = self._build_proxy_lift_events() if self._proxy_mode else []
            lift = [] if (self._swallowing or self._emitted_gesture) else None
            self._swallowing = False
            self._emitted_gesture = False
            self._packet_events.clear()
            self._held_multi_tool_keys.clear()
            return (grab_change, proxy_events, lift)

        self._pending_ungrab = False
        if self._proxy_mode and not self._grabbed:
            if not self._slots and not self._proxy_pressed_keys:
                self._grabbed = True
                self._pending_grab = False
                return (True, [], None)
            self._pending_grab = True
        return (None, [], None)

    def feed_event(
        self, ev_type: int, ev_code: int, value: int
    ) -> tuple[Optional[bool], list[tuple[int, int, int]], Optional[list[tuple[int, int, int]]]]:
        """Feeds one Linux ``input_event`` tuple.

        Returns ``(grab_change, proxy_events, qm3t_contacts)``.
        """
        if not self._packet_events:
            self._packet_start_slot = self._current_slot

        if ev_type == EV_ABS:
            if ev_code == ABS_MT_SLOT:
                if value >= 0:
                    self._current_slot = value
            elif ev_code == ABS_MT_TRACKING_ID:
                if value < 0:
                    had_slot = self._slots.pop(self._current_slot, None) is not None
                    self._pending_coords.pop(self._current_slot, None)
                    if not had_slot:
                        # Suppress duplicate tracking ID -1 firmware bugs (e.g. ASUF1205)
                        # before forwarding to the uinput proxy.
                        return (None, [], None)
                else:
                    prev = self._slots.get(self._current_slot)
                    pending = self._pending_coords.pop(self._current_slot, (None, None))
                    x = (
                        pending[0]
                        if pending[0] is not None
                        else (prev[1] if prev is not None else (self._min_x + self._max_x) // 2)
                    )
                    y = (
                        pending[1]
                        if pending[1] is not None
                        else (prev[2] if prev is not None else (self._min_y + self._max_y) // 2)
                    )
                    self._slots[self._current_slot] = (value, x, y)
            elif ev_code == ABS_MT_POSITION_X:
                prev = self._slots.get(self._current_slot)
                if prev is not None:
                    self._slots[self._current_slot] = (prev[0], value, prev[2])
                else:
                    px, py = self._pending_coords.get(self._current_slot, (None, None))
                    self._pending_coords[self._current_slot] = (value, py)
            elif ev_code == ABS_MT_POSITION_Y:
                prev = self._slots.get(self._current_slot)
                if prev is not None:
                    self._slots[self._current_slot] = (prev[0], prev[1], value)
                else:
                    px, py = self._pending_coords.get(self._current_slot, (None, None))
                    self._pending_coords[self._current_slot] = (px, value)
            if self._grabbed and self._proxy_mode:
                self._packet_events.append((ev_type, ev_code, value))
            return (None, [], None)

        if ev_type == EV_SYN and ev_code == SYN_DROPPED:
            self._slots.clear()
            self._pending_coords.clear()
            self._packet_events.clear()
            self._held_multi_tool_keys.clear()
            proxy_events = self._build_proxy_lift_events() if self._proxy_mode else []
            lift = [] if self._emitted_gesture else None
            self._swallowing = False
            self._emitted_gesture = False
            grab_change: Optional[bool] = None
            if not self._proxy_mode and self._grabbed:
                self._grabbed = False
                grab_change = False
            return (grab_change, proxy_events, lift)

        if ev_type != EV_SYN or ev_code != SYN_REPORT:
            if ev_type == EV_KEY and ev_code in _MULTI_FINGER_TOOL_KEYS:
                if value != 0:
                    self._held_multi_tool_keys.add(ev_code)
                else:
                    self._held_multi_tool_keys.discard(ev_code)
            if self._grabbed and self._proxy_mode:
                self._packet_events.append((ev_type, ev_code, value))
            return (None, [], None)

        # SYN_REPORT: process complete frame
        packet = self._packet_events
        self._packet_events = []
        count = len(self._slots)
        if count == 0:
            self._held_multi_tool_keys.clear()
        effective_fingers = max(count, self._held_multi_tool_finger_count())

        if not self._active:
            if self._proxy_mode and self._grabbed and self._pending_ungrab:
                if self._swallowing:
                    if count == 0 and not self._proxy_pressed_keys:
                        self._swallowing = False
                        self._emitted_gesture = False
                        self._grabbed = False
                        self._pending_ungrab = False
                        proxy_events = self._build_proxy_lift_events()
                        return (False, proxy_events, None)
                    return (None, [], None)
                out_events = self._build_proxy_forward_packet(packet)
                if count == 0 and not self._proxy_pressed_keys:
                    self._grabbed = False
                    self._pending_ungrab = False
                    return (False, out_events, None)
                return (None, out_events, None)
            grab_change = False if self._grabbed else None
            self._grabbed = False
            self._pending_grab = False
            self._pending_ungrab = False
            proxy_events = self._build_proxy_lift_events() if self._proxy_mode else []
            lift = [] if (self._swallowing or self._emitted_gesture) else None
            self._swallowing = False
            self._emitted_gesture = False
            return (grab_change, proxy_events, lift)

        if self._proxy_mode:
            if not self._grabbed:
                if self._pending_grab:
                    if count == 0:
                        self._grabbed = True
                        self._pending_grab = False
                        return (True, [], None)
                    if effective_fingers >= 3:
                        self._grabbed = True
                        self._pending_grab = False
                        self._swallowing = True
                        contacts = (
                            self._current_qm3t_contacts(effective_fingers) if count >= 1 else None
                        )
                        if contacts is not None:
                            self._emitted_gesture = True
                        return (True, [], contacts)
                return (None, [], None)

            if effective_fingers >= 3:
                proxy_events: list[tuple[int, int, int]] = []
                if not self._swallowing:
                    self._swallowing = True
                    proxy_events = self._build_proxy_lift_events()
                contacts = (
                    self._current_qm3t_contacts(effective_fingers) if count >= 1 else None
                )
                if contacts is not None:
                    self._emitted_gesture = True
                return (None, proxy_events, contacts)

            if self._swallowing:
                lift = [] if self._emitted_gesture else None
                self._emitted_gesture = False
                if count == 0:
                    self._swallowing = False
                return (None, [], lift)

            # 0, 1, or 2 fingers: forward verbatim to uinput proxy
            out_events = self._build_proxy_forward_packet(packet)
            return (None, out_events, None)

        # Fallback non-proxy mode (when /dev/uinput is unavailable)
        if effective_fingers >= 3:
            grab_change = True if not self._grabbed else None
            self._grabbed = True
            self._swallowing = True
            contacts = self._current_qm3t_contacts(effective_fingers) if count >= 1 else None
            if contacts is not None:
                self._emitted_gesture = True
            return (grab_change, [], contacts)

        if self._grabbed or self._emitted_gesture:
            grab_change = None
            if self._grabbed and count <= 1:
                self._grabbed = False
                grab_change = False
            emit = [] if self._emitted_gesture else None
            self._emitted_gesture = False
            if count == 0:
                self._swallowing = False
            return (grab_change, [], emit)

        return (None, [], None)

    def _current_qm3t_contacts(
        self, target_count: Optional[int] = None
    ) -> list[tuple[int, int, int]]:
        ordered_slots = sorted(self._slots.keys())[:MAX_TOUCHPAD_CONTACTS]
        actual_contacts = [
            (
                idx,
                _norm_axis(self._slots[slot][1], self._min_x, self._max_x),
                _norm_axis(self._slots[slot][2], self._min_y, self._max_y),
            )
            for idx, slot in enumerate(ordered_slots)
        ]
        desired = (
            len(actual_contacts)
            if target_count is None
            else min(MAX_TOUCHPAD_CONTACTS, int(target_count))
        )
        if desired <= len(actual_contacts) or not actual_contacts:
            return actual_contacts

        # Semi-MT / 2-slot touchpads report 3/4/5-finger gestures via BTN_TOOL_*TAP while
        # tracking 1-2 hardware slots. Synthesize `desired` clustered contacts centered on
        # the real hardware centroid so macOS receives accurate displacement & finger count.
        cx = sum(c[1] for c in actual_contacts) / (len(actual_contacts) * float(_U16_MAX))
        cy = sum(c[2] for c in actual_contacts) / (len(actual_contacts) * float(_U16_MAX))
        spacing = 0.04
        start_x = cx - spacing * (desired - 1) * 0.5
        y_norm = max(0, min(_U16_MAX, int(round(max(0.0, min(1.0, cy)) * _U16_MAX))))
        return [
            (
                slot_idx,
                max(
                    0,
                    min(
                        _U16_MAX,
                        int(round(max(0.0, min(1.0, start_x + spacing * slot_idx)) * _U16_MAX)),
                    ),
                ),
                y_norm,
            )
            for slot_idx in range(desired)
        ]


class UinputTouchpadProxy:
    """Clones a physical Linux MT-B touchpad into ``/dev/uinput`` for 1/2-finger passthrough."""

    def __init__(self, fd: int) -> None:
        self._fd: Optional[int] = fd

    @classmethod
    def clone_from_evdev(
        cls, phys_fd: int, err_stream: TextIO = sys.stderr
    ) -> Optional[UinputTouchpadProxy]:
        """Creates a uinput clone matching ``phys_fd``'s capabilities and axis ranges."""
        try:
            uinput_fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        except OSError:
            return None

        try:
            id_buf = bytearray(8)
            fcntl.ioctl(phys_fd, _eviocgid(), id_buf)
            bustype, vendor, product, version = struct.unpack("HHHH", id_buf)

            ev_bits = bytearray(8)
            fcntl.ioctl(phys_fd, _eviocgbit(0, len(ev_bits)), ev_bits)
            # Omit EV_MSC (MSC_TIMESTAMP): uinput uses monotonic kernel timestamps cleanly,
            # whereas forwarding discontinuous hardware MSC_TIMESTAMP across swallowed or
            # synthesized lift frames triggers libinput touch-jump discards.
            for ev in (EV_SYN, EV_KEY, EV_ABS):
                if ev == EV_SYN or _bit_is_set(ev_bits, ev):
                    fcntl.ioctl(uinput_fd, UI_SET_EVBIT, ev)

            prop_bits = bytearray(8)
            fcntl.ioctl(phys_fd, _eviocgprop(len(prop_bits)), prop_bits)
            for prop in _iter_set_bits(prop_bits, len(prop_bits) * 8):
                fcntl.ioctl(uinput_fd, UI_SET_PROPBIT, prop)

            key_bits = bytearray(96)
            fcntl.ioctl(phys_fd, _eviocgbit(EV_KEY, len(key_bits)), key_bits)
            for key in _iter_set_bits(key_bits, len(key_bits) * 8):
                if key in _MULTI_FINGER_TOOL_KEYS:
                    continue
                fcntl.ioctl(uinput_fd, UI_SET_KEYBIT, key)

            abs_bits = bytearray(16)
            fcntl.ioctl(phys_fd, _eviocgbit(EV_ABS, len(abs_bits)), abs_bits)
            cloned_axes = set(_iter_set_bits(abs_bits, len(abs_bits) * 8))
            for axis in sorted(cloned_axes):
                fcntl.ioctl(uinput_fd, UI_SET_ABSBIT, axis)
                abs_info = bytearray(24)
                fcntl.ioctl(phys_fd, _eviocgabs(axis), abs_info)
                val, lo, hi, fuzz, flat, res = struct.unpack("6i", abs_info)
                if axis == ABS_MT_TOOL_TYPE and hi < MT_TOOL_PALM:
                    hi = MT_TOOL_PALM
                fcntl.ioctl(
                    uinput_fd,
                    UI_ABS_SETUP,
                    struct.pack("HH6i", axis, 0, val, lo, hi, fuzz, flat, res),
                )
            if ABS_MT_TOOL_TYPE not in cloned_axes:
                fcntl.ioctl(uinput_fd, UI_SET_ABSBIT, ABS_MT_TOOL_TYPE)
                fcntl.ioctl(
                    uinput_fd,
                    UI_ABS_SETUP,
                    struct.pack("HH6i", ABS_MT_TOOL_TYPE, 0, 0, 0, MT_TOOL_PALM, 0, 0, 0),
                )

            setup = struct.pack(
                "HHHH80sI",
                bustype,
                vendor,
                (product ^ 0x0001) & 0xFFFF,
                version,
                PROXY_DEVICE_NAME,
                0,
            )
            fcntl.ioctl(uinput_fd, UI_DEV_SETUP, setup)
            fcntl.ioctl(uinput_fd, UI_DEV_CREATE)
            # Brief settle so udev/libinput attaches to the proxy before grabbing.
            time.sleep(0.10)
            return cls(uinput_fd)
        except OSError as exc:
            err_stream.write(
                f"Warning: failed creating /dev/uinput touchpad proxy ({exc}); falling back to grab-only mode.\n"
            )
            err_stream.flush()
            try:
                os.close(uinput_fd)
            except OSError:
                pass
            return None

    def write_events(self, events: list[tuple[int, int, int]]) -> None:
        fd = self._fd
        if fd is None or not events:
            return
        buf = bytearray()
        for ev_type, ev_code, value in events:
            buf.extend(struct.pack(_INPUT_EVENT_FMT, 0, 0, ev_type, ev_code, value))
        view = memoryview(buf)
        offset = 0
        total = len(buf)
        deadline = time.monotonic() + 0.05
        while offset < total:
            try:
                written = os.write(fd, view[offset:])
                if written <= 0:
                    break
                offset += written
            except OSError as exc:
                if exc.errno == errno.EINTR:
                    continue
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    rem = deadline - time.monotonic()
                    if rem <= 0:
                        break
                    try:
                        _, writable, _ = select.select([], [fd], [], min(0.01, rem))
                    except OSError:
                        break
                    if not writable:
                        break
                    continue
                break

    def close(self) -> None:
        fd = self._fd
        self._fd = None
        if fd is None:
            return
        try:
            fcntl.ioctl(fd, UI_DEV_DESTROY)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass


def _is_uinput_writable() -> bool:
    if not sys.platform.startswith("linux"):
        return False
    try:
        return os.access("/dev/uinput", os.W_OK)
    except OSError:
        return False


def _is_input_group_pending_relogin() -> bool:
    """Returns True when the user is in /etc/group 'input' but the active session lacks it."""
    if not sys.platform.startswith("linux") or grp is None or pwd is None:
        return False
    try:
        input_grp = grp.getgrnam("input")
        pw = pwd.getpwuid(os.getuid())
        in_etc_group = (pw.pw_gid == input_grp.gr_gid) or (pw.pw_name in input_grp.gr_mem)
        if not in_etc_group:
            return False
        active_groups = set(os.getgroups()) | {os.getgid()}
        return input_grp.gr_gid not in active_groups
    except (KeyError, OSError):
        return False


def find_physical_touchpad() -> tuple[Optional[tuple[str, str, int, int, int, int]], bool]:
    """Scans ``/dev/input/event*`` for a physical MT-B touchpad.

    Returns ``((path, name, min_x, max_x, min_y, max_y), had_permission_error)``.
    """
    had_perm_error = False
    candidates: list[TouchpadDeviceCandidate] = []
    for path in sorted(glob.glob("/dev/input/event*"), key=_event_node_sort_key):
        fd = -1
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
            name_buf = bytearray(256)
            fcntl.ioctl(fd, _eviocgname(len(name_buf)), name_buf)
            name = name_buf.split(b"\x00", 1)[0].decode("utf-8", errors="replace").strip()
            if name in IGNORED_VIRTUAL_NAMES:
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
            has_tripletap = _bit_is_set(key_bits, BTN_TOOL_TRIPLETAP)
            has_pointer_prop = _bit_is_set(prop_bits, INPUT_PROP_POINTER)
            has_direct_prop = _bit_is_set(prop_bits, INPUT_PROP_DIRECT)
            if has_direct_prop and not has_pointer_prop:
                continue
            if not (has_tripletap or has_pointer_prop):
                continue

            abs_x = bytearray(24)
            abs_y = bytearray(24)
            fcntl.ioctl(fd, _eviocgabs(ABS_MT_POSITION_X), abs_x)
            fcntl.ioctl(fd, _eviocgabs(ABS_MT_POSITION_Y), abs_y)
            _, min_x, max_x, _, _, _ = struct.unpack("6i", abs_x)
            _, min_y, max_y, _, _, _ = struct.unpack("6i", abs_y)
            if max_x <= min_x or max_y <= min_y:
                continue

            candidates.append(
                TouchpadDeviceCandidate(
                    path=path,
                    name=name,
                    min_x=min_x,
                    max_x=max_x,
                    min_y=min_y,
                    max_y=max_y,
                    has_pointer_prop=has_pointer_prop,
                    has_direct_prop=has_direct_prop,
                    has_tripletap=has_tripletap,
                )
            )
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
    selected = select_physical_touchpad_candidate(candidates)
    if selected is None:
        return (None, had_perm_error)
    return (
        (
            selected.path,
            selected.name,
            selected.min_x,
            selected.max_x,
            selected.min_y,
            selected.max_y,
        ),
        False,
    )


def probe_linux_touchpad_status() -> TouchpadCaptureStatus:
    """Probes Linux touchpad evdev/uinput access without grabbing any device."""
    if not sys.platform.startswith("linux"):
        return TouchpadCaptureStatus(mode="unsupported-platform")
    found, had_perm_error = find_physical_touchpad()
    device_name = found[1] if found is not None else None
    return classify_touchpad_status(
        platform=sys.platform,
        device_name=device_name,
        had_input_permission_error=had_perm_error,
        uinput_writable=_is_uinput_writable(),
        in_input_group_pending_relogin=(
            _is_input_group_pending_relogin() if had_perm_error and device_name is None else False
        ),
    )


def _read_current_mt_slot(fd: int) -> int:
    try:
        abs_slot = bytearray(24)
        fcntl.ioctl(fd, _eviocgabs(ABS_MT_SLOT), abs_slot)
        val, _, _, _, _, _ = struct.unpack("6i", abs_slot)
        return max(0, int(val))
    except OSError:
        return 0


class EvdevTouchpadReader:
    """Background reader that isolates 3/4-finger touchpad gestures via evdev -> uinput proxy."""

    def __init__(
        self,
        on_contacts: Callable[[list[tuple[int, int, int]]], None],
        err_stream: TextIO = sys.stderr,
    ) -> None:
        self._on_contacts = on_contacts
        self._err_stream = err_stream
        self._fd: Optional[int] = None
        self._proxy: Optional[UinputTouchpadProxy] = None
        self._tracker: Optional[EvdevTouchpadTracker] = None
        self._lock = threading.Lock()
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._device_name: Optional[str] = None
        self._status = TouchpadCaptureStatus(mode="gtk-only")

    @property
    def active(self) -> bool:
        return self._fd is not None and not self._stop_event.is_set()

    @property
    def status(self) -> TouchpadCaptureStatus:
        return self._status

    def start(self) -> bool:
        """Discovers the physical touchpad, starts the uinput proxy, and spawns the reader thread."""
        if not sys.platform.startswith("linux"):
            self._status = TouchpadCaptureStatus(mode="unsupported-platform")
            return False
        found, had_perm_error = find_physical_touchpad()
        if found is None:
            pending_relogin = _is_input_group_pending_relogin() if had_perm_error else False
            self._status = classify_touchpad_status(
                platform=sys.platform,
                device_name=None,
                had_input_permission_error=had_perm_error,
                uinput_writable=_is_uinput_writable(),
                in_input_group_pending_relogin=pending_relogin,
            )
            if had_perm_error:
                self._err_stream.write(
                    "Optional three- and four-finger gestures require touchpad access. "
                    "See Diagnostics for details.\n"
                )
                self._err_stream.flush()
            return False

        path, name, min_x, max_x, min_y, max_y = found
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        except OSError:
            self._status = classify_touchpad_status(
                platform=sys.platform,
                device_name=None,
                had_input_permission_error=True,
                uinput_writable=_is_uinput_writable(),
            )
            return False

        initial_slot = _read_current_mt_slot(fd)
        proxy = UinputTouchpadProxy.clone_from_evdev(fd, err_stream=self._err_stream)
        self._fd = fd
        self._proxy = proxy
        self._device_name = name
        self._status = classify_touchpad_status(
            platform=sys.platform,
            device_name=name,
            had_input_permission_error=False,
            uinput_writable=(proxy is not None),
        )
        self._tracker = EvdevTouchpadTracker(
            min_x,
            max_x,
            min_y,
            max_y,
            proxy_mode=(proxy is not None),
            initial_slot=initial_slot,
        )
        self._stop_event.clear()
        self._thread = threading.Thread(
            target=self._loop,
            name="quickmote-evdev-touchpad",
            daemon=True,
        )
        self._thread.start()
        mode_label = "uinput-proxy" if proxy is not None else "grab-fallback"
        self._err_stream.write(
            f"Touchpad evdev 3/4-finger capture active ({mode_label}): {name} ({path})\n"
        )
        self._err_stream.flush()
        return True

    def _set_grab(self, grab: bool) -> bool:
        fd = self._fd
        if fd is None:
            return False
        try:
            # Linux evdev EVIOCGRAB takes an integer flag directly (1 = grab, 0 = ungrab),
            # NOT a pointer to packed bytes (a non-NULL pointer is always treated as grab=1).
            fcntl.ioctl(fd, EVIOCGRAB, 1 if grab else 0)
            return True
        except OSError:
            return False

    def set_window_active(self, active: bool) -> None:
        """Acquires/releases the selective touchpad proxy grab according to window focus."""
        with self._lock:
            if self._tracker is None:
                return
            grab_change, proxy_events, lift = self._tracker.set_active(active)
            if self._proxy is not None and proxy_events:
                self._proxy.write_events(proxy_events)
            if grab_change is not None:
                if not self._set_grab(grab_change) and grab_change:
                    self._tracker.on_grab_failed()
        if lift is not None:
            self._on_contacts(lift)

    def stop(self) -> None:
        """Releases any grab, stops the reader thread, destroys the uinput proxy, and closes fds."""
        self._stop_event.set()
        with self._lock:
            if self._tracker is not None:
                _, proxy_events, _ = self._tracker.set_active(False, force=True)
                if self._proxy is not None and proxy_events:
                    self._proxy.write_events(proxy_events)
            self._set_grab(False)
        thread = self._thread
        if thread is not None and thread.is_alive():
            thread.join(timeout=0.5)
        self._thread = None
        proxy = self._proxy
        self._proxy = None
        if proxy is not None:
            proxy.close()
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
                        grab_change, proxy_events, emit_contacts = self._tracker.feed_event(
                            ev_type, ev_code, value
                        )
                        if self._proxy is not None and proxy_events:
                            self._proxy.write_events(proxy_events)
                        if grab_change is not None:
                            if not self._set_grab(grab_change) and grab_change:
                                self._tracker.on_grab_failed()
                    if emit_contacts is not None:
                        self._on_contacts(emit_contacts)
        finally:
            with self._lock:
                self._set_grab(False)


class SharedTouchpadBroker:
    """Coordinates a single ``EvdevTouchpadReader`` across multiple Linux viewer windows.

    Prevents ``/dev/uinput`` proxy duplication and ``EVIOCGRAB`` races when rapidly
    switching focus across multiple Seamless App windows, routing multi-touch frames
    strictly to the currently focused window and emitting a contact lift (``[]``) to
    the previously focused window whenever focus changes.
    """

    def __init__(
        self,
        reader_factory: Optional[
            Callable[[Callable[[list[tuple[int, int, int]]], None]], Any]
        ] = None,
    ) -> None:
        self._reader_factory = reader_factory or EvdevTouchpadReader
        self._lock = threading.Lock()
        self._reader: Optional[Any] = None
        self._reader_active = False
        self._windows: dict[str, Callable[[list[tuple[int, int, int]]], None]] = {}
        self._focused_window_id: Optional[str] = None
        self._windows_with_active_contacts: set[str] = set()
        self._status = TouchpadCaptureStatus(mode="gtk-only")

    @property
    def focused_window_id(self) -> Optional[str]:
        with self._lock:
            return self._focused_window_id

    @property
    def registered_window_ids(self) -> tuple[str, ...]:
        with self._lock:
            return tuple(self._windows.keys())

    @property
    def status(self) -> TouchpadCaptureStatus:
        with self._lock:
            return self._status

    @property
    def active(self) -> bool:
        with self._lock:
            return self._reader is not None and bool(getattr(self._reader, "active", False))

    def _dispatch_contacts(self, contacts: list[tuple[int, int, int]]) -> None:
        callback: Optional[Callable[[list[tuple[int, int, int]]], None]] = None
        with self._lock:
            win_id = self._focused_window_id
            if win_id is None:
                return
            callback = self._windows.get(win_id)
            if callback is None:
                return
            if contacts:
                self._windows_with_active_contacts.add(win_id)
            else:
                self._windows_with_active_contacts.discard(win_id)
        callback(contacts)

    def register_window(
        self,
        window_id: str,
        on_contacts: Callable[[list[tuple[int, int, int]]], None],
    ) -> TouchpadCaptureStatus:
        """Registers a window and starts the single shared reader on first registration."""
        with self._lock:
            self._windows[window_id] = on_contacts
            if self._reader is None:
                reader = self._reader_factory(self._dispatch_contacts)
                started = reader.start()
                self._status = getattr(reader, "status", TouchpadCaptureStatus(mode="gtk-only"))
                if started:
                    self._reader = reader
                    self._reader_active = False
            return self._status

    def set_window_focused(self, window_id: str, focused: bool) -> None:
        """Routes touchpad frames to the focused window and lifts contacts on focus switch."""
        lift_callback: Optional[Callable[[list[tuple[int, int, int]]], None]] = None
        reader_to_update: Optional[Any] = None
        desired_reader_active: Optional[bool] = None

        with self._lock:
            if focused:
                if window_id not in self._windows:
                    return
                prev = self._focused_window_id
                if prev is not None and prev != window_id:
                    if prev in self._windows_with_active_contacts:
                        self._windows_with_active_contacts.discard(prev)
                        lift_callback = self._windows.get(prev)
                self._focused_window_id = window_id
                if self._reader is not None and not self._reader_active:
                    self._reader_active = True
                    reader_to_update = self._reader
                    desired_reader_active = True
            else:
                if self._focused_window_id == window_id:
                    if window_id in self._windows_with_active_contacts:
                        self._windows_with_active_contacts.discard(window_id)
                        lift_callback = self._windows.get(window_id)
                    self._focused_window_id = None
                    if self._reader is not None and self._reader_active:
                        self._reader_active = False
                        reader_to_update = self._reader
                        desired_reader_active = False

        if lift_callback is not None:
            lift_callback([])
        if reader_to_update is not None and desired_reader_active is not None:
            reader_to_update.set_window_active(desired_reader_active)

    def unregister_window(self, window_id: str) -> None:
        """Unregisters a window, lifting contacts if needed and stopping the reader when empty."""
        lift_callback: Optional[Callable[[list[tuple[int, int, int]]], None]] = None
        reader_to_stop: Optional[Any] = None
        reader_to_deactivate: Optional[Any] = None

        with self._lock:
            cb = self._windows.pop(window_id, None)
            if window_id in self._windows_with_active_contacts:
                self._windows_with_active_contacts.discard(window_id)
                lift_callback = cb
            if self._focused_window_id == window_id:
                self._focused_window_id = None
                if self._reader is not None and self._reader_active and self._windows:
                    self._reader_active = False
                    reader_to_deactivate = self._reader
            if not self._windows and self._reader is not None:
                reader_to_stop = self._reader
                self._reader = None
                self._reader_active = False
                self._windows_with_active_contacts.clear()

        if lift_callback is not None:
            lift_callback([])
        if reader_to_deactivate is not None:
            reader_to_deactivate.set_window_active(False)
        if reader_to_stop is not None:
            reader_to_stop.stop()


_SHARED_BROKER_LOCK = threading.Lock()
_SHARED_BROKER: Optional[SharedTouchpadBroker] = None


def get_shared_touchpad_broker(
    reader_factory: Optional[
        Callable[[Callable[[list[tuple[int, int, int]]], None]], Any]
    ] = None,
) -> SharedTouchpadBroker:
    """Returns the process-wide ``SharedTouchpadBroker`` singleton."""
    global _SHARED_BROKER
    with _SHARED_BROKER_LOCK:
        if _SHARED_BROKER is None or reader_factory is not None:
            _SHARED_BROKER = SharedTouchpadBroker(reader_factory=reader_factory)
        return _SHARED_BROKER


def reset_shared_touchpad_broker() -> None:
    """Resets the process-wide ``SharedTouchpadBroker`` singleton (for clean teardown/tests)."""
    global _SHARED_BROKER
    with _SHARED_BROKER_LOCK:
        broker = _SHARED_BROKER
        _SHARED_BROKER = None
    if broker is not None:
        for wid in broker.registered_window_ids:
            broker.unregister_window(wid)
