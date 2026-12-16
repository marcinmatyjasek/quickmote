use quickmote_input::{
    char_to_xkb_keysym, evdev, is_polish_diacritic, mac, mac_keycode_to_evdev,
    polish_char_from_option, CustomShortcutRule, InputTranslator, KeyMappingMode,
    LocalShortcutAction, LocalShortcutBinding, LocalShortcutConfig, MacKeyInput,
};
use quickmote_protocol::{InputEventPayload, KeyState, ModifierFlags};

#[test]
fn mac_keycode_to_evdev_covers_letters_digits_and_punctuation() {
    let expected = [
        (mac::VK_ANSI_A, evdev::KEY_A),
        (mac::VK_ANSI_Z, evdev::KEY_Z),
        (mac::VK_ANSI_Q, evdev::KEY_Q),
        (mac::VK_ANSI_M, evdev::KEY_M),
        (mac::VK_ANSI_1, evdev::KEY_1),
        (mac::VK_ANSI_5, evdev::KEY_5),
        (mac::VK_ANSI_0, evdev::KEY_0),
        (mac::VK_ANSI_MINUS, evdev::KEY_MINUS),
        (mac::VK_ANSI_EQUAL, evdev::KEY_EQUAL),
        (mac::VK_ANSI_LEFT_BRACKET, evdev::KEY_LEFTBRACE),
        (mac::VK_ANSI_RIGHT_BRACKET, evdev::KEY_RIGHTBRACE),
        (mac::VK_ANSI_SEMICOLON, evdev::KEY_SEMICOLON),
        (mac::VK_ANSI_QUOTE, evdev::KEY_APOSTROPHE),
        (mac::VK_ANSI_GRAVE, evdev::KEY_GRAVE),
        (mac::VK_ANSI_BACKSLASH, evdev::KEY_BACKSLASH),
        (mac::VK_ANSI_COMMA, evdev::KEY_COMMA),
        (mac::VK_ANSI_PERIOD, evdev::KEY_DOT),
        (mac::VK_ANSI_SLASH, evdev::KEY_SLASH),
    ];
    for (mac_code, linux_code) in expected {
        assert_eq!(mac_keycode_to_evdev(mac_code), Some(linux_code));
    }
}

#[test]
fn mac_keycode_to_evdev_covers_navigation_function_and_modifier_keys() {
    let expected = [
        (mac::VK_RETURN, evdev::KEY_ENTER),
        (mac::VK_TAB, evdev::KEY_TAB),
        (mac::VK_SPACE, evdev::KEY_SPACE),
        (mac::VK_DELETE, evdev::KEY_BACKSPACE),
        (mac::VK_FORWARD_DELETE, evdev::KEY_DELETE),
        (mac::VK_ESCAPE, evdev::KEY_ESC),
        (mac::VK_HOME, evdev::KEY_HOME),
        (mac::VK_END, evdev::KEY_END),
        (mac::VK_PAGE_UP, evdev::KEY_PAGEUP),
        (mac::VK_PAGE_DOWN, evdev::KEY_PAGEDOWN),
        (mac::VK_LEFT_ARROW, evdev::KEY_LEFT),
        (mac::VK_RIGHT_ARROW, evdev::KEY_RIGHT),
        (mac::VK_UP_ARROW, evdev::KEY_UP),
        (mac::VK_DOWN_ARROW, evdev::KEY_DOWN),
        (mac::VK_F1, evdev::KEY_F1),
        (mac::VK_F5, evdev::KEY_F5),
        (mac::VK_F10, evdev::KEY_F10),
        (mac::VK_F11, evdev::KEY_F11),
        (mac::VK_F12, evdev::KEY_F12),
        (mac::VK_CONTROL, evdev::KEY_LEFTCTRL),
        (mac::VK_RIGHT_CONTROL, evdev::KEY_RIGHTCTRL),
        (mac::VK_SHIFT, evdev::KEY_LEFTSHIFT),
        (mac::VK_RIGHT_SHIFT, evdev::KEY_RIGHTSHIFT),
        (mac::VK_OPTION, evdev::KEY_LEFTALT),
        (mac::VK_RIGHT_OPTION, evdev::KEY_RIGHTALT),
        (mac::VK_COMMAND, evdev::KEY_LEFTMETA),
        (mac::VK_RIGHT_COMMAND, evdev::KEY_RIGHTMETA),
    ];
    for (mac_code, linux_code) in expected {
        assert_eq!(mac_keycode_to_evdev(mac_code), Some(linux_code));
    }
}

