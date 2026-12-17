use quickmote_input::{
    evdev, evdev_to_mac_keycode, mac, mac_keycode_to_evdev, LinuxCustomShortcutRule, LinuxKeyInput,
    LinuxKeyMappingMode, LinuxToMacInputTranslator,
};
use quickmote_protocol::{InputEventPayload, KeyState, ModifierFlags};

#[test]
fn evdev_to_mac_keycode_covers_letters_digits_and_punctuation() {
    let expected = [
        (evdev::KEY_A, mac::VK_ANSI_A),
        (evdev::KEY_B, mac::VK_ANSI_B),
        (evdev::KEY_C, mac::VK_ANSI_C),
        (evdev::KEY_D, mac::VK_ANSI_D),
        (evdev::KEY_E, mac::VK_ANSI_E),
        (evdev::KEY_F, mac::VK_ANSI_F),
        (evdev::KEY_G, mac::VK_ANSI_G),
        (evdev::KEY_H, mac::VK_ANSI_H),
        (evdev::KEY_I, mac::VK_ANSI_I),
        (evdev::KEY_J, mac::VK_ANSI_J),
        (evdev::KEY_K, mac::VK_ANSI_K),
        (evdev::KEY_L, mac::VK_ANSI_L),
        (evdev::KEY_M, mac::VK_ANSI_M),
        (evdev::KEY_N, mac::VK_ANSI_N),
        (evdev::KEY_O, mac::VK_ANSI_O),
        (evdev::KEY_P, mac::VK_ANSI_P),
        (evdev::KEY_Q, mac::VK_ANSI_Q),
        (evdev::KEY_R, mac::VK_ANSI_R),
        (evdev::KEY_S, mac::VK_ANSI_S),
        (evdev::KEY_T, mac::VK_ANSI_T),
        (evdev::KEY_U, mac::VK_ANSI_U),
        (evdev::KEY_V, mac::VK_ANSI_V),
        (evdev::KEY_W, mac::VK_ANSI_W),
        (evdev::KEY_X, mac::VK_ANSI_X),
        (evdev::KEY_Y, mac::VK_ANSI_Y),
        (evdev::KEY_Z, mac::VK_ANSI_Z),
        (evdev::KEY_0, mac::VK_ANSI_0),
        (evdev::KEY_1, mac::VK_ANSI_1),
        (evdev::KEY_2, mac::VK_ANSI_2),
        (evdev::KEY_3, mac::VK_ANSI_3),
        (evdev::KEY_4, mac::VK_ANSI_4),
        (evdev::KEY_5, mac::VK_ANSI_5),
        (evdev::KEY_6, mac::VK_ANSI_6),
        (evdev::KEY_7, mac::VK_ANSI_7),
        (evdev::KEY_8, mac::VK_ANSI_8),
        (evdev::KEY_9, mac::VK_ANSI_9),
        (evdev::KEY_MINUS, mac::VK_ANSI_MINUS),
        (evdev::KEY_EQUAL, mac::VK_ANSI_EQUAL),
        (evdev::KEY_LEFTBRACE, mac::VK_ANSI_LEFT_BRACKET),
        (evdev::KEY_RIGHTBRACE, mac::VK_ANSI_RIGHT_BRACKET),
        (evdev::KEY_SEMICOLON, mac::VK_ANSI_SEMICOLON),
        (evdev::KEY_APOSTROPHE, mac::VK_ANSI_QUOTE),
        (evdev::KEY_GRAVE, mac::VK_ANSI_GRAVE),
        (evdev::KEY_BACKSLASH, mac::VK_ANSI_BACKSLASH),
        (evdev::KEY_COMMA, mac::VK_ANSI_COMMA),
        (evdev::KEY_DOT, mac::VK_ANSI_PERIOD),
        (evdev::KEY_SLASH, mac::VK_ANSI_SLASH),
    ];
    for (linux_code, mac_code) in expected {
        assert_eq!(evdev_to_mac_keycode(linux_code), Some(mac_code));
    }
}

