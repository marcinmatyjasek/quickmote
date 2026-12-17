//! macOS-to-Linux keycode translation, Polish diacritics, XKB keysyms, shortcut remapping,
//! and customizable Quickmote local shortcut bindings.

use std::collections::{BTreeMap, BTreeSet};

use quickmote_protocol::{InputEventPayload, KeyState, ModifierFlags};

/// Standard Linux `input-event-codes.h` evdev keyboard keycode constants.
pub mod evdev {
    /// Escape key (`KEY_ESC`).
    pub const KEY_ESC: u16 = 1;
    /// Top-row digit `1` (`KEY_1`).
    pub const KEY_1: u16 = 2;
    /// Top-row digit `2` (`KEY_2`).
    pub const KEY_2: u16 = 3;
    /// Top-row digit `3` (`KEY_3`).
    pub const KEY_3: u16 = 4;
    /// Top-row digit `4` (`KEY_4`).
    pub const KEY_4: u16 = 5;
    /// Top-row digit `5` (`KEY_5`).
    pub const KEY_5: u16 = 6;
    /// Top-row digit `6` (`KEY_6`).
    pub const KEY_6: u16 = 7;
    /// Top-row digit `7` (`KEY_7`).
    pub const KEY_7: u16 = 8;
    /// Top-row digit `8` (`KEY_8`).
    pub const KEY_8: u16 = 9;
    /// Top-row digit `9` (`KEY_9`).
    pub const KEY_9: u16 = 10;
    /// Top-row digit `0` (`KEY_0`).
    pub const KEY_0: u16 = 11;
    /// Minus / underscore key (`KEY_MINUS`).
    pub const KEY_MINUS: u16 = 12;
    /// Equals / plus key (`KEY_EQUAL`).
    pub const KEY_EQUAL: u16 = 13;
    /// Backspace key (`KEY_BACKSPACE`).
    pub const KEY_BACKSPACE: u16 = 14;
    /// Tab key (`KEY_TAB`).
    pub const KEY_TAB: u16 = 15;
    /// Letter `Q` (`KEY_Q`).
    pub const KEY_Q: u16 = 16;
    /// Letter `W` (`KEY_W`).
    pub const KEY_W: u16 = 17;
    /// Letter `E` (`KEY_E`).
    pub const KEY_E: u16 = 18;
    /// Letter `R` (`KEY_R`).
    pub const KEY_R: u16 = 19;
    /// Letter `T` (`KEY_T`).
    pub const KEY_T: u16 = 20;
    /// Letter `Y` (`KEY_Y`).
    pub const KEY_Y: u16 = 21;
    /// Letter `U` (`KEY_U`).
    pub const KEY_U: u16 = 22;
    /// Letter `I` (`KEY_I`).
    pub const KEY_I: u16 = 23;
    /// Letter `O` (`KEY_O`).
    pub const KEY_O: u16 = 24;
    /// Letter `P` (`KEY_P`).
    pub const KEY_P: u16 = 25;
    /// Left bracket `[` / `{` (`KEY_LEFTBRACE`).
    pub const KEY_LEFTBRACE: u16 = 26;
    /// Right bracket `]` / `}` (`KEY_RIGHTBRACE`).
    pub const KEY_RIGHTBRACE: u16 = 27;
    /// Enter / Return key (`KEY_ENTER`).
    pub const KEY_ENTER: u16 = 28;
    /// Left Control modifier (`KEY_LEFTCTRL`).
    pub const KEY_LEFTCTRL: u16 = 29;
    /// Letter `A` (`KEY_A`).
    pub const KEY_A: u16 = 30;
    /// Letter `S` (`KEY_S`).
    pub const KEY_S: u16 = 31;
    /// Letter `D` (`KEY_D`).
    pub const KEY_D: u16 = 32;
    /// Letter `F` (`KEY_F`).
    pub const KEY_F: u16 = 33;
    /// Letter `G` (`KEY_G`).
    pub const KEY_G: u16 = 34;
    /// Letter `H` (`KEY_H`).
    pub const KEY_H: u16 = 35;
    /// Letter `J` (`KEY_J`).
    pub const KEY_J: u16 = 36;
    /// Letter `K` (`KEY_K`).
    pub const KEY_K: u16 = 37;
    /// Letter `L` (`KEY_L`).
    pub const KEY_L: u16 = 38;
    /// Semicolon `;` / `:` (`KEY_SEMICOLON`).
    pub const KEY_SEMICOLON: u16 = 39;
    /// Apostrophe `'` / `"` (`KEY_APOSTROPHE`).
    pub const KEY_APOSTROPHE: u16 = 40;
    /// Grave accent `` ` `` / `~` (`KEY_GRAVE`).
    pub const KEY_GRAVE: u16 = 41;
    /// Left Shift modifier (`KEY_LEFTSHIFT`).
    pub const KEY_LEFTSHIFT: u16 = 42;
    /// Backslash `\` / `|` (`KEY_BACKSLASH`).
    pub const KEY_BACKSLASH: u16 = 43;
    /// Letter `Z` (`KEY_Z`).
    pub const KEY_Z: u16 = 44;
    /// Letter `X` (`KEY_X`).
    pub const KEY_X: u16 = 45;
    /// Letter `C` (`KEY_C`).
    pub const KEY_C: u16 = 46;
    /// Letter `V` (`KEY_V`).
    pub const KEY_V: u16 = 47;
    /// Letter `B` (`KEY_B`).
    pub const KEY_B: u16 = 48;
    /// Letter `N` (`KEY_N`).
    pub const KEY_N: u16 = 49;
    /// Letter `M` (`KEY_M`).
    pub const KEY_M: u16 = 50;
    /// Comma `,` / `<` (`KEY_COMMA`).
    pub const KEY_COMMA: u16 = 51;
    /// Period `.` / `>` (`KEY_DOT`).
    pub const KEY_DOT: u16 = 52;
    /// Slash `/` / `?` (`KEY_SLASH`).
    pub const KEY_SLASH: u16 = 53;
    /// Right Shift modifier (`KEY_RIGHTSHIFT`).
    pub const KEY_RIGHTSHIFT: u16 = 54;
    /// Left Alt modifier (`KEY_LEFTALT`).
    pub const KEY_LEFTALT: u16 = 56;
    /// Spacebar (`KEY_SPACE`).
    pub const KEY_SPACE: u16 = 57;
    /// Caps Lock key (`KEY_CAPSLOCK`).
    pub const KEY_CAPSLOCK: u16 = 58;
    /// Function key `F1` (`KEY_F1`).
    pub const KEY_F1: u16 = 59;
    /// Function key `F2` (`KEY_F2`).
    pub const KEY_F2: u16 = 60;
    /// Function key `F3` (`KEY_F3`).
    pub const KEY_F3: u16 = 61;
    /// Function key `F4` (`KEY_F4`).
    pub const KEY_F4: u16 = 62;
    /// Function key `F5` (`KEY_F5`).
    pub const KEY_F5: u16 = 63;
    /// Function key `F6` (`KEY_F6`).
    pub const KEY_F6: u16 = 64;
    /// Function key `F7` (`KEY_F7`).
    pub const KEY_F7: u16 = 65;
    /// Function key `F8` (`KEY_F8`).
    pub const KEY_F8: u16 = 66;
    /// Function key `F9` (`KEY_F9`).
    pub const KEY_F9: u16 = 67;
    /// Function key `F10` (`KEY_F10`).
    pub const KEY_F10: u16 = 68;
    /// Function key `F11` (`KEY_F11`).
    pub const KEY_F11: u16 = 87;
    /// Function key `F12` (`KEY_F12`).
    pub const KEY_F12: u16 = 88;
    /// Right Control modifier (`KEY_RIGHTCTRL`).
    pub const KEY_RIGHTCTRL: u16 = 97;
    /// Right Alt / AltGr modifier (`KEY_RIGHTALT`).
    pub const KEY_RIGHTALT: u16 = 100;
    /// Home key (`KEY_HOME`).
    pub const KEY_HOME: u16 = 102;
    /// Up arrow key (`KEY_UP`).
    pub const KEY_UP: u16 = 103;
    /// Page Up key (`KEY_PAGEUP`).
    pub const KEY_PAGEUP: u16 = 104;
    /// Left arrow key (`KEY_LEFT`).
    pub const KEY_LEFT: u16 = 105;
    /// Right arrow key (`KEY_RIGHT`).
    pub const KEY_RIGHT: u16 = 106;
    /// End key (`KEY_END`).
    pub const KEY_END: u16 = 107;
    /// Down arrow key (`KEY_DOWN`).
    pub const KEY_DOWN: u16 = 108;
    /// Page Down key (`KEY_PAGEDOWN`).
    pub const KEY_PAGEDOWN: u16 = 109;
    /// Insert key (`KEY_INSERT`).
    pub const KEY_INSERT: u16 = 110;
    /// Forward Delete key (`KEY_DELETE`).
    pub const KEY_DELETE: u16 = 111;
    /// Left Super / Meta modifier (`KEY_LEFTMETA`).
    pub const KEY_LEFTMETA: u16 = 125;
    /// Right Super / Meta modifier (`KEY_RIGHTMETA`).
    pub const KEY_RIGHTMETA: u16 = 126;
}