#[test]
fn mac_keycode_to_evdev_returns_none_for_unknown_keycode() {
    assert_eq!(mac_keycode_to_evdev(0xFFFF), None);
    assert_eq!(mac_keycode_to_evdev(0x00FF), None);
}

#[test]
fn is_polish_diacritic_accepts_all_18_polish_chars_and_rejects_others() {
    let all_18 = "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ";
    assert_eq!(all_18.chars().count(), 18);
    for ch in all_18.chars() {
        assert!(is_polish_diacritic(ch), "expected '{ch}' to be Polish");
    }
    for non_polish in ['a', 'z', 'A', 'Z', 'é', 'ü', 'ñ', '0', ' ', '!'] {
        assert!(
            !is_polish_diacritic(non_polish),
            "did not expect '{non_polish}' to be Polish"
        );
    }
}

#[test]
fn polish_char_from_option_maps_all_18_lower_and_upper_variants() {
    let pairs = [
        ('a', 'ą', 'Ą'),
        ('c', 'ć', 'Ć'),
        ('e', 'ę', 'Ę'),
        ('l', 'ł', 'Ł'),
        ('n', 'ń', 'Ń'),
        ('o', 'ó', 'Ó'),
        ('s', 'ś', 'Ś'),
        ('x', 'ź', 'Ź'),
        ('z', 'ż', 'Ż'),
    ];
    for (base, lower, upper) in pairs {
        assert_eq!(polish_char_from_option(base, false), Some(lower));
        assert_eq!(polish_char_from_option(base, true), Some(upper));
        assert_eq!(
            polish_char_from_option(base.to_ascii_uppercase(), true),
            Some(upper)
        );
    }
    assert_eq!(polish_char_from_option('k', false), None);
    assert_eq!(polish_char_from_option('1', true), None);
}

#[test]
fn char_to_xkb_keysym_maps_ascii_directly_and_polish_unicode_range() {
    assert_eq!(char_to_xkb_keysym(' '), 0x20);
    assert_eq!(char_to_xkb_keysym('A'), 0x41);
    assert_eq!(char_to_xkb_keysym('~'), 0x7E);

    for ch in "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ".chars() {
        assert_eq!(char_to_xkb_keysym(ch), 0x0100_0000 | (ch as u32));
    }
    assert_eq!(char_to_xkb_keysym('ą'), 0x0100_0105);
    assert_eq!(char_to_xkb_keysym('Ł'), 0x0100_0141);
}

#[test]
fn auto_translate_emits_unicode_text_for_polish_diacritics_and_suppresses_orphan_release() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    assert_eq!(translator.mode(), &KeyMappingMode::AutoTranslate);

    let press = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: Some("ą".to_owned()),
    });
    assert_eq!(
        press,
        vec![InputEventPayload::UnicodeText {
            text: "ą".to_owned()
        }]
    );

    let repeat = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_A,
        state: KeyState::Repeat,
        modifiers: ModifierFlags::ALT,
        characters: Some("ą".to_owned()),
    });
    assert_eq!(
        repeat,
        vec![InputEventPayload::UnicodeText {
            text: "ą".to_owned()
        }]
    );

    let release = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_A,
        state: KeyState::Released,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert!(release.is_empty(), "orphan release must be suppressed");
}

#[test]
fn auto_translate_option_polish_releases_held_alt_to_avoid_stuck_modifier() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);

    let opt_down = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_OPTION,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert_eq!(
        opt_down,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_LEFTALT,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT,
        }]
    );

    let diacritic = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_L,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT.union(ModifierFlags::SHIFT),
        characters: Some("Ł".to_owned()),
    });
    assert_eq!(
        diacritic,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTALT,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
            InputEventPayload::UnicodeText {
                text: "Ł".to_owned()
            },
        ]
    );

    let l_up = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_L,
        state: KeyState::Released,
        modifiers: ModifierFlags::ALT,
        characters: None,
    });
    assert!(l_up.is_empty());

    let opt_up = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_OPTION,
        state: KeyState::Released,
        modifiers: ModifierFlags::empty(),
        characters: None,
    });
    assert!(
        opt_up.is_empty(),
        "already-released Alt must not emit duplicate release"
    );
}

