//! Native Linux `/dev/uinput` virtual multitouch touchpad (MT protocol Type B).
//!
//! Translates atomic [`TouchpadContact`] snapshots into Linux kernel `input_event` batches so
//! `libinput` and GNOME Mutter interpret remote MacBook trackpad gestures 1:1 like a physical
//! laptop touchpad.
//!
//! The MT-B state machine ([`TouchpadSlotState`], [`RawInputEvent`], and evdev constants) is pure
//! cross-platform Rust and compiles and runs unit tests on both macOS and Linux. Opening the
//! kernel device via [`UinputTouchpad::open`] is Linux-only and returns
//! [`InputError::UnsupportedPlatform`] on non-Linux hosts.

use quickmote_protocol::{TouchpadContact, MAX_TOUCHPAD_CONTACTS};

use crate::error::InputError;

/// Linux evdev synchronization event type (`EV_SYN`).
pub const EV_SYN: u16 = 0x00;
/// Linux evdev synchronization report code (`SYN_REPORT`).
pub const SYN_REPORT: u16 = 0x00;
/// Linux evdev key/button event type (`EV_KEY`).
pub const EV_KEY: u16 = 0x01;
/// Linux evdev absolute axis event type (`EV_ABS`).
pub const EV_ABS: u16 = 0x03;

/// Linux evdev primary click button (`BTN_LEFT`).
pub const BTN_LEFT: u16 = 0x110;
/// Linux evdev 1-finger touchpad tool indicator (`BTN_TOOL_FINGER`).
pub const BTN_TOOL_FINGER: u16 = 0x145;
/// Linux evdev 5-finger touchpad tool indicator (`BTN_TOOL_QUINTTAP`).
pub const BTN_TOOL_QUINTTAP: u16 = 0x148;
/// Linux evdev contact-present indicator (`BTN_TOUCH`).
pub const BTN_TOUCH: u16 = 0x14a;
/// Linux evdev 2-finger touchpad tool indicator (`BTN_TOOL_DOUBLETAP`).
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
/// Linux evdev 3-finger touchpad tool indicator (`BTN_TOOL_TRIPLETAP`).
pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
/// Linux evdev 4-finger touchpad tool indicator (`BTN_TOOL_QUADTAP`).
pub const BTN_TOOL_QUADTAP: u16 = 0x14f;

/// Linux evdev legacy single-touch horizontal axis (`ABS_X`).
pub const ABS_X: u16 = 0x00;
/// Linux evdev legacy single-touch vertical axis (`ABS_Y`).
pub const ABS_Y: u16 = 0x01;
/// Linux evdev MT protocol B active slot index (`ABS_MT_SLOT`).
pub const ABS_MT_SLOT: u16 = 0x2f;
/// Linux evdev MT protocol B contact horizontal position (`ABS_MT_POSITION_X`).
pub const ABS_MT_POSITION_X: u16 = 0x35;
/// Linux evdev MT protocol B contact vertical position (`ABS_MT_POSITION_Y`).
pub const ABS_MT_POSITION_Y: u16 = 0x36;
/// Linux evdev MT protocol B contact tracking identifier (`ABS_MT_TRACKING_ID`).
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

/// Linux evdev input property marking a pointer-type touchpad (`INPUT_PROP_POINTER`).
pub const INPUT_PROP_POINTER: u16 = 0x00;
/// Linux evdev input property marking a clickpad/buttonpad (`INPUT_PROP_BUTTONPAD`).
pub const INPUT_PROP_BUTTONPAD: u16 = 0x02;

/// Virtual touchpad horizontal range in kernel units (`130 mm * 100 units/mm`).
pub const TOUCHPAD_WIDTH_UNITS: i32 = 13_000;
/// Virtual touchpad vertical range in kernel units (`80 mm * 100 units/mm`).
pub const TOUCHPAD_HEIGHT_UNITS: i32 = 8_000;
/// Virtual touchpad physical resolution in kernel units per millimeter (`100 units/mm`).
pub const TOUCHPAD_RESOLUTION_PER_MM: i32 = 100;

const MAX_TRACKING_ID: i32 = 65_535;
const TOUCHPAD_WIDTH_U32: u32 = 13_000;
const TOUCHPAD_HEIGHT_U32: u32 = 8_000;