/// Standard macOS Carbon `HIToolbox/Events.h` virtual keycode constants (`kVK_*`).
pub mod mac {
    /// ANSI `A` (`kVK_ANSI_A`).
    pub const VK_ANSI_A: u16 = 0x00;
    /// ANSI `S` (`kVK_ANSI_S`).
    pub const VK_ANSI_S: u16 = 0x01;
    /// ANSI `D` (`kVK_ANSI_D`).
    pub const VK_ANSI_D: u16 = 0x02;
    /// ANSI `F` (`kVK_ANSI_F`).
    pub const VK_ANSI_F: u16 = 0x03;
    /// ANSI `H` (`kVK_ANSI_H`).
    pub const VK_ANSI_H: u16 = 0x04;
    /// ANSI `G` (`kVK_ANSI_G`).
    pub const VK_ANSI_G: u16 = 0x05;
    /// ANSI `Z` (`kVK_ANSI_Z`).
    pub const VK_ANSI_Z: u16 = 0x06;
    /// ANSI `X` (`kVK_ANSI_X`).
    pub const VK_ANSI_X: u16 = 0x07;
    /// ANSI `C` (`kVK_ANSI_C`).
    pub const VK_ANSI_C: u16 = 0x08;
    /// ANSI `V` (`kVK_ANSI_V`).
    pub const VK_ANSI_V: u16 = 0x09;
    /// ANSI `B` (`kVK_ANSI_B`).
    pub const VK_ANSI_B: u16 = 0x0B;
    /// ANSI `Q` (`kVK_ANSI_Q`).
    pub const VK_ANSI_Q: u16 = 0x0C;
    /// ANSI `W` (`kVK_ANSI_W`).
    pub const VK_ANSI_W: u16 = 0x0D;
    /// ANSI `E` (`kVK_ANSI_E`).
    pub const VK_ANSI_E: u16 = 0x0E;
    /// ANSI `R` (`kVK_ANSI_R`).
    pub const VK_ANSI_R: u16 = 0x0F;
    /// ANSI `Y` (`kVK_ANSI_Y`).
    pub const VK_ANSI_Y: u16 = 0x10;
    /// ANSI `T` (`kVK_ANSI_T`).
    pub const VK_ANSI_T: u16 = 0x11;
    /// ANSI `1` (`kVK_ANSI_1`).
    pub const VK_ANSI_1: u16 = 0x12;
    /// ANSI `2` (`kVK_ANSI_2`).
    pub const VK_ANSI_2: u16 = 0x13;
    /// ANSI `3` (`kVK_ANSI_3`).
    pub const VK_ANSI_3: u16 = 0x14;
    /// ANSI `4` (`kVK_ANSI_4`).
    pub const VK_ANSI_4: u16 = 0x15;
    /// ANSI `6` (`kVK_ANSI_6`).
    pub const VK_ANSI_6: u16 = 0x16;
    /// ANSI `5` (`kVK_ANSI_5`).
    pub const VK_ANSI_5: u16 = 0x17;
    /// ANSI `=` (`kVK_ANSI_Equal`).
    pub const VK_ANSI_EQUAL: u16 = 0x18;
    /// ANSI `9` (`kVK_ANSI_9`).
    pub const VK_ANSI_9: u16 = 0x19;
    /// ANSI `7` (`kVK_ANSI_7`).
    pub const VK_ANSI_7: u16 = 0x1A;
    /// ANSI `-` (`kVK_ANSI_Minus`).
    pub const VK_ANSI_MINUS: u16 = 0x1B;
    /// ANSI `8` (`kVK_ANSI_8`).
    pub const VK_ANSI_8: u16 = 0x1C;
    /// ANSI `0` (`kVK_ANSI_0`).
    pub const VK_ANSI_0: u16 = 0x1D;
    /// ANSI `]` (`kVK_ANSI_RightBracket`).
    pub const VK_ANSI_RIGHT_BRACKET: u16 = 0x1E;
    /// ANSI `O` (`kVK_ANSI_O`).
    pub const VK_ANSI_O: u16 = 0x1F;
    /// ANSI `U` (`kVK_ANSI_U`).
    pub const VK_ANSI_U: u16 = 0x20;
    /// ANSI `[` (`kVK_ANSI_LeftBracket`).
    pub const VK_ANSI_LEFT_BRACKET: u16 = 0x21;
    /// ANSI `I` (`kVK_ANSI_I`).
    pub const VK_ANSI_I: u16 = 0x22;
    /// ANSI `P` (`kVK_ANSI_P`).
    pub const VK_ANSI_P: u16 = 0x23;
    /// Return / Enter (`kVK_Return`).
    pub const VK_RETURN: u16 = 0x24;
    /// ANSI `L` (`kVK_ANSI_L`).
    pub const VK_ANSI_L: u16 = 0x25;
    /// ANSI `J` (`kVK_ANSI_J`).
    pub const VK_ANSI_J: u16 = 0x26;
    /// ANSI `'` (`kVK_ANSI_Quote`).
    pub const VK_ANSI_QUOTE: u16 = 0x27;
    /// ANSI `K` (`kVK_ANSI_K`).
    pub const VK_ANSI_K: u16 = 0x28;
    /// ANSI `;` (`kVK_ANSI_Semicolon`).
    pub const VK_ANSI_SEMICOLON: u16 = 0x29;
    /// ANSI `\` (`kVK_ANSI_Backslash`).
    pub const VK_ANSI_BACKSLASH: u16 = 0x2A;
    /// ANSI `,` (`kVK_ANSI_Comma`).
    pub const VK_ANSI_COMMA: u16 = 0x2B;
    /// ANSI `/` (`kVK_ANSI_Slash`).
    pub const VK_ANSI_SLASH: u16 = 0x2C;
    /// ANSI `N` (`kVK_ANSI_N`).
    pub const VK_ANSI_N: u16 = 0x2D;
    /// ANSI `M` (`kVK_ANSI_M`).
    pub const VK_ANSI_M: u16 = 0x2E;
    /// ANSI `.` (`kVK_ANSI_Period`).
    pub const VK_ANSI_PERIOD: u16 = 0x2F;
    /// Tab (`kVK_Tab`).
    pub const VK_TAB: u16 = 0x30;
    /// Spacebar (`kVK_Space`).
    pub const VK_SPACE: u16 = 0x31;
    /// ANSI `` ` `` (`kVK_ANSI_Grave`).
    pub const VK_ANSI_GRAVE: u16 = 0x32;
    /// Delete / Backspace (`kVK_Delete`).
    pub const VK_DELETE: u16 = 0x33;
    /// Escape (`kVK_Escape`).
    pub const VK_ESCAPE: u16 = 0x35;
    /// Right Command (`kVK_RightCommand`).
    pub const VK_RIGHT_COMMAND: u16 = 0x36;
    /// Left Command (`kVK_Command`).
    pub const VK_COMMAND: u16 = 0x37;
    /// Left Shift (`kVK_Shift`).
    pub const VK_SHIFT: u16 = 0x38;
    /// Caps Lock (`kVK_CapsLock`).
    pub const VK_CAPS_LOCK: u16 = 0x39;
    /// Left Option / Alt (`kVK_Option`).
    pub const VK_OPTION: u16 = 0x3A;
    /// Left Control (`kVK_Control`).
    pub const VK_CONTROL: u16 = 0x3B;
    /// Right Shift (`kVK_RightShift`).
    pub const VK_RIGHT_SHIFT: u16 = 0x3C;
    /// Right Option / AltGr (`kVK_RightOption`).
    pub const VK_RIGHT_OPTION: u16 = 0x3D;
    /// Right Control (`kVK_RightControl`).
    pub const VK_RIGHT_CONTROL: u16 = 0x3E;
    /// Function key `F5` (`kVK_F5`).
    pub const VK_F5: u16 = 0x60;
    /// Function key `F6` (`kVK_F6`).
    pub const VK_F6: u16 = 0x61;
    /// Function key `F7` (`kVK_F7`).
    pub const VK_F7: u16 = 0x62;
    /// Function key `F3` (`kVK_F3`).
    pub const VK_F3: u16 = 0x63;
    /// Function key `F8` (`kVK_F8`).
    pub const VK_F8: u16 = 0x64;
    /// Function key `F9` (`kVK_F9`).
    pub const VK_F9: u16 = 0x65;
    /// Function key `F11` (`kVK_F11`).
    pub const VK_F11: u16 = 0x67;
    /// Function key `F10` (`kVK_F10`).
    pub const VK_F10: u16 = 0x6D;
    /// Function key `F12` (`kVK_F12`).
    pub const VK_F12: u16 = 0x6F;
    /// Home (`kVK_Home`).
    pub const VK_HOME: u16 = 0x73;
    /// Page Up (`kVK_PageUp`).
    pub const VK_PAGE_UP: u16 = 0x74;
    /// Forward Delete (`kVK_ForwardDelete`).
    pub const VK_FORWARD_DELETE: u16 = 0x75;
    /// Function key `F4` (`kVK_F4`).
    pub const VK_F4: u16 = 0x76;
    /// End (`kVK_End`).
    pub const VK_END: u16 = 0x77;
    /// Function key `F2` (`kVK_F2`).
    pub const VK_F2: u16 = 0x78;
    /// Page Down (`kVK_PageDown`).
    pub const VK_PAGE_DOWN: u16 = 0x79;
    /// Function key `F1` (`kVK_F1`).
    pub const VK_F1: u16 = 0x7A;
    /// Left Arrow (`kVK_LeftArrow`).
    pub const VK_LEFT_ARROW: u16 = 0x7B;
    /// Right Arrow (`kVK_RightArrow`).
    pub const VK_RIGHT_ARROW: u16 = 0x7C;
    /// Down Arrow (`kVK_DownArrow`).
    pub const VK_DOWN_ARROW: u16 = 0x7D;
    /// Up Arrow (`kVK_UpArrow`).
    pub const VK_UP_ARROW: u16 = 0x7E;
}