#[test]
fn evdev_to_mac_keycode_covers_navigation_function_and_modifier_keys() {
    let expected = [
        (evdev::KEY_ENTER, mac::VK_RETURN),
        (evdev::KEY_TAB, mac::VK_TAB),
        (evdev::KEY_SPACE, mac::VK_SPACE),
        (evdev::KEY_BACKSPACE, mac::VK_DELETE),
        (evdev::KEY_DELETE, mac::VK_FORWARD_DELETE),
        (evdev::KEY_ESC, mac::VK_ESCAPE),
        (evdev::KEY_CAPSLOCK, mac::VK_CAPS_LOCK),
        (evdev::KEY_HOME, mac::VK_HOME),
        (evdev::KEY_END, mac::VK_END),
        (evdev::KEY_PAGEUP, mac::VK_PAGE_UP),
        (evdev::KEY_PAGEDOWN, mac::VK_PAGE_DOWN),
        (evdev::KEY_LEFT, mac::VK_LEFT_ARROW),
        (evdev::KEY_RIGHT, mac::VK_RIGHT_ARROW),
        (evdev::KEY_UP, mac::VK_UP_ARROW),
        (evdev::KEY_DOWN, mac::VK_DOWN_ARROW),
        (evdev::KEY_F1, mac::VK_F1),
        (evdev::KEY_F2, mac::VK_F2),
        (evdev::KEY_F3, mac::VK_F3),
        (evdev::KEY_F4, mac::VK_F4),
        (evdev::KEY_F5, mac::VK_F5),
        (evdev::KEY_F6, mac::VK_F6),
        (evdev::KEY_F7, mac::VK_F7),
        (evdev::KEY_F8, mac::VK_F8),
        (evdev::KEY_F9, mac::VK_F9),
        (evdev::KEY_F10, mac::VK_F10),
        (evdev::KEY_F11, mac::VK_F11),
        (evdev::KEY_F12, mac::VK_F12),
        (evdev::KEY_LEFTCTRL, mac::VK_CONTROL),
        (evdev::KEY_RIGHTCTRL, mac::VK_RIGHT_CONTROL),
        (evdev::KEY_LEFTSHIFT, mac::VK_SHIFT),
        (evdev::KEY_RIGHTSHIFT, mac::VK_RIGHT_SHIFT),
        (evdev::KEY_LEFTALT, mac::VK_OPTION),
        (evdev::KEY_RIGHTALT, mac::VK_RIGHT_OPTION),
        (evdev::KEY_LEFTMETA, mac::VK_COMMAND),
        (evdev::KEY_RIGHTMETA, mac::VK_RIGHT_COMMAND),
    ];
    for (linux_code, mac_code) in expected {
        assert_eq!(evdev_to_mac_keycode(linux_code), Some(mac_code));
    }
}

#[test]
fn evdev_to_mac_keycode_returns_none_for_unmapped_codes() {
    assert_eq!(evdev_to_mac_keycode(0), None);
    assert_eq!(evdev_to_mac_keycode(evdev::KEY_INSERT), None);
    assert_eq!(evdev_to_mac_keycode(999), None);
    assert_eq!(evdev_to_mac_keycode(u16::MAX), None);
}

#[test]
fn evdev_to_mac_keycode_is_exact_bijective_inverse_of_mac_keycode_to_evdev() {
    let mut mapped_count = 0usize;
    for mac_code in 0u16..=255 {
        if let Some(evdev_code) = mac_keycode_to_evdev(mac_code) {
            mapped_count += 1;
            assert_eq!(
                evdev_to_mac_keycode(evdev_code),
                Some(mac_code),
                "mac keycode 0x{mac_code:02X} -> evdev {evdev_code} did not round-trip"
            );
        }
    }
    assert_eq!(mapped_count, 82);

    let mut reverse_count = 0usize;
    for evdev_code in 0u16..=255 {
        if let Some(mac_code) = evdev_to_mac_keycode(evdev_code) {
            reverse_count += 1;
            assert_eq!(
                mac_keycode_to_evdev(mac_code),
                Some(evdev_code),
                "evdev {evdev_code} -> mac 0x{mac_code:02X} did not round-trip"
            );
        }
    }
    assert_eq!(reverse_count, mapped_count);
}