/// Single Linux `input_event` tuple `(type, code, value)` without timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawInputEvent {
    /// Linux evdev event type (for example [`EV_ABS`], [`EV_KEY`], or [`EV_SYN`]).
    pub kind: u16,
    /// Linux evdev event code (for example [`ABS_MT_SLOT`], [`BTN_TOUCH`], or [`SYN_REPORT`]).
    pub code: u16,
    /// Signed 32-bit event value.
    pub value: i32,
}

impl RawInputEvent {
    /// Creates a new [`RawInputEvent`] with the given `(kind, code, value)`.
    #[must_use]
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveSlot {
    tracking_id: i32,
    x: i32,
    y: i32,
}

/// Pure Linux MT protocol Type B state machine translating [`TouchpadContact`] frames into
/// minimal kernel [`RawInputEvent`] batches.
#[derive(Debug)]
pub struct TouchpadSlotState {
    slots: [Option<ActiveSlot>; MAX_TOUCHPAD_CONTACTS],
    current_slot: Option<u8>,
    next_tracking_id: i32,
    touch_down: bool,
    active_tool_code: Option<u16>,
    last_abs_x: Option<i32>,
    last_abs_y: Option<i32>,
}

impl Default for TouchpadSlotState {
    fn default() -> Self {
        Self::new()
    }
}

impl TouchpadSlotState {
    /// Creates a new idle [`TouchpadSlotState`] with tracking IDs starting at `1`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_TOUCHPAD_CONTACTS],
            current_slot: None,
            next_tracking_id: 1,
            touch_down: false,
            active_tool_code: None,
            last_abs_x: None,
            last_abs_y: None,
        }
    }

    /// Scales a normalized horizontal coordinate (`0..=65535`) into virtual touchpad units
    /// (`0..=TOUCHPAD_WIDTH_UNITS`).
    #[must_use]
    pub fn scale_x(x_norm: u16) -> i32 {
        let scaled = ((u32::from(x_norm) * TOUCHPAD_WIDTH_U32) + 32_767) / 65_535;
        i32::try_from(scaled)
            .unwrap_or(TOUCHPAD_WIDTH_UNITS)
            .clamp(0, TOUCHPAD_WIDTH_UNITS)
    }

    /// Scales a normalized vertical coordinate (`0..=65535`) into virtual touchpad units
    /// (`0..=TOUCHPAD_HEIGHT_UNITS`).
    #[must_use]
    pub fn scale_y(y_norm: u16) -> i32 {
        let scaled = ((u32::from(y_norm) * TOUCHPAD_HEIGHT_U32) + 32_767) / 65_535;
        i32::try_from(scaled)
            .unwrap_or(TOUCHPAD_HEIGHT_UNITS)
            .clamp(0, TOUCHPAD_HEIGHT_UNITS)
    }

    /// Returns the number of currently active finger slots.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Returns `true` when at least one finger is currently touching the virtual surface.
    #[must_use]
    pub const fn is_touch_down(&self) -> bool {
        self.touch_down
    }

    /// Diffs `contacts` against the previous active slots and returns the exact Linux MT-B
    /// [`RawInputEvent`] batch terminated by [`SYN_REPORT`].
    ///
    /// Returns an empty `Vec` without mutating state when `contacts` is empty and no slots are
    /// active, or when no slot state changed relative to the previous frame.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `contacts.len() > MAX_TOUCHPAD_CONTACTS`, any
    /// contact has `slot >= MAX_TOUCHPAD_CONTACTS`, or two contacts share the same `slot`.
    pub fn diff_to_events(
        &mut self,
        contacts: &[TouchpadContact],
    ) -> Result<Vec<RawInputEvent>, InputError> {
        if contacts.len() > MAX_TOUCHPAD_CONTACTS {
            return Err(InputError::InvalidArgument(format!(
                "touchpad frame has {} contacts, exceeding maximum of {MAX_TOUCHPAD_CONTACTS}",
                contacts.len()
            )));
        }

        let mut incoming: [Option<TouchpadContact>; MAX_TOUCHPAD_CONTACTS] =
            [None; MAX_TOUCHPAD_CONTACTS];
        for contact in contacts {
            let slot_idx = usize::from(contact.slot);
            if slot_idx >= MAX_TOUCHPAD_CONTACTS {
                return Err(InputError::InvalidArgument(format!(
                    "touchpad contact slot {} is out of range (expected 0..{MAX_TOUCHPAD_CONTACTS})",
                    contact.slot
                )));
            }
            if incoming[slot_idx].is_some() {
                return Err(InputError::InvalidArgument(format!(
                    "duplicate touchpad contact slot {} in frame",
                    contact.slot
                )));
            }
            incoming[slot_idx] = Some(*contact);
        }

        if contacts.is_empty() && self.slots.iter().all(Option::is_none) {
            return Ok(Vec::new());
        }

        let mut events = Vec::with_capacity(32);

        // Lift any previously active slot absent from the new contact frame.
        for (slot_idx, incoming_slot) in incoming.iter().enumerate() {
            if self.slots[slot_idx].is_some() && incoming_slot.is_none() {
                let slot = u8::try_from(slot_idx).unwrap_or(0);
                self.emit_slot_if_needed(slot, &mut events);
                events.push(RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1));
                self.slots[slot_idx] = None;
            }
        }

        // Apply active contacts in ascending slot order for deterministic event streams.
        for (slot_idx, incoming_slot) in incoming.iter().enumerate() {
            let Some(contact) = incoming_slot else {
                continue;
            };
            let x = Self::scale_x(contact.x_norm);
            let y = Self::scale_y(contact.y_norm);
            match self.slots[slot_idx] {
                None => {
                    self.emit_slot_if_needed(contact.slot, &mut events);
                    let tracking_id = self.alloc_tracking_id();
                    events.push(RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, tracking_id));
                    events.push(RawInputEvent::new(EV_ABS, ABS_MT_POSITION_X, x));
                    events.push(RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y));
                    self.slots[slot_idx] = Some(ActiveSlot { tracking_id, x, y });
                }
                Some(prev) => {
                    let x_changed = prev.x != x;
                    let y_changed = prev.y != y;
                    if x_changed || y_changed {
                        self.emit_slot_if_needed(contact.slot, &mut events);
                        if x_changed {
                            events.push(RawInputEvent::new(EV_ABS, ABS_MT_POSITION_X, x));
                        }
                        if y_changed {
                            events.push(RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y));
                        }
                        self.slots[slot_idx] = Some(ActiveSlot {
                            tracking_id: prev.tracking_id,
                            x,
                            y,
                        });
                    }
                }
            }
        }

        // Single-touch legacy mirror required by libinput, tracking the lowest active slot.
        if let Some(primary) = self.slots.iter().flatten().next().copied() {
            let newly_touching = !self.touch_down;
            if newly_touching || self.last_abs_x != Some(primary.x) {
                events.push(RawInputEvent::new(EV_ABS, ABS_X, primary.x));
                self.last_abs_x = Some(primary.x);
            }
            if newly_touching || self.last_abs_y != Some(primary.y) {
                events.push(RawInputEvent::new(EV_ABS, ABS_Y, primary.y));
                self.last_abs_y = Some(primary.y);
            }
        } else {
            self.last_abs_x = None;
            self.last_abs_y = None;
        }

        let active_count = self.active_count();
        let desired_touch = active_count > 0;
        if desired_touch != self.touch_down {
            events.push(RawInputEvent::new(
                EV_KEY,
                BTN_TOUCH,
                i32::from(desired_touch),
            ));
            self.touch_down = desired_touch;
        }

        let desired_tool = tool_code_for_finger_count(active_count);
        if self.active_tool_code != desired_tool {
            if let Some(prev_tool) = self.active_tool_code {
                events.push(RawInputEvent::new(EV_KEY, prev_tool, 0));
            }
            if let Some(next_tool) = desired_tool {
                events.push(RawInputEvent::new(EV_KEY, next_tool, 1));
            }
            self.active_tool_code = desired_tool;
        }

        if !events.is_empty() {
            events.push(RawInputEvent::new(EV_SYN, SYN_REPORT, 0));
        }

        Ok(events)
    }

    fn emit_slot_if_needed(&mut self, slot: u8, events: &mut Vec<RawInputEvent>) {
        if self.current_slot != Some(slot) {
            events.push(RawInputEvent::new(EV_ABS, ABS_MT_SLOT, i32::from(slot)));
            self.current_slot = Some(slot);
        }
    }

    fn alloc_tracking_id(&mut self) -> i32 {
        let id = self.next_tracking_id;
        self.next_tracking_id = if id >= MAX_TRACKING_ID { 1 } else { id + 1 };
        id
    }
}

