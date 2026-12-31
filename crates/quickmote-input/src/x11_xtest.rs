//! Linux X11 XTest (`libX11.so.6` + `libXtst.so.6`) host input injector.
//!
//! Injects pointer motion, mouse buttons, scroll wheel clicks, keyboard transitions, and UTF-8
//! text directly into an isolated X11 display (for example `Xvfb` hosting `weston --backend=x11
//! --shell=kiosk`) without any compile-time X11 development headers by loading `libX11.so.6` and
//! `libXtst.so.6` dynamically via `dlopen` on Linux.
//!
//! Pure coordinate, keycode, button, and scroll translation helpers compile and run on every
//! platform so they can be exhaustively unit-tested anywhere. On non-Linux platforms,
//! [`X11XTestInjector::connect`] validates the configuration and returns
//! [`InputError::UnsupportedPlatform`].

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::ffi::CString;
use std::fmt;
#[cfg(target_os = "linux")]
use std::ptr;

use quickmote_protocol::{ButtonState, KeyState, ModifierFlags, MouseButton};

use crate::error::InputError;
use crate::injector::{InputBackendKind, InputInjector};
#[cfg(target_os = "linux")]
use crate::keymap::{char_to_xkb_keysym, evdev};

/// Maximum number of synthetic X11 scroll button clicks emitted for a single scroll packet.
pub const MAX_X11_SCROLL_CLICKS: u32 = 12;

/// Minimum Linux evdev keycode that maps onto a valid X11 evdev keycode (`1 + 8 = 9`).
const MIN_EVDEV_KEYCODE: u16 = 1;
/// Maximum Linux evdev keycode that fits in an 8-bit X11 keycode (`247 + 8 = 255`).
const MAX_EVDEV_KEYCODE: u16 = 247;
/// Standard X11 evdev keycode offset (`X11 keycode = evdev keycode + 8`).
const X11_EVDEV_KEYCODE_OFFSET: u32 = 8;

/// X11 button number for vertical scroll up (`dy_120 > 0`).
#[cfg(target_os = "linux")]
const X11_BUTTON_SCROLL_UP: u32 = 4;
/// X11 button number for vertical scroll down (`dy_120 < 0`).
#[cfg(target_os = "linux")]
const X11_BUTTON_SCROLL_DOWN: u32 = 5;
/// X11 button number for horizontal scroll left (`dx_120 < 0`).
#[cfg(target_os = "linux")]
const X11_BUTTON_SCROLL_LEFT: u32 = 6;
/// X11 button number for horizontal scroll right (`dx_120 > 0`).
#[cfg(target_os = "linux")]
const X11_BUTTON_SCROLL_RIGHT: u32 = 7;

/// X11 `XK_Shift_L` keysym (`0xFFE1`).
#[cfg(target_os = "linux")]
const XK_SHIFT_L: libc::c_ulong = 0xFFE1;

/// Configuration for connecting an [`X11XTestInjector`] to an X11 display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11XTestConfig {
    /// X11 display string (for example `":97"`).
    pub display: String,
    /// Target X11 screen width in pixels (must be greater than zero).
    pub width: u32,
    /// Target X11 screen height in pixels (must be greater than zero).
    pub height: u32,
}