#[test]
fn auto_translate_option_plus_base_key_synthesizes_polish_when_characters_missing() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let events = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_Z,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: None,
    });
    assert_eq!(
        events,
        vec![InputEventPayload::UnicodeText {
            text: "ż".to_owned()
        }]
    );
}

#[test]
fn auto_translate_maps_standard_cmd_shortcuts_to_ctrl_and_releases_cleanly() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);

    let cmd_down = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_COMMAND,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert!(
        cmd_down.is_empty(),
        "Command press is deferred in AutoTranslate so Cmd+C never triggers GNOME Activities Overview"
    );

    let copy_down = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: Some("c".to_owned()),
    });
    assert_eq!(
        copy_down,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            },
        ]
    );

    let copy_up = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_C,
        state: KeyState::Released,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert_eq!(
        copy_up,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Released,
                modifiers: ModifierFlags::CTRL,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );
}

#[test]
fn auto_translate_maps_cmd_shift_z_redo_to_ctrl_shift_z() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let mods = ModifierFlags::SUPER.union(ModifierFlags::SHIFT);
    let expected_mods = ModifierFlags::CTRL.union(ModifierFlags::SHIFT);

    let down = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_Z,
        state: KeyState::Pressed,
        modifiers: mods,
        characters: Some("Z".to_owned()),
    });
    assert_eq!(
        down,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Z,
                state: KeyState::Pressed,
                modifiers: expected_mods,
            },
        ]
    );

    let up = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_Z,
        state: KeyState::Released,
        modifiers: mods,
        characters: None,
    });
    assert_eq!(
        up,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_Z,
                state: KeyState::Released,
                modifiers: expected_mods,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );
}

#[test]
fn auto_translate_preserves_terminal_ctrl_chords_verbatim() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let terminal_keys = [
        (mac::VK_ANSI_C, evdev::KEY_C),
        (mac::VK_ANSI_D, evdev::KEY_D),
        (mac::VK_ANSI_Z, evdev::KEY_Z),
        (mac::VK_ANSI_R, evdev::KEY_R),
        (mac::VK_ANSI_L, evdev::KEY_L),
        (mac::VK_ANSI_A, evdev::KEY_A),
        (mac::VK_ANSI_E, evdev::KEY_E),
        (mac::VK_ANSI_U, evdev::KEY_U),
        (mac::VK_ANSI_K, evdev::KEY_K),
        (mac::VK_ANSI_W, evdev::KEY_W),
    ];

    for (mac_code, linux_code) in terminal_keys {
        let down = translator.translate_key(&MacKeyInput {
            mac_keycode: mac_code,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        });
        assert_eq!(
            down,
            vec![InputEventPayload::KeyEvent {
                evdev_code: linux_code,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            }]
        );
    }
}

#[test]
fn physical_mode_forwards_keycodes_one_to_one_and_falls_back_to_unicode_when_unmapped() {
    let mut translator = InputTranslator::new(KeyMappingMode::Physical);

    let cmd_c = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: Some("c".to_owned()),
    });
    assert_eq!(
        cmd_c,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
        }]
    );

    let unmapped = translator.translate_key(&MacKeyInput {
        mac_keycode: 0x00FE,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::empty(),
        characters: Some("€".to_owned()),
    });
    assert_eq!(
        unmapped,
        vec![InputEventPayload::UnicodeText {
            text: "€".to_owned()
        }]
    );
}