const fn tool_code_for_finger_count(count: usize) -> Option<u16> {
    match count {
        0 => None,
        1 => Some(BTN_TOOL_FINGER),
        2 => Some(BTN_TOOL_DOUBLETAP),
        3 => Some(BTN_TOOL_TRIPLETAP),
        4 => Some(BTN_TOOL_QUADTAP),
        _ => Some(BTN_TOOL_QUINTTAP),
    }
}

#[cfg(any(target_os = "linux", test))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
// -- Kernel ABI struct fields are read by Linux /dev/uinput ioctls rather than Rust code.
#[allow(dead_code)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[cfg(any(target_os = "linux", test))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
// -- Kernel ABI struct fields are read by Linux /dev/uinput ioctls rather than Rust code.
#[allow(dead_code)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[cfg(any(target_os = "linux", test))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
// -- Kernel ABI struct fields are read by Linux /dev/uinput ioctls rather than Rust code.
#[allow(dead_code)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[cfg(any(target_os = "linux", test))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
// -- Kernel ABI struct fields are read by Linux /dev/uinput ioctls rather than Rust code.
#[allow(dead_code)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsinfo,
}

#[cfg(target_os = "linux")]
const UI_DEV_CREATE: libc::Ioctl = 0x5501;
#[cfg(target_os = "linux")]
const UI_DEV_DESTROY: libc::Ioctl = 0x5502;
#[cfg(target_os = "linux")]
const UI_DEV_SETUP: libc::Ioctl = 0x405c_5503;
#[cfg(target_os = "linux")]
const UI_ABS_SETUP: libc::Ioctl = 0x401c_5504;
#[cfg(target_os = "linux")]
const UI_SET_EVBIT: libc::Ioctl = 0x4004_5564;
#[cfg(target_os = "linux")]
const UI_SET_KEYBIT: libc::Ioctl = 0x4004_5565;
#[cfg(target_os = "linux")]
const UI_SET_ABSBIT: libc::Ioctl = 0x4004_5567;
#[cfg(target_os = "linux")]
const UI_SET_PROPBIT: libc::Ioctl = 0x4004_556e;
#[cfg(target_os = "linux")]
const BUS_USB: u16 = 0x03;