impl X11XTestConfig {
    /// Creates a new [`X11XTestConfig`] for `display` with `width x height` pixel geometry.
    #[must_use]
    pub fn new(display: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            display: display.into(),
            width,
            height,
        }
    }

    /// Validates that `display` is non-empty without interior NUL bytes and that `width > 0`
    /// and `height > 0`.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] when any field is invalid.
    pub fn validate(&self) -> Result<(), InputError> {
        if self.display.trim().is_empty() {
            return Err(InputError::InvalidArgument(
                "X11 display name must not be empty".to_owned(),
            ));
        }
        if self.display.as_bytes().contains(&0) {
            return Err(InputError::InvalidArgument(
                "X11 display name must not contain NUL bytes".to_owned(),
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(InputError::InvalidArgument(format!(
                "X11 display dimensions must be positive, got {}x{}",
                self.width, self.height
            )));
        }
        Ok(())
    }
}

/// Maps a normalized `0..=65535` remote pointer coordinate onto an X11 pixel coordinate in
/// `0..=(extent - 1)`.
///
/// Returns `0` when `extent <= 1`.
#[must_use]
pub fn normalized_to_x11_pixel(norm: u16, extent: u32) -> i32 {
    if extent <= 1 {
        return 0;
    }
    let max_coord = u64::from(extent - 1).min(i32::MAX as u64);
    let scaled = (u64::from(norm) * max_coord + 32_767) / u64::from(u16::MAX);
    scaled.min(max_coord) as i32
}

/// Maps a Linux evdev keycode (`1..=247`) onto the standard X11 evdev keycode (`evdev_code + 8`).
///
/// Returns `None` for `0` or out-of-range keycodes (`> 247`).
#[must_use]
pub const fn evdev_to_x11_keycode(evdev_code: u16) -> Option<u32> {
    if evdev_code >= MIN_EVDEV_KEYCODE && evdev_code <= MAX_EVDEV_KEYCODE {
        Some(evdev_code as u32 + X11_EVDEV_KEYCODE_OFFSET)
    } else {
        None
    }
}

/// Maps a Quickmote wire [`MouseButton`] onto its X11 core pointer button number.
///
/// Mapping: `Left => 1`, `Middle => 2`, `Right => 3`, `Back => 8`, `Forward => 9`.
#[must_use]
pub const fn mouse_button_to_x11(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
        MouseButton::Back => 8,
        MouseButton::Forward => 9,
    }
}

/// Converts a 1/120th-detent scroll delta into `(positive_clicks, negative_clicks)` for X11
/// synthetic scroll wheel button presses.
///
/// Returns `(0, 0)` when `delta_120 == 0`. Any non-zero delta yields at least `1` click and at
/// most [`MAX_X11_SCROLL_CLICKS`] (`12`) clicks so a single scroll packet never stalls X11.
///
/// For vertical scroll (`dy_120`), positive maps to button `4` (scroll up) and negative maps to
/// button `5` (scroll down). For horizontal scroll (`dx_120`), positive maps to button `7`
/// (scroll right) and negative maps to button `6` (scroll left).
#[must_use]
pub fn scroll_delta_to_x11_clicks(delta_120: i32) -> (u32, u32) {
    if delta_120 == 0 {
        return (0, 0);
    }
    let mag = delta_120.unsigned_abs();
    let clicks = (mag.saturating_add(60) / 120).clamp(1, MAX_X11_SCROLL_CLICKS);
    if delta_120 > 0 {
        (clicks, 0)
    } else {
        (0, clicks)
    }
}

/// Returns `true` when typing `ch` via a synthetic US-layout X11 keycode requires holding Shift.
#[cfg(any(target_os = "linux", test))]
#[must_use]
const fn char_requires_shift(ch: char) -> bool {
    ch.is_ascii_uppercase()
        || matches!(
            ch,
            '~' | '!'
                | '@'
                | '#'
                | '$'
                | '%'
                | '^'
                | '&'
                | '*'
                | '('
                | ')'
                | '_'
                | '+'
                | '{'
                | '}'
                | '|'
                | ':'
                | '"'
                | '<'
                | '>'
                | '?'
        )
}

#[cfg(target_os = "linux")]
mod ffi {
    use std::ffi::CStr;

    use libc::{c_char, c_int, c_uint, c_ulong, c_void};

    use crate::error::InputError;

    pub type Display = c_void;
    pub type KeySym = c_ulong;
    pub type KeyCode = u8;