/// Maps a macOS virtual keycode (`kVK_*`) to its corresponding Linux evdev keycode.
///
/// Returns `None` for unmapped or vendor-specific macOS virtual keycodes.
#[must_use]
pub const fn mac_keycode_to_evdev(mac_keycode: u16) -> Option<u16> {
    match mac_keycode {
        mac::VK_ANSI_A => Some(evdev::KEY_A),
        mac::VK_ANSI_S => Some(evdev::KEY_S),
        mac::VK_ANSI_D => Some(evdev::KEY_D),
        mac::VK_ANSI_F => Some(evdev::KEY_F),
        mac::VK_ANSI_H => Some(evdev::KEY_H),
        mac::VK_ANSI_G => Some(evdev::KEY_G),
        mac::VK_ANSI_Z => Some(evdev::KEY_Z),
        mac::VK_ANSI_X => Some(evdev::KEY_X),
        mac::VK_ANSI_C => Some(evdev::KEY_C),
        mac::VK_ANSI_V => Some(evdev::KEY_V),
        mac::VK_ANSI_B => Some(evdev::KEY_B),
        mac::VK_ANSI_Q => Some(evdev::KEY_Q),
        mac::VK_ANSI_W => Some(evdev::KEY_W),
        mac::VK_ANSI_E => Some(evdev::KEY_E),
        mac::VK_ANSI_R => Some(evdev::KEY_R),
        mac::VK_ANSI_Y => Some(evdev::KEY_Y),
        mac::VK_ANSI_T => Some(evdev::KEY_T),
        mac::VK_ANSI_1 => Some(evdev::KEY_1),
        mac::VK_ANSI_2 => Some(evdev::KEY_2),
        mac::VK_ANSI_3 => Some(evdev::KEY_3),
        mac::VK_ANSI_4 => Some(evdev::KEY_4),
        mac::VK_ANSI_6 => Some(evdev::KEY_6),
        mac::VK_ANSI_5 => Some(evdev::KEY_5),
        mac::VK_ANSI_EQUAL => Some(evdev::KEY_EQUAL),
        mac::VK_ANSI_9 => Some(evdev::KEY_9),
        mac::VK_ANSI_7 => Some(evdev::KEY_7),
        mac::VK_ANSI_MINUS => Some(evdev::KEY_MINUS),
        mac::VK_ANSI_8 => Some(evdev::KEY_8),
        mac::VK_ANSI_0 => Some(evdev::KEY_0),
        mac::VK_ANSI_RIGHT_BRACKET => Some(evdev::KEY_RIGHTBRACE),
        mac::VK_ANSI_O => Some(evdev::KEY_O),
        mac::VK_ANSI_U => Some(evdev::KEY_U),
        mac::VK_ANSI_LEFT_BRACKET => Some(evdev::KEY_LEFTBRACE),
        mac::VK_ANSI_I => Some(evdev::KEY_I),
        mac::VK_ANSI_P => Some(evdev::KEY_P),
        mac::VK_RETURN => Some(evdev::KEY_ENTER),
        mac::VK_ANSI_L => Some(evdev::KEY_L),
        mac::VK_ANSI_J => Some(evdev::KEY_J),
        mac::VK_ANSI_QUOTE => Some(evdev::KEY_APOSTROPHE),
        mac::VK_ANSI_K => Some(evdev::KEY_K),
        mac::VK_ANSI_SEMICOLON => Some(evdev::KEY_SEMICOLON),
        mac::VK_ANSI_BACKSLASH => Some(evdev::KEY_BACKSLASH),
        mac::VK_ANSI_COMMA => Some(evdev::KEY_COMMA),
        mac::VK_ANSI_SLASH => Some(evdev::KEY_SLASH),
        mac::VK_ANSI_N => Some(evdev::KEY_N),
        mac::VK_ANSI_M => Some(evdev::KEY_M),
        mac::VK_ANSI_PERIOD => Some(evdev::KEY_DOT),
        mac::VK_TAB => Some(evdev::KEY_TAB),
        mac::VK_SPACE => Some(evdev::KEY_SPACE),
        mac::VK_ANSI_GRAVE => Some(evdev::KEY_GRAVE),
        mac::VK_DELETE => Some(evdev::KEY_BACKSPACE),
        mac::VK_ESCAPE => Some(evdev::KEY_ESC),
        mac::VK_RIGHT_COMMAND => Some(evdev::KEY_RIGHTMETA),
        mac::VK_COMMAND => Some(evdev::KEY_LEFTMETA),
        mac::VK_SHIFT => Some(evdev::KEY_LEFTSHIFT),
        mac::VK_CAPS_LOCK => Some(evdev::KEY_CAPSLOCK),
        mac::VK_OPTION => Some(evdev::KEY_LEFTALT),
        mac::VK_CONTROL => Some(evdev::KEY_LEFTCTRL),
        mac::VK_RIGHT_SHIFT => Some(evdev::KEY_RIGHTSHIFT),
        mac::VK_RIGHT_OPTION => Some(evdev::KEY_RIGHTALT),
        mac::VK_RIGHT_CONTROL => Some(evdev::KEY_RIGHTCTRL),
        mac::VK_F1 => Some(evdev::KEY_F1),
        mac::VK_F2 => Some(evdev::KEY_F2),
        mac::VK_F3 => Some(evdev::KEY_F3),
        mac::VK_F4 => Some(evdev::KEY_F4),
        mac::VK_F5 => Some(evdev::KEY_F5),
        mac::VK_F6 => Some(evdev::KEY_F6),
        mac::VK_F7 => Some(evdev::KEY_F7),
        mac::VK_F8 => Some(evdev::KEY_F8),
        mac::VK_F9 => Some(evdev::KEY_F9),
        mac::VK_F10 => Some(evdev::KEY_F10),
        mac::VK_F11 => Some(evdev::KEY_F11),
        mac::VK_F12 => Some(evdev::KEY_F12),
        mac::VK_HOME => Some(evdev::KEY_HOME),
        mac::VK_PAGE_UP => Some(evdev::KEY_PAGEUP),
        mac::VK_FORWARD_DELETE => Some(evdev::KEY_DELETE),
        mac::VK_END => Some(evdev::KEY_END),
        mac::VK_PAGE_DOWN => Some(evdev::KEY_PAGEDOWN),
        mac::VK_LEFT_ARROW => Some(evdev::KEY_LEFT),
        mac::VK_RIGHT_ARROW => Some(evdev::KEY_RIGHT),
        mac::VK_DOWN_ARROW => Some(evdev::KEY_DOWN),
        mac::VK_UP_ARROW => Some(evdev::KEY_UP),
        _ => None,
    }
}