/// Kernel-backed Linux `/dev/uinput` virtual multitouch touchpad.
///
/// Registers a `130 mm x 80 mm` MT-B clickpad device named `"Quickmote Virtual Touchpad"` so
/// `libinput` and Wayland compositors recognize native 2-, 3-, 4-, and 5-finger gestures.
#[derive(Debug)]
pub struct UinputTouchpad {
    #[cfg(target_os = "linux")]
    file: std::fs::File,
    state: TouchpadSlotState,
}

impl UinputTouchpad {
    /// Opens `/dev/uinput` and registers the virtual multitouch touchpad device.
    ///
    /// On non-Linux hosts, immediately returns [`InputError::UnsupportedPlatform`].
    ///
    /// # Errors
    ///
    /// Returns [`InputError::UnsupportedPlatform`] on non-Linux hosts,
    /// [`InputError::PermissionDenied`] when the current user cannot open `/dev/uinput`, or
    /// [`InputError::BackendUnavailable`] if `/dev/uinput` is missing or kernel setup fails.
    pub fn open() -> Result<Self, InputError> {
        #[cfg(not(target_os = "linux"))]
        {
            Err(InputError::UnsupportedPlatform(
                "Linux /dev/uinput virtual touchpad is only supported on Linux".to_owned(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::open_linux()
        }
    }

    /// Injects an atomic snapshot of active multitouch finger contacts (`0..=5`; empty lifts all
    /// fingers) into the virtual touchpad.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `contacts` fails validation,
    /// [`InputError::InjectionFailed`] if writing to `/dev/uinput` fails, or
    /// [`InputError::UnsupportedPlatform`] on non-Linux hosts.
    pub fn inject_frame(&mut self, contacts: &[TouchpadContact]) -> Result<(), InputError> {
        let events = self.state.diff_to_events(contacts)?;
        if events.is_empty() {
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        {
            self.write_events_linux(&events)
        }

        #[cfg(not(target_os = "linux"))]
        {
            Err(InputError::UnsupportedPlatform(
                "Linux /dev/uinput virtual touchpad is only supported on Linux".to_owned(),
            ))
        }
    }

    /// Lifts all currently active finger contacts on the virtual touchpad.
    ///
    /// # Errors
    ///
    /// Propagates any [`InputError`] returned by [`Self::inject_frame`].
    pub fn release_all(&mut self) -> Result<(), InputError> {
        self.inject_frame(&[])
    }

    #[cfg(target_os = "linux")]
    fn open_linux() -> Result<Self, InputError> {
        use std::fs::OpenOptions;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/uinput")
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::PermissionDenied => InputError::PermissionDenied(format!(
                    "cannot open /dev/uinput ({err}); grant /dev/uinput write permission via a \
                     udev rule (for example: KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\", \
                     TAG+=\"uaccess\")"
                )),
                std::io::ErrorKind::NotFound => InputError::BackendUnavailable(format!(
                    "/dev/uinput is unavailable ({err}); load the uinput kernel module"
                )),
                _ => InputError::BackendUnavailable(format!("failed to open /dev/uinput: {err}")),
            })?;

        let fd = file.as_raw_fd();

        for evbit in [EV_SYN, EV_KEY, EV_ABS] {
            ioctl_set_bit(fd, UI_SET_EVBIT, evbit, "UI_SET_EVBIT")?;
        }
        for propbit in [INPUT_PROP_POINTER, INPUT_PROP_BUTTONPAD] {
            ioctl_set_bit(fd, UI_SET_PROPBIT, propbit, "UI_SET_PROPBIT")?;
        }
        for keybit in [
            BTN_LEFT,
            BTN_TOUCH,
            BTN_TOOL_FINGER,
            BTN_TOOL_DOUBLETAP,
            BTN_TOOL_TRIPLETAP,
            BTN_TOOL_QUADTAP,
            BTN_TOOL_QUINTTAP,
        ] {
            ioctl_set_bit(fd, UI_SET_KEYBIT, keybit, "UI_SET_KEYBIT")?;
        }
        for absbit in [
            ABS_X,
            ABS_Y,
            ABS_MT_SLOT,
            ABS_MT_TRACKING_ID,
            ABS_MT_POSITION_X,
            ABS_MT_POSITION_Y,
        ] {
            ioctl_set_bit(fd, UI_SET_ABSBIT, absbit, "UI_SET_ABSBIT")?;
        }

        let max_slot = i32::try_from(MAX_TOUCHPAD_CONTACTS.saturating_sub(1)).unwrap_or(4);
        let abs_configs = [
            (ABS_X, 0, TOUCHPAD_WIDTH_UNITS, TOUCHPAD_RESOLUTION_PER_MM),
            (ABS_Y, 0, TOUCHPAD_HEIGHT_UNITS, TOUCHPAD_RESOLUTION_PER_MM),
            (ABS_MT_SLOT, 0, max_slot, 0),
            (ABS_MT_TRACKING_ID, 0, MAX_TRACKING_ID, 0),
            (
                ABS_MT_POSITION_X,
                0,
                TOUCHPAD_WIDTH_UNITS,
                TOUCHPAD_RESOLUTION_PER_MM,
            ),
            (
                ABS_MT_POSITION_Y,
                0,
                TOUCHPAD_HEIGHT_UNITS,
                TOUCHPAD_RESOLUTION_PER_MM,
            ),
        ];

        for (code, minimum, maximum, resolution) in abs_configs {
            let setup = UinputAbsSetup {
                code,
                absinfo: InputAbsinfo {
                    value: 0,
                    minimum,
                    maximum,
                    fuzz: 0,
                    flat: 0,
                    resolution,
                },
            };
            // SAFETY: `fd` is an open `/dev/uinput` descriptor and `setup` is a valid
            // `#[repr(C)]` `uinput_abs_setup` struct matching the Linux kernel ABI.
            let rc = unsafe { libc::ioctl(fd, UI_ABS_SETUP, std::ptr::from_ref(&setup)) };
            check_ioctl(rc, "UI_ABS_SETUP")?;
        }

        let mut name = [0u8; 80];
        let device_name = b"Quickmote Virtual Touchpad";
        name[..device_name.len()].copy_from_slice(device_name);
        let dev_setup = UinputSetup {
            id: InputId {
                bustype: BUS_USB,
                vendor: 0x1234,
                product: 0x514d,
                version: 1,
            },
            name,
            ff_effects_max: 0,
        };
        // SAFETY: `fd` is an open `/dev/uinput` descriptor and `dev_setup` is a valid
        // `#[repr(C)]` `uinput_setup` struct matching the Linux kernel ABI.
        let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, std::ptr::from_ref(&dev_setup)) };
        check_ioctl(rc, "UI_DEV_SETUP")?;

        // SAFETY: `fd` is an open configured `/dev/uinput` descriptor and `UI_DEV_CREATE`
        // takes no extra arguments.
        let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
        check_ioctl(rc, "UI_DEV_CREATE")?;

        Ok(Self {
            file,
            state: TouchpadSlotState::new(),
        })
    }