    pub type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut Display;
    pub type XCloseDisplayFn = unsafe extern "C" fn(*mut Display) -> c_int;
    pub type XFlushFn = unsafe extern "C" fn(*mut Display) -> c_int;
    pub type XKeysymToKeycodeFn = unsafe extern "C" fn(*mut Display, KeySym) -> KeyCode;
    pub type XStringToKeysymFn = unsafe extern "C" fn(*const c_char) -> KeySym;
    pub type XTestQueryExtensionFn =
        unsafe extern "C" fn(*mut Display, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;
    pub type XTestFakeMotionEventFn =
        unsafe extern "C" fn(*mut Display, c_int, c_int, c_int, c_ulong) -> c_int;
    pub type XTestFakeButtonEventFn =
        unsafe extern "C" fn(*mut Display, c_uint, c_int, c_ulong) -> c_int;
    pub type XTestFakeKeyEventFn =
        unsafe extern "C" fn(*mut Display, c_uint, c_int, c_ulong) -> c_int;

    pub struct X11XTestApi {
        pub libx11_handle: *mut c_void,
        pub libxtst_handle: *mut c_void,
        pub x_open_display: XOpenDisplayFn,
        pub x_close_display: XCloseDisplayFn,
        pub x_flush: XFlushFn,
        pub x_keysym_to_keycode: XKeysymToKeycodeFn,
        pub x_string_to_keysym: XStringToKeysymFn,
        pub xtest_query_extension: XTestQueryExtensionFn,
        pub xtest_fake_motion_event: XTestFakeMotionEventFn,
        pub xtest_fake_button_event: XTestFakeButtonEventFn,
        pub xtest_fake_key_event: XTestFakeKeyEventFn,
    }

    unsafe fn last_dlerror() -> String {
        let err = libc::dlerror();
        if err.is_null() {
            "unknown dynamic loader error".to_owned()
        } else {
            CStr::from_ptr(err).to_string_lossy().into_owned()
        }
    }

    unsafe fn open_library(soname: &[u8]) -> Result<*mut c_void, InputError> {
        let _ = libc::dlerror();
        let handle = libc::dlopen(
            soname.as_ptr().cast::<c_char>(),
            libc::RTLD_NOW | libc::RTLD_LOCAL,
        );
        if handle.is_null() {
            let label =
                std::str::from_utf8(&soname[..soname.len().saturating_sub(1)]).unwrap_or("library");
            return Err(InputError::BackendUnavailable(format!(
                "failed to load `{label}` via dlopen: {}",
                last_dlerror()
            )));
        }
        Ok(handle)
    }

    unsafe fn resolve_symbol<T>(handle: *mut c_void, symbol: &[u8]) -> Result<T, InputError> {
        let _ = libc::dlerror();
        let ptr = libc::dlsym(handle, symbol.as_ptr().cast::<c_char>());
        if ptr.is_null() {
            let label =
                std::str::from_utf8(&symbol[..symbol.len().saturating_sub(1)]).unwrap_or("symbol");
            return Err(InputError::BackendUnavailable(format!(
                "failed to resolve `{label}` via dlsym: {}",
                last_dlerror()
            )));
        }
        // SAFETY: Caller passes the exact C ABI function pointer type `T` matching the
        // resolved X11/XTest symbol, and `ptr` was verified non-null above.
        Ok(std::mem::transmute_copy::<*mut c_void, T>(&ptr))
    }

    impl X11XTestApi {
        pub fn load() -> Result<Self, InputError> {
            // SAFETY: `libX11.so.6` and `libXtst.so.6` are opened with `RTLD_NOW | RTLD_LOCAL`
            // using static NUL-terminated names and cleaned up on any error path.
            unsafe {
                let libx11_handle = open_library(b"libX11.so.6\0")?;
                let libxtst_handle = match open_library(b"libXtst.so.6\0") {
                    Ok(handle) => handle,
                    Err(err) => {
                        libc::dlclose(libx11_handle);
                        return Err(err);
                    }
                };

                let resolved = (|| -> Result<Self, InputError> {
                    Ok(Self {
                        libx11_handle,
                        libxtst_handle,
                        x_open_display: resolve_symbol(libx11_handle, b"XOpenDisplay\0")?,
                        x_close_display: resolve_symbol(libx11_handle, b"XCloseDisplay\0")?,
                        x_flush: resolve_symbol(libx11_handle, b"XFlush\0")?,
                        x_keysym_to_keycode: resolve_symbol(libx11_handle, b"XKeysymToKeycode\0")?,
                        x_string_to_keysym: resolve_symbol(libx11_handle, b"XStringToKeysym\0")?,
                        xtest_query_extension: resolve_symbol(
                            libxtst_handle,
                            b"XTestQueryExtension\0",
                        )?,
                        xtest_fake_motion_event: resolve_symbol(
                            libxtst_handle,
                            b"XTestFakeMotionEvent\0",
                        )?,
                        xtest_fake_button_event: resolve_symbol(
                            libxtst_handle,
                            b"XTestFakeButtonEvent\0",
                        )?,
                        xtest_fake_key_event: resolve_symbol(
                            libxtst_handle,
                            b"XTestFakeKeyEvent\0",
                        )?,
                    })
                })();

                if resolved.is_err() {
                    libc::dlclose(libxtst_handle);
                    libc::dlclose(libx11_handle);
                }

                resolved
            }
        }

        pub unsafe fn close_handles(&mut self) {
            if !self.libxtst_handle.is_null() {
                libc::dlclose(self.libxtst_handle);
                self.libxtst_handle = std::ptr::null_mut();
            }
            if !self.libx11_handle.is_null() {
                libc::dlclose(self.libx11_handle);
                self.libx11_handle = std::ptr::null_mut();
            }
        }
    }
}

/// Live Linux X11 XTest [`InputInjector`] that loads `libX11.so.6` and `libXtst.so.6` at runtime.
pub struct X11XTestInjector {
    config: X11XTestConfig,
    viewport: Option<std::sync::Arc<std::sync::Mutex<(u32, u32)>>>,
    display_guard: Option<std::sync::Arc<dyn Send + Sync>>,
    #[cfg(target_os = "linux")]
    api: ffi::X11XTestApi,
    #[cfg(target_os = "linux")]
    display: *mut ffi::Display,
    #[cfg(target_os = "linux")]
    pressed_buttons: BTreeSet<u32>,
    #[cfg(target_os = "linux")]
    pressed_keys: BTreeSet<u32>,
    stopped: bool,
}

// SAFETY: `X11XTestInjector` exclusively owns its X11 `Display*` connection and `dlopen` handles
// and only mutates them through `&mut self`, so moving the injector across threads is sound.
#[cfg(target_os = "linux")]
unsafe impl Send for X11XTestInjector {}

impl fmt::Debug for X11XTestInjector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("X11XTestInjector")
            .field("config", &self.config)
            .field("stopped", &self.stopped)
            .finish()
    }
}