/// Maps a Linux evdev keyboard keycode (`KEY_*`) to its corresponding macOS virtual keycode
/// (`kVK_*`).
///
/// This is the exact bijective inverse of [`mac_keycode_to_evdev`]. Returns `None` for unmapped
/// evdev keycodes (such as `0` or [`evdev::KEY_INSERT`]).
#[must_use]
pub const fn evdev_to_mac_keycode(evdev_code: u16) -> Option<u16> {
    match evdev_code {
        evdev::KEY_A => Some(mac::VK_ANSI_A),
        evdev::KEY_S => Some(mac::VK_ANSI_S),
        evdev::KEY_D => Some(mac::VK_ANSI_D),
        evdev::KEY_F => Some(mac::VK_ANSI_F),
        evdev::KEY_H => Some(mac::VK_ANSI_H),
        evdev::KEY_G => Some(mac::VK_ANSI_G),
        evdev::KEY_Z => Some(mac::VK_ANSI_Z),
        evdev::KEY_X => Some(mac::VK_ANSI_X),
        evdev::KEY_C => Some(mac::VK_ANSI_C),
        evdev::KEY_V => Some(mac::VK_ANSI_V),
        evdev::KEY_B => Some(mac::VK_ANSI_B),
        evdev::KEY_Q => Some(mac::VK_ANSI_Q),
        evdev::KEY_W => Some(mac::VK_ANSI_W),
        evdev::KEY_E => Some(mac::VK_ANSI_E),
        evdev::KEY_R => Some(mac::VK_ANSI_R),
        evdev::KEY_Y => Some(mac::VK_ANSI_Y),
        evdev::KEY_T => Some(mac::VK_ANSI_T),
        evdev::KEY_1 => Some(mac::VK_ANSI_1),
        evdev::KEY_2 => Some(mac::VK_ANSI_2),
        evdev::KEY_3 => Some(mac::VK_ANSI_3),
        evdev::KEY_4 => Some(mac::VK_ANSI_4),
        evdev::KEY_6 => Some(mac::VK_ANSI_6),
        evdev::KEY_5 => Some(mac::VK_ANSI_5),
        evdev::KEY_EQUAL => Some(mac::VK_ANSI_EQUAL),
        evdev::KEY_9 => Some(mac::VK_ANSI_9),
        evdev::KEY_7 => Some(mac::VK_ANSI_7),
        evdev::KEY_MINUS => Some(mac::VK_ANSI_MINUS),
        evdev::KEY_8 => Some(mac::VK_ANSI_8),
        evdev::KEY_0 => Some(mac::VK_ANSI_0),
        evdev::KEY_RIGHTBRACE => Some(mac::VK_ANSI_RIGHT_BRACKET),
        evdev::KEY_O => Some(mac::VK_ANSI_O),
        evdev::KEY_U => Some(mac::VK_ANSI_U),
        evdev::KEY_LEFTBRACE => Some(mac::VK_ANSI_LEFT_BRACKET),
        evdev::KEY_I => Some(mac::VK_ANSI_I),
        evdev::KEY_P => Some(mac::VK_ANSI_P),
        evdev::KEY_ENTER => Some(mac::VK_RETURN),
        evdev::KEY_L => Some(mac::VK_ANSI_L),
        evdev::KEY_J => Some(mac::VK_ANSI_J),
        evdev::KEY_APOSTROPHE => Some(mac::VK_ANSI_QUOTE),
        evdev::KEY_K => Some(mac::VK_ANSI_K),
        evdev::KEY_SEMICOLON => Some(mac::VK_ANSI_SEMICOLON),
        evdev::KEY_BACKSLASH => Some(mac::VK_ANSI_BACKSLASH),
        evdev::KEY_COMMA => Some(mac::VK_ANSI_COMMA),
        evdev::KEY_SLASH => Some(mac::VK_ANSI_SLASH),
        evdev::KEY_N => Some(mac::VK_ANSI_N),
        evdev::KEY_M => Some(mac::VK_ANSI_M),
        evdev::KEY_DOT => Some(mac::VK_ANSI_PERIOD),
        evdev::KEY_TAB => Some(mac::VK_TAB),
        evdev::KEY_SPACE => Some(mac::VK_SPACE),
        evdev::KEY_GRAVE => Some(mac::VK_ANSI_GRAVE),
        evdev::KEY_BACKSPACE => Some(mac::VK_DELETE),
        evdev::KEY_ESC => Some(mac::VK_ESCAPE),
        evdev::KEY_RIGHTMETA => Some(mac::VK_RIGHT_COMMAND),
        evdev::KEY_LEFTMETA => Some(mac::VK_COMMAND),
        evdev::KEY_LEFTSHIFT => Some(mac::VK_SHIFT),
        evdev::KEY_CAPSLOCK => Some(mac::VK_CAPS_LOCK),
        evdev::KEY_LEFTALT => Some(mac::VK_OPTION),
        evdev::KEY_LEFTCTRL => Some(mac::VK_CONTROL),
        evdev::KEY_RIGHTSHIFT => Some(mac::VK_RIGHT_SHIFT),
        evdev::KEY_RIGHTALT => Some(mac::VK_RIGHT_OPTION),
        evdev::KEY_RIGHTCTRL => Some(mac::VK_RIGHT_CONTROL),
        evdev::KEY_F1 => Some(mac::VK_F1),
        evdev::KEY_F2 => Some(mac::VK_F2),
        evdev::KEY_F3 => Some(mac::VK_F3),
        evdev::KEY_F4 => Some(mac::VK_F4),
        evdev::KEY_F5 => Some(mac::VK_F5),
        evdev::KEY_F6 => Some(mac::VK_F6),
        evdev::KEY_F7 => Some(mac::VK_F7),
        evdev::KEY_F8 => Some(mac::VK_F8),
        evdev::KEY_F9 => Some(mac::VK_F9),
        evdev::KEY_F10 => Some(mac::VK_F10),
        evdev::KEY_F11 => Some(mac::VK_F11),
        evdev::KEY_F12 => Some(mac::VK_F12),
        evdev::KEY_HOME => Some(mac::VK_HOME),
        evdev::KEY_PAGEUP => Some(mac::VK_PAGE_UP),
        evdev::KEY_DELETE => Some(mac::VK_FORWARD_DELETE),
        evdev::KEY_END => Some(mac::VK_END),
        evdev::KEY_PAGEDOWN => Some(mac::VK_PAGE_DOWN),
        evdev::KEY_LEFT => Some(mac::VK_LEFT_ARROW),
        evdev::KEY_RIGHT => Some(mac::VK_RIGHT_ARROW),
        evdev::KEY_DOWN => Some(mac::VK_DOWN_ARROW),
        evdev::KEY_UP => Some(mac::VK_UP_ARROW),
        _ => None,
    }
}

/// Returns `true` when `ch` is one of the 18 Polish diacritic letters
/// (`ą ć ę ł ń ó ś ź ż Ą Ć Ę Ł Ń Ó Ś Ź Ż`).
#[must_use]
pub const fn is_polish_diacritic(ch: char) -> bool {
    matches!(
        ch,
        'ą' | 'ć'
            | 'ę'
            | 'ł'
            | 'ń'
            | 'ó'
            | 'ś'
            | 'ź'
            | 'ż'
            | 'Ą'
            | 'Ć'
            | 'Ę'
            | 'Ł'
            | 'Ń'
            | 'Ó'
            | 'Ś'
            | 'Ź'
            | 'Ż'
    )
}

/// Maps a Polish Programmer layout base ASCII letter pressed with Option/AltGr (and optional
/// `shift`) to the corresponding Polish diacritic character.
///
/// Supports `a/c/e/l/n/o/s/x/z` -> `ą/ć/ę/ł/ń/ó/ś/ź/ż` (and uppercase equivalents when `shift`
/// is `true`).
#[must_use]
pub const fn polish_char_from_option(base_ascii: char, shift: bool) -> Option<char> {
    let lower = base_ascii.to_ascii_lowercase();
    match (lower, shift) {
        ('a', false) => Some('ą'),
        ('a', true) => Some('Ą'),
        ('c', false) => Some('ć'),
        ('c', true) => Some('Ć'),
        ('e', false) => Some('ę'),
        ('e', true) => Some('Ę'),
        ('l', false) => Some('ł'),
        ('l', true) => Some('Ł'),
        ('n', false) => Some('ń'),
        ('n', true) => Some('Ń'),
        ('o', false) => Some('ó'),
        ('o', true) => Some('Ó'),
        ('s', false) => Some('ś'),
        ('s', true) => Some('Ś'),
        ('x', false) => Some('ź'),
        ('x', true) => Some('Ź'),
        ('z', false) => Some('ż'),
        ('z', true) => Some('Ż'),
        _ => None,
    }
}

/// Converts a Unicode character to its standard XKB keysym value.
///
/// Printable ASCII characters (`0x20..=0x7E`) map directly to their code point. Non-ASCII
/// Unicode characters (including all 18 Polish diacritics) map to the standard XKB Unicode
/// keysym range `0x0100_0000 | (ch as u32)`.
#[must_use]
pub const fn char_to_xkb_keysym(ch: char) -> u32 {
    let code = ch as u32;
    if code >= 0x20 && code <= 0x7E {
        code
    } else {
        0x0100_0000 | code
    }
}

const fn mac_keycode_polish_base_ascii(mac_keycode: u16) -> Option<char> {
    match mac_keycode {
        mac::VK_ANSI_A => Some('a'),
        mac::VK_ANSI_C => Some('c'),
        mac::VK_ANSI_E => Some('e'),
        mac::VK_ANSI_L => Some('l'),
        mac::VK_ANSI_N => Some('n'),
        mac::VK_ANSI_O => Some('o'),
        mac::VK_ANSI_S => Some('s'),
        mac::VK_ANSI_X => Some('x'),
        mac::VK_ANSI_Z => Some('z'),
        _ => None,
    }
}

const fn evdev_polish_base_ascii(evdev_code: u16) -> Option<char> {
    match evdev_code {
        evdev::KEY_A => Some('a'),
        evdev::KEY_C => Some('c'),
        evdev::KEY_E => Some('e'),
        evdev::KEY_L => Some('l'),
        evdev::KEY_N => Some('n'),
        evdev::KEY_O => Some('o'),
        evdev::KEY_S => Some('s'),
        evdev::KEY_X => Some('x'),
        evdev::KEY_Z => Some('z'),
        _ => None,
    }
}

const fn is_standard_mac_cmd_shortcut_key(mac_keycode: u16) -> bool {
    matches!(
        mac_keycode,
        mac::VK_ANSI_C
            | mac::VK_ANSI_V
            | mac::VK_ANSI_X
            | mac::VK_ANSI_Z
            | mac::VK_ANSI_A
            | mac::VK_ANSI_S
            | mac::VK_ANSI_F
            | mac::VK_ANSI_W
            | mac::VK_ANSI_T
            | mac::VK_ANSI_L
            | mac::VK_ANSI_N
            | mac::VK_ANSI_P
            | mac::VK_ANSI_R
            | mac::VK_ANSI_Q
    )
}

const fn is_standard_linux_ctrl_shortcut_key(evdev_code: u16) -> bool {
    matches!(
        evdev_code,
        evdev::KEY_C
            | evdev::KEY_V
            | evdev::KEY_X
            | evdev::KEY_Z
            | evdev::KEY_A
            | evdev::KEY_S
            | evdev::KEY_F
            | evdev::KEY_W
            | evdev::KEY_T
            | evdev::KEY_L
            | evdev::KEY_N
            | evdev::KEY_P
            | evdev::KEY_R
            | evdev::KEY_Q
    )
}