#[test]
fn linux_to_mac_physical_mode_forwards_one_to_one_and_handles_zero_evdev_unicode() {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::Physical);
    assert_eq!(translator.mode(), &LinuxKeyMappingMode::Physical);

    let ctrl_c = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: Some("c".to_owned()),
    });
    assert_eq!(
        ctrl_c,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
        }]
    );

    let composed_press = translator.translate_key(&LinuxKeyInput {
        evdev_code: 0,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::empty(),
        characters: Some("€".to_owned()),
    });
    assert_eq!(
        composed_press,
        vec![InputEventPayload::UnicodeText {
            text: "€".to_owned(),
        }]
    );

    let composed_repeat = translator.translate_key(&LinuxKeyInput {
        evdev_code: 0,
        state: KeyState::Repeat,
        modifiers: ModifierFlags::empty(),
        characters: Some("€".to_owned()),
    });
    assert_eq!(
        composed_repeat,
        vec![InputEventPayload::UnicodeText {
            text: "€".to_owned(),
        }]
    );

    let composed_release = translator.translate_key(&LinuxKeyInput {
        evdev_code: 0,
        state: KeyState::Released,
        modifiers: ModifierFlags::empty(),
        characters: Some("€".to_owned()),
    });
    assert!(composed_release.is_empty());

    let empty_zero = translator.translate_key(&LinuxKeyInput {
        evdev_code: 0,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::empty(),
        characters: Some(String::new()),
    });
    assert!(empty_zero.is_empty());
}

#[test]
fn linux_to_mac_auto_translate_default_emits_polish_diacritics_and_suppresses_release() {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::default());
    assert_eq!(translator.mode(), &LinuxKeyMappingMode::AutoTranslate);

    let all_18 = [
        (evdev::KEY_A, "ą", false),
        (evdev::KEY_C, "ć", false),
        (evdev::KEY_E, "ę", false),
        (evdev::KEY_L, "ł", false),
        (evdev::KEY_N, "ń", false),
        (evdev::KEY_O, "ó", false),
        (evdev::KEY_S, "ś", false),
        (evdev::KEY_X, "ź", false),
        (evdev::KEY_Z, "ż", false),
        (evdev::KEY_A, "Ą", true),
        (evdev::KEY_C, "Ć", true),
        (evdev::KEY_E, "Ę", true),
        (evdev::KEY_L, "Ł", true),
        (evdev::KEY_N, "Ń", true),
        (evdev::KEY_O, "Ó", true),
        (evdev::KEY_S, "Ś", true),
        (evdev::KEY_X, "Ź", true),
        (evdev::KEY_Z, "Ż", true),
    ];

    for (code, ch, shift) in all_18 {
        let mods = if shift {
            ModifierFlags::ALT_GR.union(ModifierFlags::SHIFT)
        } else {
            ModifierFlags::ALT_GR
        };

        let press = translator.translate_key(&LinuxKeyInput {
            evdev_code: code,
            state: KeyState::Pressed,
            modifiers: mods,
            characters: Some(ch.to_owned()),
        });
        assert_eq!(
            press,
            vec![InputEventPayload::UnicodeText {
                text: ch.to_owned(),
            }]
        );

        let repeat = translator.translate_key(&LinuxKeyInput {
            evdev_code: code,
            state: KeyState::Repeat,
            modifiers: mods,
            characters: Some(ch.to_owned()),
        });
        assert_eq!(
            repeat,
            vec![InputEventPayload::UnicodeText {
                text: ch.to_owned(),
            }]
        );

        let release = translator.translate_key(&LinuxKeyInput {
            evdev_code: code,
            state: KeyState::Released,
            modifiers: mods,
            characters: None,
        });
        assert!(
            release.is_empty(),
            "release for Polish diacritic '{ch}' must be suppressed"
        );
    }
}