impl X11XTestInjector {
    /// Track the active region of a resizable private Weston output.
    #[must_use]
    pub fn with_viewport(mut self, viewport: std::sync::Arc<std::sync::Mutex<(u32, u32)>>) -> Self {
        self.viewport = Some(viewport);
        self
    }

    #[cfg(target_os = "linux")]
    fn pointer_position(&self, x_norm: u16, y_norm: u16) -> (i32, i32) {
        let (width, height) =
            self.viewport
                .as_ref()
                .map_or((self.config.width, self.config.height), |size| {
                    *size
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                });
        (
            normalized_to_x11_pixel(x_norm, width),
            normalized_to_x11_pixel(y_norm, height),
        )
    }

    /// Retains the private X server until the input connection has closed.
    #[must_use]
    pub fn with_display_guard(mut self, guard: std::sync::Arc<dyn Send + Sync>) -> Self {
        self.display_guard = Some(guard);
        self
    }

    /// Connects to the configured X11 display and verifies the XTest extension is available.
    ///
    /// # Errors
    ///
    /// - Returns [`InputError::InvalidArgument`] if `config` has an empty display string, interior
    ///   NUL bytes, or zero width/height.
    /// - Returns [`InputError::UnsupportedPlatform`] on non-Linux operating systems.
    /// - Returns [`InputError::BackendUnavailable`] on Linux when `libX11.so.6` or `libXtst.so.6`
    ///   cannot be loaded, the display cannot be opened, or the XTest extension is absent.
    #[cfg(target_os = "linux")]
    pub fn connect(config: X11XTestConfig) -> Result<Self, InputError> {
        config.validate()?;
        let c_display = CString::new(config.display.as_str()).map_err(|_| {
            InputError::InvalidArgument("X11 display name must not contain NUL bytes".to_owned())
        })?;

        let mut api = ffi::X11XTestApi::load()?;

        // SAFETY: `api` holds valid resolved `libX11` and `libXtst` function pointers and
        // `c_display` is a valid NUL-terminated string. Any failure closes display & handles.
        let display = unsafe { (api.x_open_display)(c_display.as_ptr()) };
        if display.is_null() {
            unsafe {
                api.close_handles();
            }
            return Err(InputError::BackendUnavailable(format!(
                "XOpenDisplay failed for display `{}`",
                config.display
            )));
        }

        let mut event_base: libc::c_int = 0;
        let mut error_base: libc::c_int = 0;
        let mut major: libc::c_int = 0;
        let mut minor: libc::c_int = 0;
        // SAFETY: `display` is non-null and out-pointers point to valid stack integers.
        let has_xtest = unsafe {
            (api.xtest_query_extension)(
                display,
                &mut event_base,
                &mut error_base,
                &mut major,
                &mut minor,
            )
        };
        if has_xtest == 0 {
            unsafe {
                (api.x_close_display)(display);
                api.close_handles();
            }
            return Err(InputError::BackendUnavailable(format!(
                "XTest extension is unavailable on display `{}`",
                config.display
            )));
        }

        Ok(Self {
            config,
            viewport: None,
            display_guard: None,
            api,
            display,
            pressed_buttons: BTreeSet::new(),
            pressed_keys: BTreeSet::new(),
            stopped: false,
        })
    }