const fn remove_modifier(flags: ModifierFlags, to_remove: ModifierFlags) -> ModifierFlags {
    ModifierFlags::from_bits(flags.bits() & !to_remove.bits())
}

fn modifier_flag_evdev_keys(flags: ModifierFlags) -> Vec<u16> {
    let mut keys = Vec::new();
    if flags.contains(ModifierFlags::CTRL) {
        keys.push(evdev::KEY_LEFTCTRL);
    }
    if flags.contains(ModifierFlags::SHIFT) {
        keys.push(evdev::KEY_LEFTSHIFT);
    }
    if flags.contains(ModifierFlags::ALT) {
        keys.push(evdev::KEY_LEFTALT);
    }
    if flags.contains(ModifierFlags::ALT_GR) {
        keys.push(evdev::KEY_RIGHTALT);
    }
    if flags.contains(ModifierFlags::SUPER) {
        keys.push(evdev::KEY_LEFTMETA);
    }
    keys
}

const fn is_modifier_evdev(evdev_code: u16) -> bool {
    matches!(
        evdev_code,
        evdev::KEY_LEFTCTRL
            | evdev::KEY_RIGHTCTRL
            | evdev::KEY_LEFTSHIFT
            | evdev::KEY_RIGHTSHIFT
            | evdev::KEY_LEFTALT
            | evdev::KEY_RIGHTALT
            | evdev::KEY_LEFTMETA
            | evdev::KEY_RIGHTMETA
    )
}

/// A user-defined remapping from a macOS modifier+keycode chord to a Linux evdev target chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomShortcutRule {
    /// Required macOS modifier flags for the rule to match.
    pub source_modifiers: ModifierFlags,
    /// Source macOS virtual keycode (`kVK_*`).
    pub source_mac_keycode: u16,
    /// Target Linux modifier flags emitted with the remapped key.
    pub target_modifiers: ModifierFlags,
    /// Target Linux evdev keycode emitted on the remote host.
    pub target_evdev_code: u16,
}

/// Strategy used by [`InputTranslator`] when converting macOS keyboard events to Linux events.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum KeyMappingMode {
    /// Forward every physical macOS keycode to its 1:1 Linux evdev equivalent.
    Physical,
    /// Automatically translate Polish diacritics to [`InputEventPayload::UnicodeText`] and
    /// standard macOS `Command+<key>` edit/navigation shortcuts to Linux `Ctrl+<key>` while
    /// preserving terminal `Ctrl+C/D/Z/R/L/A/E/U/K/W` chords verbatim.
    #[default]
    AutoTranslate,
    /// Apply custom user-defined shortcut rules first, falling back to [`Self::AutoTranslate`]
    /// for unmatched keys.
    Custom(Vec<CustomShortcutRule>),
}

/// Raw macOS keyboard event captured by the macOS viewer before translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacKeyInput {
    /// macOS virtual keycode (`kVK_*`).
    pub mac_keycode: u16,
    /// Key press, release, or auto-repeat transition.
    pub state: KeyState,
    /// Active modifier flags reported by macOS for this event.
    pub modifiers: ModifierFlags,
    /// Optional composed character string produced by the active macOS input source.
    pub characters: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTranslatedChord {
    target_evdev_code: u16,
    target_modifiers: ModifierFlags,
    synthetic_modifier_keys: Vec<u16>,
}

/// Stateful macOS-to-Linux keyboard translator supporting physical 1:1 mode, smart shortcut and
/// Polish diacritic auto-translation, and custom user shortcut overrides.
#[derive(Debug, Clone)]
pub struct InputTranslator {
    mode: KeyMappingMode,
    held_remote_modifiers: BTreeSet<u16>,
    suppressed_releases: BTreeSet<u16>,
    active_super_chords: BTreeMap<u16, ActiveTranslatedChord>,
    active_custom_chords: BTreeMap<u16, ActiveTranslatedChord>,
    pending_super_key: Option<u16>,
    consumed_super_keys: BTreeSet<u16>,
}

impl InputTranslator {
    /// Creates a new [`InputTranslator`] operating in `mode`.
    #[must_use]
    pub fn new(mode: KeyMappingMode) -> Self {
        Self {
            mode,
            held_remote_modifiers: BTreeSet::new(),
            suppressed_releases: BTreeSet::new(),
            active_super_chords: BTreeMap::new(),
            active_custom_chords: BTreeMap::new(),
            pending_super_key: None,
            consumed_super_keys: BTreeSet::new(),
        }
    }

    /// Returns the active [`KeyMappingMode`].
    #[must_use]
    pub fn mode(&self) -> &KeyMappingMode {
        &self.mode
    }

    /// Clears all tracked modifier and deferred chord state (e.g. on focus loss or `ReleaseAll`).
    pub fn reset(&mut self) {
        self.held_remote_modifiers.clear();
        self.suppressed_releases.clear();
        self.active_super_chords.clear();
        self.active_custom_chords.clear();
        self.pending_super_key = None;
        self.consumed_super_keys.clear();
    }

    /// Translates a single [`MacKeyInput`] into zero or more remote [`InputEventPayload`] events.
    pub fn translate_key(&mut self, input: &MacKeyInput) -> Vec<InputEventPayload> {
        match &self.mode {
            KeyMappingMode::Physical => self.translate_physical(input),
            KeyMappingMode::AutoTranslate => self.translate_auto(input),
            KeyMappingMode::Custom(_) => self.translate_custom(input),
        }
    }

    fn translate_physical(&mut self, input: &MacKeyInput) -> Vec<InputEventPayload> {
        if let Some(evdev_code) = mac_keycode_to_evdev(input.mac_keycode) {
            self.record_remote_modifier(evdev_code, input.state);
            return vec![InputEventPayload::KeyEvent {
                evdev_code,
                state: input.state,
                modifiers: input.modifiers,
            }];
        }

        if input.state != KeyState::Released {
            if let Some(text) = &input.characters {
                if !text.is_empty() {
                    return vec![InputEventPayload::UnicodeText { text: text.clone() }];
                }
            }
        }
        Vec::new()
    }

    fn translate_custom(&mut self, input: &MacKeyInput) -> Vec<InputEventPayload> {
        if input.state == KeyState::Released {
            if let Some(chord) = self.active_custom_chords.remove(&input.mac_keycode) {
                return self.finish_translated_chord(chord);
            }
        }

        let matched_rule = if let KeyMappingMode::Custom(rules) = &self.mode {
            rules
                .iter()
                .find(|rule| {
                    rule.source_mac_keycode == input.mac_keycode
                        && rule.source_modifiers == input.modifiers
                })
                .cloned()
        } else {
            None
        };

        if let Some(rule) = matched_rule {
            return match input.state {
                KeyState::Pressed => {
                    if let Some(pending) = self.pending_super_key.take() {
                        if !rule.target_modifiers.contains(ModifierFlags::SUPER) {
                            self.consumed_super_keys.insert(pending);
                        } else {
                            self.held_remote_modifiers.insert(pending);
                        }
                    }
                    let mut out = self.release_held_modifiers_not_in(rule.target_modifiers);
                    let mut synthetic = Vec::new();
                    for mod_key in modifier_flag_evdev_keys(rule.target_modifiers) {
                        if !self.held_remote_modifiers.contains(&mod_key) {
                            self.held_remote_modifiers.insert(mod_key);
                            synthetic.push(mod_key);
                            out.push(InputEventPayload::KeyEvent {
                                evdev_code: mod_key,
                                state: KeyState::Pressed,
                                modifiers: rule.target_modifiers,
                            });
                        }
                    }
                    out.push(InputEventPayload::KeyEvent {
                        evdev_code: rule.target_evdev_code,
                        state: KeyState::Pressed,
                        modifiers: rule.target_modifiers,
                    });
                    self.active_custom_chords.insert(
                        input.mac_keycode,
                        ActiveTranslatedChord {
                            target_evdev_code: rule.target_evdev_code,
                            target_modifiers: rule.target_modifiers,
                            synthetic_modifier_keys: synthetic,
                        },
                    );
                    out
                }
                KeyState::Repeat => vec![InputEventPayload::KeyEvent {
                    evdev_code: rule.target_evdev_code,
                    state: KeyState::Repeat,
                    modifiers: rule.target_modifiers,
                }],
                KeyState::Released => self.finish_translated_chord(ActiveTranslatedChord {
                    target_evdev_code: rule.target_evdev_code,
                    target_modifiers: rule.target_modifiers,
                    synthetic_modifier_keys: Vec::new(),
                }),
            };
        }

        self.translate_auto(input)
    }