#[test]
fn linux_to_mac_auto_translate_alt_gr_synthesizes_polish_without_characters_and_releases_held_alt_gr(
) {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);

    let alt_gr_down = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_RIGHTALT,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: None,
    });
    assert_eq!(
        alt_gr_down,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_RIGHTALT,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT_GR,
        }]
    );

    let l_press = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_L,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR.union(ModifierFlags::SHIFT),
        characters: None,
    });
    assert_eq!(
        l_press,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_RIGHTALT,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
            InputEventPayload::UnicodeText {
                text: "Ł".to_owned(),
            },
        ]
    );

    let l_release = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_L,
        state: KeyState::Released,
        modifiers: ModifierFlags::ALT_GR,
        characters: None,
    });
    assert!(l_release.is_empty());

    let alt_gr_up = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_RIGHTALT,
        state: KeyState::Released,
        modifiers: ModifierFlags::empty(),
        characters: None,
    });
    assert!(
        alt_gr_up.is_empty(),
        "already-released AltGr must not emit duplicate release"
    );

    // Left Alt without Polish characters must NOT be hijacked into Polish diacritics.
    let left_alt_a = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert_eq!(
        left_alt_a,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_A,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT,
        }]
    );
}

#[test]
fn linux_to_mac_auto_translate_maps_standard_ctrl_shortcuts_to_command_cleanly() {
    let standard_keys = [
        evdev::KEY_C,
        evdev::KEY_V,
        evdev::KEY_X,
        evdev::KEY_Z,
        evdev::KEY_A,
        evdev::KEY_S,
        evdev::KEY_F,
        evdev::KEY_W,
        evdev::KEY_T,
        evdev::KEY_L,
        evdev::KEY_N,
        evdev::KEY_P,
        evdev::KEY_R,
        evdev::KEY_Q,
    ];

    for key in standard_keys {
        let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);

        let ctrl_down = translator.translate_key(&LinuxKeyInput {
            evdev_code: evdev::KEY_LEFTCTRL,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            ctrl_down,
            vec![InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            }]
        );

        let key_down = translator.translate_key(&LinuxKeyInput {
            evdev_code: key,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            key_down,
            vec![
                InputEventPayload::KeyEvent {
                    evdev_code: evdev::KEY_LEFTCTRL,
                    state: KeyState::Released,
                    modifiers: ModifierFlags::empty(),
                },
                InputEventPayload::KeyEvent {
                    evdev_code: evdev::KEY_LEFTMETA,
                    state: KeyState::Pressed,
                    modifiers: ModifierFlags::SUPER,
                },
                InputEventPayload::KeyEvent {
                    evdev_code: key,
                    state: KeyState::Pressed,
                    modifiers: ModifierFlags::SUPER,
                },
            ]
        );

        let key_repeat = translator.translate_key(&LinuxKeyInput {
            evdev_code: key,
            state: KeyState::Repeat,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            key_repeat,
            vec![InputEventPayload::KeyEvent {
                evdev_code: key,
                state: KeyState::Repeat,
                modifiers: ModifierFlags::SUPER,
            }]
        );

        let key_up = translator.translate_key(&LinuxKeyInput {
            evdev_code: key,
            state: KeyState::Released,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            key_up,
            vec![
                InputEventPayload::KeyEvent {
                    evdev_code: key,
                    state: KeyState::Released,
                    modifiers: ModifierFlags::SUPER,
                },
                InputEventPayload::KeyEvent {
                    evdev_code: evdev::KEY_LEFTMETA,
                    state: KeyState::Released,
                    modifiers: ModifierFlags::empty(),
                },
            ]
        );

        let ctrl_up = translator.translate_key(&LinuxKeyInput {
            evdev_code: evdev::KEY_LEFTCTRL,
            state: KeyState::Released,
            modifiers: ModifierFlags::empty(),
            characters: None,
        });
        assert!(
            ctrl_up.is_empty(),
            "already-released LeftCtrl must not emit orphan release"
        );
    }
}

#[test]
fn linux_to_mac_auto_translate_preserves_shift_for_ctrl_shift_z_redo() {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let source_mods = ModifierFlags::CTRL.union(ModifierFlags::SHIFT);
    let target_mods = ModifierFlags::SUPER.union(ModifierFlags::SHIFT);

    let down = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_Z,
        state: KeyState::Pressed,
        modifiers: source_mods,
        characters: Some("Z".to_owned()),
    });
    assert_eq!(
        down,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Z,
                state: KeyState::Pressed,
                modifiers: target_mods,
            },
        ]
    );

    let up = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_Z,
        state: KeyState::Released,
        modifiers: source_mods,
        characters: None,
    });
    assert_eq!(
        up,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Z,
                state: KeyState::Released,
                modifiers: target_mods,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );
}