    #[cfg(target_os = "linux")]
    fn write_events_linux(&mut self, events: &[RawInputEvent]) -> Result<(), InputError> {
        use std::io::Write;

        let mut kernel_events = Vec::with_capacity(events.len());
        for raw in events {
            // SAFETY: `libc::input_event` is a plain-old-data C struct where all-zeros
            // represents a valid timestamp (populated by the kernel on write).
            let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
            ev.type_ = raw.kind;
            ev.code = raw.code;
            ev.value = raw.value;
            kernel_events.push(ev);
        }

        let byte_len = std::mem::size_of_val(kernel_events.as_slice());
        // SAFETY: `kernel_events` is a contiguous initialized slice of zero-initialized
        // `#[repr(C)]` `libc::input_event` structs, so reading it as bytes for `write_all` is
        // sound for the lifetime of this call.
        let bytes =
            unsafe { std::slice::from_raw_parts(kernel_events.as_ptr().cast::<u8>(), byte_len) };

        self.file.write_all(bytes).map_err(|err| {
            InputError::InjectionFailed(format!(
                "failed to write multitouch events to /dev/uinput: {err}"
            ))
        })
    }
}

impl Drop for UinputTouchpad {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;

            let _ = self.release_all();
            // SAFETY: `self.file` is an open `/dev/uinput` descriptor and `UI_DEV_DESTROY` takes
            // no additional arguments.
            unsafe {
                let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn ioctl_set_bit(
    fd: std::os::fd::RawFd,
    request: libc::Ioctl,
    bit: u16,
    label: &str,
) -> Result<(), InputError> {
    // SAFETY: `fd` is an open `/dev/uinput` descriptor and `UI_SET_*BIT` ioctls accept a single
    // `c_int` bit index by value.
    let rc = unsafe { libc::ioctl(fd, request, libc::c_int::from(bit)) };
    check_ioctl(rc, label)
}

#[cfg(target_os = "linux")]
fn check_ioctl(rc: libc::c_int, label: &str) -> Result<(), InputError> {
    if rc >= 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return Err(InputError::PermissionDenied(format!(
            "/dev/uinput ioctl {label} denied ({err}); verify /dev/uinput udev permissions"
        )));
    }
    Err(InputError::BackendUnavailable(format!(
        "/dev/uinput ioctl {label} failed: {err}"
    )))
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::{InputAbsinfo, InputId, UinputAbsSetup, UinputSetup};

    #[test]
    fn linux_uinput_struct_sizes_match_kernel_abi() {
        assert_eq!(size_of::<InputId>(), 8);
        assert_eq!(size_of::<InputAbsinfo>(), 24);
        assert_eq!(size_of::<UinputAbsSetup>(), 28);
        assert_eq!(offset_of!(UinputAbsSetup, absinfo), 4);
        assert_eq!(size_of::<UinputSetup>(), 92);
        assert_eq!(offset_of!(UinputSetup, name), 8);
        assert_eq!(offset_of!(UinputSetup, ff_effects_max), 88);
    }
}