    fn translate_auto(&mut self, input: &MacKeyInput) -> Vec<InputEventPayload> {
        if input.state == KeyState::Released {
            if self.suppressed_releases.remove(&input.mac_keycode) {
                return Vec::new();
            }
            if let Some(chord) = self.active_super_chords.remove(&input.mac_keycode) {
                return self.finish_translated_chord(chord);
            }
        }

        // 0. Defer Command (Super) presses in AutoTranslate/Custom so Cmd+<key> shortcuts
        // never emit a bare Super tap that triggers GNOME Activities Overview on Ubuntu.
        if matches!(input.mac_keycode, mac::VK_COMMAND | mac::VK_RIGHT_COMMAND) {
            if let Some(evdev_code) = mac_keycode_to_evdev(input.mac_keycode) {
                match input.state {
                    KeyState::Pressed => {
                        if !self.held_remote_modifiers.contains(&evdev_code) {
                            self.pending_super_key = Some(evdev_code);
                        }
                        return Vec::new();
                    }
                    KeyState::Repeat => {
                        return Vec::new();
                    }
                    KeyState::Released => {
                        if self.consumed_super_keys.remove(&evdev_code) {
                            return Vec::new();
                        }
                        if self.pending_super_key == Some(evdev_code) {
                            self.pending_super_key = None;
                            // Standalone Command tap -> emit clean Super tap for GNOME Overview.
                            return vec![
                                InputEventPayload::KeyEvent {
                                    evdev_code,
                                    state: KeyState::Pressed,
                                    modifiers: ModifierFlags::SUPER,
                                },
                                InputEventPayload::KeyEvent {
                                    evdev_code,
                                    state: KeyState::Released,
                                    modifiers: ModifierFlags::empty(),
                                },
                            ];
                        }
                        if self.held_remote_modifiers.remove(&evdev_code) {
                            return vec![InputEventPayload::KeyEvent {
                                evdev_code,
                                state: KeyState::Released,
                                modifiers: input.modifiers,
                            }];
                        }
                        return Vec::new();
                    }
                }
            }
        }

        // 1. Polish diacritics (from macOS composed characters or AltGr + base key).
        if let Some(polish_text) = self.detect_polish_text(input) {
            if input.state == KeyState::Released {
                return Vec::new();
            }
            self.suppressed_releases.insert(input.mac_keycode);
            let mut out = self.release_held_alt_and_super_modifiers();
            out.push(InputEventPayload::UnicodeText { text: polish_text });
            return out;
        }

        // 2. Standard macOS Command shortcuts -> Linux Ctrl shortcuts (preserving terminal Ctrl).
        let is_cmd_only_shortcut = input.modifiers.contains(ModifierFlags::SUPER)
            && !input.modifiers.contains(ModifierFlags::CTRL)
            && !input.modifiers.contains(ModifierFlags::ALT)
            && !input.modifiers.contains(ModifierFlags::ALT_GR)
            && is_standard_mac_cmd_shortcut_key(input.mac_keycode);

        if is_cmd_only_shortcut {
            if let Some(evdev_code) = mac_keycode_to_evdev(input.mac_keycode) {
                let target_modifiers = remove_modifier(input.modifiers, ModifierFlags::SUPER)
                    .union(ModifierFlags::CTRL);
                return match input.state {
                    KeyState::Pressed => {
                        if let Some(pending) = self.pending_super_key.take() {
                            self.consumed_super_keys.insert(pending);
                        }
                        let mut out = self.release_held_super_modifiers();
                        let mut synthetic = Vec::new();
                        if !self.held_remote_modifiers.contains(&evdev::KEY_LEFTCTRL) {
                            self.held_remote_modifiers.insert(evdev::KEY_LEFTCTRL);
                            synthetic.push(evdev::KEY_LEFTCTRL);
                            out.push(InputEventPayload::KeyEvent {
                                evdev_code: evdev::KEY_LEFTCTRL,
                                state: KeyState::Pressed,
                                modifiers: ModifierFlags::CTRL,
                            });
                        }
                        out.push(InputEventPayload::KeyEvent {
                            evdev_code,
                            state: KeyState::Pressed,
                            modifiers: target_modifiers,
                        });
                        self.active_super_chords.insert(
                            input.mac_keycode,
                            ActiveTranslatedChord {
                                target_evdev_code: evdev_code,
                                target_modifiers,
                                synthetic_modifier_keys: synthetic,
                            },
                        );
                        out
                    }
                    KeyState::Repeat => vec![InputEventPayload::KeyEvent {
                        evdev_code,
                        state: KeyState::Repeat,
                        modifiers: target_modifiers,
                    }],
                    KeyState::Released => self.finish_translated_chord(ActiveTranslatedChord {
                        target_evdev_code: evdev_code,
                        target_modifiers,
                        synthetic_modifier_keys: Vec::new(),
                    }),
                };
            }
        }

        // 3. Regular physical forwarding (including unmodified terminal Ctrl+C/D/Z/R/L/A/E/U/K/W).
        if let Some(evdev_code) = mac_keycode_to_evdev(input.mac_keycode) {
            // Avoid emitting an orphan modifier release if we already released that modifier
            // while translating a Polish diacritic or Cmd->Ctrl shortcut.
            if input.state == KeyState::Released
                && is_modifier_evdev(evdev_code)
                && !self.held_remote_modifiers.contains(&evdev_code)
            {
                return Vec::new();
            }
            let mut out = Vec::new();
            // If a deferred Command key is held alongside a non-translated key, flush Super down now.
            if input.state == KeyState::Pressed
                && input.modifiers.contains(ModifierFlags::SUPER)
                && !is_modifier_evdev(evdev_code)
            {
                if let Some(pending) = self.pending_super_key.take() {
                    self.held_remote_modifiers.insert(pending);
                    out.push(InputEventPayload::KeyEvent {
                        evdev_code: pending,
                        state: KeyState::Pressed,
                        modifiers: ModifierFlags::SUPER,
                    });
                }
            }
            self.record_remote_modifier(evdev_code, input.state);
            out.push(InputEventPayload::KeyEvent {
                evdev_code,
                state: input.state,
                modifiers: input.modifiers,
            });
            return out;
        }

        if input.state != KeyState::Released {
            if let Some(text) = &input.characters {
                if !text.is_empty() {
                    return vec![InputEventPayload::UnicodeText { text: text.clone() }];
                }
            }
        }
        Vec::new()
    }

    fn detect_polish_text(&self, input: &MacKeyInput) -> Option<String> {
        if input.modifiers.contains(ModifierFlags::CTRL)
            || input.modifiers.contains(ModifierFlags::SUPER)
        {
            return None;
        }

        if let Some(text) = &input.characters {
            if text.chars().any(is_polish_diacritic) {
                return Some(text.clone());
            }
        }

        // Fallback synthesis only for Right Option (AltGr) so Left Option (Alt) terminal/Emacs
        // shortcuts (Alt+A/C/E/L/N/O/S/X/Z) are never hijacked when `characters` has no Polish letter.
        if input.modifiers.contains(ModifierFlags::ALT_GR) {
            if let Some(base) = mac_keycode_polish_base_ascii(input.mac_keycode) {
                let shift = input.modifiers.contains(ModifierFlags::SHIFT);
                if let Some(ch) = polish_char_from_option(base, shift) {
                    return Some(ch.to_string());
                }
            }
        }

        None
    }

    fn record_remote_modifier(&mut self, evdev_code: u16, state: KeyState) {
        if !is_modifier_evdev(evdev_code) {
            return;
        }
        match state {
            KeyState::Pressed | KeyState::Repeat => {
                self.held_remote_modifiers.insert(evdev_code);
            }
            KeyState::Released => {
                self.held_remote_modifiers.remove(&evdev_code);
            }
        }
    }

    fn release_held_super_modifiers(&mut self) -> Vec<InputEventPayload> {
        self.release_specific_held_modifiers(&[evdev::KEY_LEFTMETA, evdev::KEY_RIGHTMETA])
    }

    fn release_held_alt_and_super_modifiers(&mut self) -> Vec<InputEventPayload> {
        self.release_specific_held_modifiers(&[
            evdev::KEY_LEFTALT,
            evdev::KEY_RIGHTALT,
            evdev::KEY_LEFTMETA,
            evdev::KEY_RIGHTMETA,
        ])
    }

    fn release_held_modifiers_not_in(
        &mut self,
        keep_flags: ModifierFlags,
    ) -> Vec<InputEventPayload> {
        let keep_keys = modifier_flag_evdev_keys(keep_flags);
        let to_release: Vec<u16> = self
            .held_remote_modifiers
            .iter()
            .copied()
            .filter(|code| !keep_keys.contains(code))
            .collect();
        self.release_specific_held_modifiers(&to_release)
    }

    fn release_specific_held_modifiers(&mut self, codes: &[u16]) -> Vec<InputEventPayload> {
        let mut out = Vec::new();
        for &code in codes {
            if self.held_remote_modifiers.remove(&code) {
                out.push(InputEventPayload::KeyEvent {
                    evdev_code: code,
                    state: KeyState::Released,
                    modifiers: ModifierFlags::empty(),
                });
            }
        }
        out
    }

    fn finish_translated_chord(&mut self, chord: ActiveTranslatedChord) -> Vec<InputEventPayload> {
        let mut out = Vec::with_capacity(1 + chord.synthetic_modifier_keys.len());
        out.push(InputEventPayload::KeyEvent {
            evdev_code: chord.target_evdev_code,
            state: KeyState::Released,
            modifiers: chord.target_modifiers,
        });
        for mod_key in chord.synthetic_modifier_keys.into_iter().rev() {
            self.held_remote_modifiers.remove(&mod_key);
            out.push(InputEventPayload::KeyEvent {
                evdev_code: mod_key,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            });
        }
        out
    }
}