#[test]
fn linux_to_mac_auto_translate_preserves_terminal_ctrl_and_ctrl_alt_and_super_chords() {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let terminal_keys = [
        evdev::KEY_D,
        evdev::KEY_E,
        evdev::KEY_U,
        evdev::KEY_K,
        evdev::KEY_B,
        evdev::KEY_G,
        evdev::KEY_H,
        evdev::KEY_J,
        evdev::KEY_O,
    ];

    for key in terminal_keys {
        let down = translator.translate_key(&LinuxKeyInput {
            evdev_code: key,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            down,
            vec![InputEventPayload::KeyEvent {
                evdev_code: key,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            }]
        );
    }

    // Ctrl+Alt+C must NOT be remapped to Command.
    let ctrl_alt_c = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL.union(ModifierFlags::ALT),
        characters: None,
    });
    assert_eq!(
        ctrl_alt_c,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL.union(ModifierFlags::ALT),
        }]
    );

    // Super+<key> passes through with SUPER intact (macOS Command).
    let super_space = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_SPACE,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert_eq!(
        super_space,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_SPACE,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
        }]
    );
}

#[test]
fn linux_to_mac_custom_mode_applies_rules_and_falls_back_to_auto_translate() {
    let rule = LinuxCustomShortcutRule {
        source_modifiers: ModifierFlags::ALT,
        source_evdev_code: evdev::KEY_F4,
        target_modifiers: ModifierFlags::SUPER,
        target_evdev_code: evdev::KEY_Q,
    };
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::Custom(vec![rule]));

    let down = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_F4,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert_eq!(
        down,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Q,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
        ]
    );

    let up = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_F4,
        state: KeyState::Released,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert_eq!(
        up,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Q,
                state: KeyState::Released,
                modifiers: ModifierFlags::SUPER,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );

    // Unmatched key falls back to AutoTranslate (e.g. Polish diacritic).
    let polish = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_Z,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: Some("ż".to_owned()),
    });
    assert_eq!(
        polish,
        vec![InputEventPayload::UnicodeText {
            text: "ż".to_owned(),
        }]
    );
}

#[test]
fn linux_to_mac_reset_clears_held_modifiers_and_active_chords() {
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);

    let _ = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: None,
    });
    let _ = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: Some("ą".to_owned()),
    });

    translator.reset();

    // After reset, releasing KEY_A is no longer suppressed and KEY_C release does not emit synthetic KEY_LEFTMETA release.
    let a_up = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_A,
        state: KeyState::Released,
        modifiers: ModifierFlags::empty(),
        characters: None,
    });
    assert_eq!(
        a_up,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_A,
            state: KeyState::Released,
            modifiers: ModifierFlags::empty(),
        }]
    );

    let c_up = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Released,
        modifiers: ModifierFlags::empty(),
        characters: None,
    });
    assert_eq!(
        c_up,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::empty(),
        }]
    );
}