    /// Connects to the configured X11 display and verifies the XTest extension is available.
    ///
    /// # Errors
    ///
    /// - Returns [`InputError::InvalidArgument`] if `config` is invalid.
    /// - Always returns [`InputError::UnsupportedPlatform`] on non-Linux operating systems.
    #[cfg(not(target_os = "linux"))]
    pub fn connect(config: X11XTestConfig) -> Result<Self, InputError> {
        config.validate()?;
        Err(InputError::UnsupportedPlatform(format!(
            "X11 XTest host input injection is only supported on Linux (current OS: {})",
            std::env::consts::OS
        )))
    }

    /// Returns the configuration associated with this injector.
    #[must_use]
    pub fn config(&self) -> &X11XTestConfig {
        &self.config
    }

    #[cfg(target_os = "linux")]
    fn active_display(&self) -> Result<*mut ffi::Display, InputError> {
        if self.stopped || self.display.is_null() {
            return Err(InputError::BackendUnavailable(
                "X11 XTest injector has already been stopped".to_owned(),
            ));
        }
        Ok(self.display)
    }

    #[cfg(target_os = "linux")]
    fn fake_motion_raw(&self, dpy: *mut ffi::Display, px: i32, py: i32) -> Result<(), InputError> {
        // SAFETY: `dpy` is an active open X11 display owned by `self`.
        let status = unsafe { (self.api.xtest_fake_motion_event)(dpy, -1, px, py, 0) };
        if status == 0 {
            return Err(InputError::InjectionFailed(format!(
                "XTestFakeMotionEvent failed for ({px}, {py})"
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn fake_button_raw(
        &self,
        dpy: *mut ffi::Display,
        button: u32,
        pressed: bool,
    ) -> Result<(), InputError> {
        // SAFETY: `dpy` is an active open X11 display owned by `self`.
        let status = unsafe {
            (self.api.xtest_fake_button_event)(dpy, button, libc::c_int::from(pressed), 0)
        };
        if status == 0 {
            return Err(InputError::InjectionFailed(format!(
                "XTestFakeButtonEvent failed for button {button} (pressed={pressed})"
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn fake_key_raw(
        &self,
        dpy: *mut ffi::Display,
        keycode: u32,
        pressed: bool,
    ) -> Result<(), InputError> {
        // SAFETY: `dpy` is an active open X11 display owned by `self`.
        let status =
            unsafe { (self.api.xtest_fake_key_event)(dpy, keycode, libc::c_int::from(pressed), 0) };
        if status == 0 {
            return Err(InputError::InjectionFailed(format!(
                "XTestFakeKeyEvent failed for keycode {keycode} (pressed={pressed})"
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn flush_raw(&self, dpy: *mut ffi::Display) {
        // SAFETY: `dpy` is an active open X11 display owned by `self`.
        unsafe {
            (self.api.x_flush)(dpy);
        }
    }

    #[cfg(target_os = "linux")]
    fn resolve_char_keysym(&self, ch: char) -> ffi::KeySym {
        let named: Option<&[u8]> = match ch {
            '\n' | '\r' => Some(b"Return\0"),
            '\t' => Some(b"Tab\0"),
            ' ' => Some(b"space\0"),
            _ => None,
        };

        if let Some(sym_name) = named {
            // SAFETY: `sym_name` is a static NUL-terminated ASCII keysym name.
            let sym =
                unsafe { (self.api.x_string_to_keysym)(sym_name.as_ptr().cast::<libc::c_char>()) };
            if sym != 0 {
                return sym;
            }
        }

        let unicode_name = format!("U{:04X}", ch as u32);
        if let Ok(c_name) = CString::new(unicode_name) {
            // SAFETY: `c_name` is a valid NUL-terminated string.
            let sym = unsafe { (self.api.x_string_to_keysym)(c_name.as_ptr()) };
            if sym != 0 {
                return sym;
            }
        }

        ffi::KeySym::from(char_to_xkb_keysym(ch))
    }

    #[cfg(target_os = "linux")]
    fn resolve_shift_keycode(&self, dpy: *mut ffi::Display) -> u32 {
        // SAFETY: `dpy` is an active open X11 display owned by `self`.
        let kc = unsafe { (self.api.x_keysym_to_keycode)(dpy, XK_SHIFT_L) };
        if kc != 0 {
            u32::from(kc)
        } else {
            evdev_to_x11_keycode(evdev::KEY_LEFTSHIFT).unwrap_or(50)
        }
    }
}

impl InputInjector for X11XTestInjector {
    fn backend_kind(&self) -> InputBackendKind {
        InputBackendKind::X11XTest
    }

    #[cfg(target_os = "linux")]
    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError> {
        let dpy = self.active_display()?;
        let (px, py) = self.pointer_position(x_norm, y_norm);
        self.fake_motion_raw(dpy, px, py)?;
        self.flush_raw(dpy);
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn move_pointer_absolute(&mut self, _x_norm: u16, _y_norm: u16) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform(
            "X11 XTest host input injection is only supported on Linux".to_owned(),
        ))
    }

    #[cfg(target_os = "linux")]
    fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
    ) -> Result<(), InputError> {
        let dpy = self.active_display()?;
        let (px, py) = self.pointer_position(x_norm, y_norm);
        self.fake_motion_raw(dpy, px, py)?;

        let x11_btn = mouse_button_to_x11(button);
        let pressed = matches!(state, ButtonState::Pressed);
        self.fake_button_raw(dpy, x11_btn, pressed)?;
        if pressed {
            self.pressed_buttons.insert(x11_btn);
        } else {
            self.pressed_buttons.remove(&x11_btn);
        }
        self.flush_raw(dpy);
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn mouse_button(
        &mut self,
        _button: MouseButton,
        _state: ButtonState,
        _x_norm: u16,
        _y_norm: u16,
    ) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform(
            "X11 XTest host input injection is only supported on Linux".to_owned(),
        ))
    }

    #[cfg(target_os = "linux")]
    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError> {
        let dpy = self.active_display()?;
        let (up_clicks, down_clicks) = scroll_delta_to_x11_clicks(dy_120);
        let (right_clicks, left_clicks) = scroll_delta_to_x11_clicks(dx_120);

        let mut emitted = false;
        for (button, count) in [
            (X11_BUTTON_SCROLL_UP, up_clicks),
            (X11_BUTTON_SCROLL_DOWN, down_clicks),
            (X11_BUTTON_SCROLL_LEFT, left_clicks),
            (X11_BUTTON_SCROLL_RIGHT, right_clicks),
        ] {
            for _ in 0..count {
                self.fake_button_raw(dpy, button, true)?;
                self.fake_button_raw(dpy, button, false)?;
                emitted = true;
            }
        }

        if emitted {
            self.flush_raw(dpy);
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn scroll(&mut self, _dx_120: i32, _dy_120: i32) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform(
            "X11 XTest host input injection is only supported on Linux".to_owned(),
        ))
    }

    #[cfg(target_os = "linux")]
    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        _modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        let dpy = self.active_display()?;
        let keycode = evdev_to_x11_keycode(evdev_code).ok_or_else(|| {
            InputError::InvalidArgument(format!(
                "Linux evdev keycode {evdev_code} is out of X11 keycode range (1..=247)"
            ))
        })?;

        let pressed = matches!(state, KeyState::Pressed | KeyState::Repeat);
        self.fake_key_raw(dpy, keycode, pressed)?;
        if pressed {
            self.pressed_keys.insert(keycode);
        } else {
            self.pressed_keys.remove(&keycode);
        }
        self.flush_raw(dpy);
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn key_event(
        &mut self,
        _evdev_code: u16,
        _state: KeyState,
        _modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform(
            "X11 XTest host input injection is only supported on Linux".to_owned(),
        ))
    }

    #[cfg(target_os = "linux")]
    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        if text.is_empty() {
            return Err(InputError::InvalidArgument(
                "unicode text payload must not be empty".to_owned(),
            ));
        }
        let dpy = self.active_display()?;
        let shift_kc = self.resolve_shift_keycode(dpy);
        let mut emitted = false;

        for ch in text.chars() {
            let keysym = self.resolve_char_keysym(ch);
            if keysym == 0 {
                continue;
            }
            // SAFETY: `dpy` is an active open X11 display owned by `self`.
            let kc = unsafe { (self.api.x_keysym_to_keycode)(dpy, keysym) };
            if kc == 0 {
                continue;
            }
            let keycode = u32::from(kc);
            let need_shift = char_requires_shift(ch) && !self.pressed_keys.contains(&shift_kc);
            if need_shift {
                self.fake_key_raw(dpy, shift_kc, true)?;
            }
            let tap_result = self
                .fake_key_raw(dpy, keycode, true)
                .and_then(|()| self.fake_key_raw(dpy, keycode, false));
            if need_shift {
                let _ = self.fake_key_raw(dpy, shift_kc, false);
            }
            tap_result?;
            emitted = true;
        }

        if emitted {
            self.flush_raw(dpy);
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        if text.is_empty() {
            return Err(InputError::InvalidArgument(
                "unicode text payload must not be empty".to_owned(),
            ));
        }
        Err(InputError::UnsupportedPlatform(
            "X11 XTest host input injection is only supported on Linux".to_owned(),
        ))
    }

    #[cfg(target_os = "linux")]
    fn release_all(&mut self) -> Result<(), InputError> {
        if self.stopped || self.display.is_null() {
            self.pressed_keys.clear();
            self.pressed_buttons.clear();
            return Ok(());
        }
        let dpy = self.display;
        let held_keys: Vec<u32> = self.pressed_keys.iter().copied().collect();
        let held_buttons: Vec<u32> = self.pressed_buttons.iter().copied().collect();
        self.pressed_keys.clear();
        self.pressed_buttons.clear();

        let mut first_error: Option<InputError> = None;
        for keycode in held_keys {
            if let Err(err) = self.fake_key_raw(dpy, keycode, false) {
                first_error.get_or_insert(err);
            }
        }
        for button in held_buttons {
            if let Err(err) = self.fake_button_raw(dpy, button, false) {
                first_error.get_or_insert(err);
            }
        }
        self.flush_raw(dpy);

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn release_all(&mut self) -> Result<(), InputError> {
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        let _ = self.release_all();
        self.stopped = true;
        if !self.display.is_null() {
            let dpy = self.display;
            self.display = ptr::null_mut();
            // SAFETY: `dpy` is exclusively owned by `self` and closed once here.
            unsafe {
                (self.api.x_close_display)(dpy);
            }
        }
        // SAFETY: Handles are closed after `XCloseDisplay` and nulled to stay idempotent.
        unsafe {
            self.api.close_handles();
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn stop(&mut self) {
        self.stopped = true;
    }
}

impl Drop for X11XTestInjector {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::char_requires_shift;

    #[test]
    fn shift_detection_covers_uppercase_and_shifted_ascii_symbols() {
        assert!(char_requires_shift('A'));
        assert!(char_requires_shift('Z'));
        assert!(char_requires_shift('!'));
        assert!(char_requires_shift('@'));
        assert!(char_requires_shift('?'));
        assert!(char_requires_shift('{'));
        assert!(!char_requires_shift('a'));
        assert!(!char_requires_shift('0'));
        assert!(!char_requires_shift(' '));
        assert!(!char_requires_shift('/'));
    }
}