/// Raw Linux keyboard event captured by a Linux/Ubuntu viewer before translation to a macOS host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxKeyInput {
    /// Linux `input-event-codes.h` evdev keycode (`KEY_*`), or `0` for pure composed Unicode text.
    pub evdev_code: u16,
    /// Key press, release, or auto-repeat transition.
    pub state: KeyState,
    /// Active modifier flags reported by Linux for this event.
    pub modifiers: ModifierFlags,
    /// Optional composed UTF-8 text produced by the active Linux keyboard layout / IME.
    pub characters: Option<String>,
}

/// A user-defined remapping from a Linux modifier+evdev chord to a target wire evdev chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxCustomShortcutRule {
    /// Required Linux modifier flags for the rule to match.
    pub source_modifiers: ModifierFlags,
    /// Source Linux evdev keycode (`KEY_*`).
    pub source_evdev_code: u16,
    /// Target wire modifier flags emitted with the remapped key (`SUPER` maps to macOS Command).
    pub target_modifiers: ModifierFlags,
    /// Target wire Linux evdev keycode emitted for the macOS host.
    pub target_evdev_code: u16,
}

/// Strategy used by [`LinuxToMacInputTranslator`] when converting Linux keyboard events for a
/// macOS host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LinuxKeyMappingMode {
    /// Forward every Linux evdev key event 1:1 (emitting [`InputEventPayload::UnicodeText`] only
    /// when `evdev_code == 0` with non-empty composed characters).
    Physical,
    /// Automatically translate Polish diacritics to [`InputEventPayload::UnicodeText`] and
    /// standard Linux desktop `Ctrl+<key>` shortcuts to macOS `Command+<key>` (`SUPER`) while
    /// preserving terminal `Ctrl+D/E/U/K/B/G/H/J/O`, `Ctrl+Alt+<key>`, and `Super+<key>` chords.
    #[default]
    AutoTranslate,
    /// Apply custom user-defined [`LinuxCustomShortcutRule`] overrides first, falling back to
    /// [`Self::AutoTranslate`] for unmatched keys.
    Custom(Vec<LinuxCustomShortcutRule>),
}

/// Stateful Linux-to-macOS keyboard translator supporting physical 1:1 mode, smart desktop
/// shortcut (`Ctrl` -> `Command`) and Polish diacritic auto-translation, and custom shortcut
/// overrides.
#[derive(Debug, Clone)]
pub struct LinuxToMacInputTranslator {
    mode: LinuxKeyMappingMode,
    held_remote_modifiers: BTreeSet<u16>,
    suppressed_releases: BTreeSet<u16>,
    active_ctrl_chords: BTreeMap<u16, ActiveTranslatedChord>,
    active_custom_chords: BTreeMap<u16, ActiveTranslatedChord>,
}

impl LinuxToMacInputTranslator {
    /// Creates a new [`LinuxToMacInputTranslator`] operating in `mode`.
    #[must_use]
    pub fn new(mode: LinuxKeyMappingMode) -> Self {
        Self {
            mode,
            held_remote_modifiers: BTreeSet::new(),
            suppressed_releases: BTreeSet::new(),
            active_ctrl_chords: BTreeMap::new(),
            active_custom_chords: BTreeMap::new(),
        }
    }

    /// Returns the active [`LinuxKeyMappingMode`].
    #[must_use]
    pub fn mode(&self) -> &LinuxKeyMappingMode {
        &self.mode
    }

    /// Clears all tracked held modifiers, suppressed releases, and active translated chords.
    pub fn reset(&mut self) {
        self.held_remote_modifiers.clear();
        self.suppressed_releases.clear();
        self.active_ctrl_chords.clear();
        self.active_custom_chords.clear();
    }

    /// Translates a single [`LinuxKeyInput`] into zero or more remote [`InputEventPayload`] events.
    pub fn translate_key(&mut self, input: &LinuxKeyInput) -> Vec<InputEventPayload> {
        match &self.mode {
            LinuxKeyMappingMode::Physical => self.translate_physical(input),
            LinuxKeyMappingMode::AutoTranslate => self.translate_auto(input),
            LinuxKeyMappingMode::Custom(_) => self.translate_custom(input),
        }
    }

    fn translate_physical(&mut self, input: &LinuxKeyInput) -> Vec<InputEventPayload> {
        if input.evdev_code != 0 {
            self.record_remote_modifier(input.evdev_code, input.state);
            return vec![InputEventPayload::KeyEvent {
                evdev_code: input.evdev_code,
                state: input.state,
                modifiers: input.modifiers,
            }];
        }

        if input.state != KeyState::Released {
            if let Some(text) = &input.characters {
                if !text.is_empty() {
                    return vec![InputEventPayload::UnicodeText { text: text.clone() }];
                }
            }
        }
        Vec::new()
    }

    fn translate_custom(&mut self, input: &LinuxKeyInput) -> Vec<InputEventPayload> {
        if input.state == KeyState::Released {
            if let Some(chord) = self.active_custom_chords.remove(&input.evdev_code) {
                return self.finish_translated_chord(chord);
            }
        }

        let matched_rule = if let LinuxKeyMappingMode::Custom(rules) = &self.mode {
            rules
                .iter()
                .find(|rule| {
                    rule.source_evdev_code == input.evdev_code
                        && rule.source_modifiers == input.modifiers
                })
                .cloned()
        } else {
            None
        };

        if let Some(rule) = matched_rule {
            return match input.state {
                KeyState::Pressed => {
                    let mut out = self.release_held_modifiers_not_in(rule.target_modifiers);
                    let mut synthetic = Vec::new();
                    for mod_key in modifier_flag_evdev_keys(rule.target_modifiers) {
                        if !self.held_remote_modifiers.contains(&mod_key) {
                            self.held_remote_modifiers.insert(mod_key);
                            synthetic.push(mod_key);
                            out.push(InputEventPayload::KeyEvent {
                                evdev_code: mod_key,
                                state: KeyState::Pressed,
                                modifiers: rule.target_modifiers,
                            });
                        }
                    }
                    out.push(InputEventPayload::KeyEvent {
                        evdev_code: rule.target_evdev_code,
                        state: KeyState::Pressed,
                        modifiers: rule.target_modifiers,
                    });
                    self.active_custom_chords.insert(
                        input.evdev_code,
                        ActiveTranslatedChord {
                            target_evdev_code: rule.target_evdev_code,
                            target_modifiers: rule.target_modifiers,
                            synthetic_modifier_keys: synthetic,
                        },
                    );
                    out
                }
                KeyState::Repeat => vec![InputEventPayload::KeyEvent {
                    evdev_code: rule.target_evdev_code,
                    state: KeyState::Repeat,
                    modifiers: rule.target_modifiers,
                }],
                KeyState::Released => self.finish_translated_chord(ActiveTranslatedChord {
                    target_evdev_code: rule.target_evdev_code,
                    target_modifiers: rule.target_modifiers,
                    synthetic_modifier_keys: Vec::new(),
                }),
            };
        }

        self.translate_auto(input)
    }

    fn translate_auto(&mut self, input: &LinuxKeyInput) -> Vec<InputEventPayload> {
        if input.state == KeyState::Released {
            if self.suppressed_releases.remove(&input.evdev_code) {
                return Vec::new();
            }
            if let Some(chord) = self.active_ctrl_chords.remove(&input.evdev_code) {
                return self.finish_translated_chord(chord);
            }
        }

        // 1. Polish diacritics (from composed characters or AltGr + base key).
        if let Some(polish_text) = self.detect_polish_text(input) {
            if input.state == KeyState::Released {
                return Vec::new();
            }
            if input.evdev_code != 0 {
                self.suppressed_releases.insert(input.evdev_code);
            }
            let mut out = self.release_held_alt_and_super_modifiers();
            out.push(InputEventPayload::UnicodeText { text: polish_text });
            return out;
        }

        // 2. Standard Linux desktop Ctrl shortcuts -> macOS Command (SUPER), preserving Shift and
        // leaving terminal Ctrl+D/E/U/K/B/G/H/J/O, Ctrl+Alt+<key>, and Super+<key> untouched.
        let is_ctrl_only_shortcut = input.modifiers.contains(ModifierFlags::CTRL)
            && !input.modifiers.contains(ModifierFlags::ALT)
            && !input.modifiers.contains(ModifierFlags::ALT_GR)
            && !input.modifiers.contains(ModifierFlags::SUPER)
            && is_standard_linux_ctrl_shortcut_key(input.evdev_code);

        if is_ctrl_only_shortcut {
            let target_modifiers =
                remove_modifier(input.modifiers, ModifierFlags::CTRL).union(ModifierFlags::SUPER);
            return match input.state {
                KeyState::Pressed => {
                    let mut out = self.release_held_ctrl_modifiers();
                    let mut synthetic = Vec::new();
                    if !self.held_remote_modifiers.contains(&evdev::KEY_LEFTMETA) {
                        self.held_remote_modifiers.insert(evdev::KEY_LEFTMETA);
                        synthetic.push(evdev::KEY_LEFTMETA);
                        out.push(InputEventPayload::KeyEvent {
                            evdev_code: evdev::KEY_LEFTMETA,
                            state: KeyState::Pressed,
                            modifiers: ModifierFlags::SUPER,
                        });
                    }
                    out.push(InputEventPayload::KeyEvent {
                        evdev_code: input.evdev_code,
                        state: KeyState::Pressed,
                        modifiers: target_modifiers,
                    });
                    self.active_ctrl_chords.insert(
                        input.evdev_code,
                        ActiveTranslatedChord {
                            target_evdev_code: input.evdev_code,
                            target_modifiers,
                            synthetic_modifier_keys: synthetic,
                        },
                    );
                    out
                }
                KeyState::Repeat => vec![InputEventPayload::KeyEvent {
                    evdev_code: input.evdev_code,
                    state: KeyState::Repeat,
                    modifiers: target_modifiers,
                }],
                KeyState::Released => self.finish_translated_chord(ActiveTranslatedChord {
                    target_evdev_code: input.evdev_code,
                    target_modifiers,
                    synthetic_modifier_keys: Vec::new(),
                }),
            };
        }

        // 3. Regular physical forwarding (including terminal Ctrl chords and Super chords).
        if input.evdev_code != 0 {
            if input.state == KeyState::Released
                && is_modifier_evdev(input.evdev_code)
                && !self.held_remote_modifiers.contains(&input.evdev_code)
            {
                return Vec::new();
            }
            self.record_remote_modifier(input.evdev_code, input.state);
            return vec![InputEventPayload::KeyEvent {
                evdev_code: input.evdev_code,
                state: input.state,
                modifiers: input.modifiers,
            }];
        }

        if input.state != KeyState::Released {
            if let Some(text) = &input.characters {
                if !text.is_empty() {
                    return vec![InputEventPayload::UnicodeText { text: text.clone() }];
                }
            }
        }
        Vec::new()
    }