#[test]
fn custom_mode_applies_override_rules_and_falls_back_to_auto_translate() {
    let rule = CustomShortcutRule {
        source_modifiers: ModifierFlags::SUPER,
        source_mac_keycode: mac::VK_DELETE,
        target_modifiers: ModifierFlags::CTRL,
        target_evdev_code: evdev::KEY_BACKSPACE,
    };
    let mut translator = InputTranslator::new(KeyMappingMode::Custom(vec![rule]));

    let down = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_DELETE,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert_eq!(
        down,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_BACKSPACE,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::CTRL,
            },
        ]
    );

    let up = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_DELETE,
        state: KeyState::Released,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert_eq!(
        up,
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_BACKSPACE,
                state: KeyState::Released,
                modifiers: ModifierFlags::CTRL,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTCTRL,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );

    let polish_fallback = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_S,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: Some("ś".to_owned()),
    });
    assert_eq!(
        polish_fallback,
        vec![InputEventPayload::UnicodeText {
            text: "ś".to_owned()
        }]
    );
}

#[test]
fn local_shortcut_config_defaults_override_and_conflict_detection() {
    let mut config = LocalShortcutConfig::new();
    assert!(!config.has_conflicts());

    let ctrl_alt = ModifierFlags::CTRL.union(ModifierFlags::ALT);
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ANSI_R),
        Some(LocalShortcutAction::ReconnectLast)
    );
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ANSI_M),
        Some(LocalShortcutAction::SwitchMonitor)
    );
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ANSI_F),
        Some(LocalShortcutAction::ToggleFullscreen)
    );
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ESCAPE),
        Some(LocalShortcutAction::ReleaseKeyboardCapture)
    );
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ANSI_D),
        Some(LocalShortcutAction::ToggleDiagnostics)
    );
    assert_eq!(
        config.match_event(ctrl_alt, mac::VK_ANSI_Q),
        Some(LocalShortcutAction::EndSession)
    );
    assert_eq!(
        config.match_event(ModifierFlags::CTRL, mac::VK_ANSI_C),
        None
    );

    // Override ToggleDiagnostics without creating a conflict.
    let custom = LocalShortcutBinding {
        modifiers: ctrl_alt.union(ModifierFlags::SHIFT),
        mac_keycode: mac::VK_F12,
    };
    config.set_binding(LocalShortcutAction::ToggleDiagnostics, custom);
    assert_eq!(
        config.binding_for(LocalShortcutAction::ToggleDiagnostics),
        Some(custom)
    );
    assert!(!config.has_conflicts());

    // Assign duplicate binding to trigger conflict detection.
    let end_binding = config
        .binding_for(LocalShortcutAction::EndSession)
        .expect("default EndSession binding exists");
    config.set_binding(LocalShortcutAction::ReconnectLast, end_binding);
    assert!(config.has_conflicts());
}

#[test]
fn auto_translate_preserves_left_option_terminal_chords_without_polish_characters() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let events = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: Some("a".to_owned()),
    });
    assert_eq!(
        events,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_A,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::ALT,
        }]
    );
}

#[test]
fn auto_translate_standalone_command_tap_emits_super_and_non_translated_chord_flushes_super() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);

    // Standalone Command tap -> deferred on down, emitted as clean tap on release.
    assert!(translator
        .translate_key(&MacKeyInput {
            mac_keycode: mac::VK_COMMAND,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: None,
        })
        .is_empty());
    assert_eq!(
        translator.translate_key(&MacKeyInput {
            mac_keycode: mac::VK_COMMAND,
            state: KeyState::Released,
            modifiers: ModifierFlags::empty(),
            characters: None,
        }),
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Released,
                modifiers: ModifierFlags::empty(),
            },
        ]
    );

    // Non-translated Cmd+Space flushes KEY_LEFTMETA before KEY_SPACE.
    assert!(translator
        .translate_key(&MacKeyInput {
            mac_keycode: mac::VK_COMMAND,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: None,
        })
        .is_empty());
    assert_eq!(
        translator.translate_key(&MacKeyInput {
            mac_keycode: mac::VK_SPACE,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: Some(" ".to_owned()),
        }),
        vec![
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_LEFTMETA,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_SPACE,
                state: KeyState::Pressed,
                modifiers: ModifierFlags::SUPER,
            },
        ]
    );
}

#[test]
fn auto_translate_untracked_release_never_emits_spurious_modifier_release() {
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let release = translator.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_C,
        state: KeyState::Released,
        modifiers: ModifierFlags::SUPER,
        characters: None,
    });
    assert_eq!(
        release,
        vec![InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::CTRL,
        }]
    );
}