    fn detect_polish_text(&self, input: &LinuxKeyInput) -> Option<String> {
        if input.modifiers.contains(ModifierFlags::CTRL)
            || input.modifiers.contains(ModifierFlags::SUPER)
        {
            return None;
        }

        if let Some(text) = &input.characters {
            if text.chars().any(is_polish_diacritic) {
                return Some(text.clone());
            }
        }

        if input.modifiers.contains(ModifierFlags::ALT_GR) {
            if let Some(base) = evdev_polish_base_ascii(input.evdev_code) {
                let shift = input.modifiers.contains(ModifierFlags::SHIFT);
                if let Some(ch) = polish_char_from_option(base, shift) {
                    return Some(ch.to_string());
                }
            }
        }

        None
    }

    fn record_remote_modifier(&mut self, evdev_code: u16, state: KeyState) {
        if !is_modifier_evdev(evdev_code) {
            return;
        }
        match state {
            KeyState::Pressed | KeyState::Repeat => {
                self.held_remote_modifiers.insert(evdev_code);
            }
            KeyState::Released => {
                self.held_remote_modifiers.remove(&evdev_code);
            }
        }
    }

    fn release_held_ctrl_modifiers(&mut self) -> Vec<InputEventPayload> {
        self.release_specific_held_modifiers(&[evdev::KEY_LEFTCTRL, evdev::KEY_RIGHTCTRL])
    }

    fn release_held_alt_and_super_modifiers(&mut self) -> Vec<InputEventPayload> {
        self.release_specific_held_modifiers(&[
            evdev::KEY_LEFTALT,
            evdev::KEY_RIGHTALT,
            evdev::KEY_LEFTMETA,
            evdev::KEY_RIGHTMETA,
        ])
    }

    fn release_held_modifiers_not_in(
        &mut self,
        keep_flags: ModifierFlags,
    ) -> Vec<InputEventPayload> {
        let keep_keys = modifier_flag_evdev_keys(keep_flags);
        let to_release: Vec<u16> = self
            .held_remote_modifiers
            .iter()
            .copied()
            .filter(|code| !keep_keys.contains(code))
            .collect();
        self.release_specific_held_modifiers(&to_release)
    }

    fn release_specific_held_modifiers(&mut self, codes: &[u16]) -> Vec<InputEventPayload> {
        let mut out = Vec::new();
        for &code in codes {
            if self.held_remote_modifiers.remove(&code) {
                out.push(InputEventPayload::KeyEvent {
                    evdev_code: code,
                    state: KeyState::Released,
                    modifiers: ModifierFlags::empty(),
                });
            }
        }
        out
    }

    fn finish_translated_chord(&mut self, chord: ActiveTranslatedChord) -> Vec<InputEventPayload> {
        let mut out = Vec::with_capacity(1 + chord.synthetic_modifier_keys.len());
        out.push(InputEventPayload::KeyEvent {
            evdev_code: chord.target_evdev_code,
            state: KeyState::Released,
            modifiers: chord.target_modifiers,
        });
        for mod_key in chord.synthetic_modifier_keys.into_iter().rev() {
            self.held_remote_modifiers.remove(&mod_key);
            out.push(InputEventPayload::KeyEvent {
                evdev_code: mod_key,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            });
        }
        out
    }
}

/// Quickmote client-side local shortcut actions intercepted before forwarding to the remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LocalShortcutAction {
    /// Reconnect to the most recent remote host session.
    ReconnectLast,
    /// Cycle or switch the active remote monitor.
    SwitchMonitor,
    /// Toggle viewer fullscreen presentation.
    ToggleFullscreen,
    /// Release grabbed keyboard focus back to macOS without ending the session.
    ReleaseKeyboardCapture,
    /// Toggle the on-screen diagnostics HUD overlay.
    ToggleDiagnostics,
    /// Disconnect and end the active remote session.
    EndSession,
}

impl LocalShortcutAction {
    /// Ordered list of all supported [`LocalShortcutAction`] variants.
    pub const ALL: [Self; 6] = [
        Self::ReconnectLast,
        Self::SwitchMonitor,
        Self::ToggleFullscreen,
        Self::ReleaseKeyboardCapture,
        Self::ToggleDiagnostics,
        Self::EndSession,
    ];

    /// Returns a canonical lowercase identifier for logging and configuration files.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReconnectLast => "reconnect_last",
            Self::SwitchMonitor => "switch_monitor",
            Self::ToggleFullscreen => "toggle_fullscreen",
            Self::ReleaseKeyboardCapture => "release_keyboard_capture",
            Self::ToggleDiagnostics => "toggle_diagnostics",
            Self::EndSession => "end_session",
        }
    }
}

/// Modifier and macOS virtual keycode binding assigned to a [`LocalShortcutAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalShortcutBinding {
    /// Modifier flags required to trigger the shortcut.
    pub modifiers: ModifierFlags,
    /// macOS virtual keycode (`kVK_*`) required to trigger the shortcut.
    pub mac_keycode: u16,
}

/// Customizable table of Quickmote local viewer shortcuts.
///
/// Default bindings use `Ctrl+Alt+<key>` chords (`R`, `M`, `F`, `Esc`, `D`, `Q`) to avoid
/// colliding with macOS system shortcuts, Linux terminal control chords, and common editor
/// bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalShortcutConfig {
    bindings: BTreeMap<LocalShortcutAction, LocalShortcutBinding>,
}

impl Default for LocalShortcutConfig {
    fn default() -> Self {
        let ctrl_alt = ModifierFlags::CTRL.union(ModifierFlags::ALT);
        let mut bindings = BTreeMap::new();
        bindings.insert(
            LocalShortcutAction::ReconnectLast,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ANSI_R,
            },
        );
        bindings.insert(
            LocalShortcutAction::SwitchMonitor,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ANSI_M,
            },
        );
        bindings.insert(
            LocalShortcutAction::ToggleFullscreen,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ANSI_F,
            },
        );
        bindings.insert(
            LocalShortcutAction::ReleaseKeyboardCapture,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ESCAPE,
            },
        );
        bindings.insert(
            LocalShortcutAction::ToggleDiagnostics,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ANSI_D,
            },
        );
        bindings.insert(
            LocalShortcutAction::EndSession,
            LocalShortcutBinding {
                modifiers: ctrl_alt,
                mac_keycode: mac::VK_ANSI_Q,
            },
        );
        Self { bindings }
    }
}

impl LocalShortcutConfig {
    /// Creates a [`LocalShortcutConfig`] populated with Quickmote's default non-conflicting
    /// `Ctrl+Alt` bindings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Assigns or replaces the shortcut binding for `action`.
    pub fn set_binding(&mut self, action: LocalShortcutAction, binding: LocalShortcutBinding) {
        self.bindings.insert(action, binding);
    }

    /// Returns the currently configured [`LocalShortcutBinding`] for `action`, if present.
    #[must_use]
    pub fn binding_for(&self, action: LocalShortcutAction) -> Option<LocalShortcutBinding> {
        self.bindings.get(&action).copied()
    }

    /// Matches a macOS modifier+keycode event against configured local shortcuts.
    #[must_use]
    pub fn match_event(
        &self,
        modifiers: ModifierFlags,
        mac_keycode: u16,
    ) -> Option<LocalShortcutAction> {
        let target = LocalShortcutBinding {
            modifiers,
            mac_keycode,
        };
        self.bindings
            .iter()
            .find_map(|(&action, &binding)| (binding == target).then_some(action))
    }

    /// Returns `true` if two or more distinct actions share the exact same shortcut binding.
    #[must_use]
    pub fn has_conflicts(&self) -> bool {
        let mut seen = Vec::with_capacity(self.bindings.len());
        for &binding in self.bindings.values() {
            if seen.contains(&binding) {
                return true;
            }
            seen.push(binding);
        }
        false
    }
}
