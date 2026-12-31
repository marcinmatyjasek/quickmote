use quickmote_input::{
    evdev, mac, modifier_flags_to_cg_flags, normalized_to_cg_point, CgDisplayBounds,
    InputBackendKind, InputError, InputInjector, MacOsCgEventInjector, MacOsCursorRevealTracker,
    MacOsEventPlanner, MacOsInputConfig, MacOsModifierMask, MacOsMouseEventKind, MacOsPlannedEvent,
    MacOsWindowInputMode, CURSOR_REVEAL_MIN_INTERVAL_MS,
};
use quickmote_protocol::{ButtonState, KeyState, ModifierFlags, MouseButton, TouchpadContact};

#[test]
fn input_backend_kind_macos_cgevent_has_canonical_str() {
    assert_eq!(InputBackendKind::MacOsCgEvent.as_str(), "macos-cgevent");
}

#[test]
fn cg_display_bounds_validates_positive_finite_dimensions() {
    assert!(CgDisplayBounds::new(0.0, 0.0, 1920.0, 1080.0).is_ok());
    assert!(CgDisplayBounds::new(-1920.0, 100.0, 1920.0, 1080.0).is_ok());

    assert!(matches!(
        CgDisplayBounds::new(0.0, 0.0, 0.0, 1080.0),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        CgDisplayBounds::new(0.0, 0.0, 1920.0, -10.0),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        CgDisplayBounds::new(f64::NAN, 0.0, 1920.0, 1080.0),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        CgDisplayBounds::new(0.0, 0.0, f64::INFINITY, 1080.0),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn normalized_to_cg_point_maps_primary_and_secondary_display_bounds() {
    let primary = CgDisplayBounds::new(0.0, 0.0, 2560.0, 1440.0).unwrap();
    assert_eq!(normalized_to_cg_point(0, 0, primary), (0.0, 0.0));
    assert_eq!(
        normalized_to_cg_point(u16::MAX, u16::MAX, primary),
        (2559.0, 1439.0)
    );

    let secondary = CgDisplayBounds::new(-1920.0, 200.0, 1920.0, 1080.0).unwrap();
    assert_eq!(normalized_to_cg_point(0, 0, secondary), (-1920.0, 200.0));
    assert_eq!(
        normalized_to_cg_point(u16::MAX, u16::MAX, secondary),
        (-1.0, 1279.0)
    );
    let (mid_x, mid_y) = normalized_to_cg_point(u16::MAX / 2, u16::MAX / 2, secondary);
    assert!((-961.0..=-960.0).contains(&mid_x), "mid_x={mid_x}");
    assert!((739.0..=740.0).contains(&mid_y), "mid_y={mid_y}");
}

#[test]
fn modifier_flags_to_cg_flags_maps_all_modifiers_accurately() {
    assert_eq!(modifier_flags_to_cg_flags(ModifierFlags::empty()), 0);
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::SHIFT),
        MacOsModifierMask::SHIFT.0
    );
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::CTRL),
        MacOsModifierMask::CONTROL.0
    );
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::ALT),
        MacOsModifierMask::ALTERNATE.0
    );
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::ALT_GR),
        MacOsModifierMask::ALTERNATE.0
    );
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::SUPER),
        MacOsModifierMask::COMMAND.0
    );
    assert_eq!(
        modifier_flags_to_cg_flags(ModifierFlags::CAPS_LOCK),
        MacOsModifierMask::ALPHA_SHIFT.0
    );

    let all = ModifierFlags::CAPS_LOCK
        .union(ModifierFlags::SHIFT)
        .union(ModifierFlags::CTRL)
        .union(ModifierFlags::ALT)
        .union(ModifierFlags::SUPER);
    assert_eq!(
        modifier_flags_to_cg_flags(all),
        0x0001_0000 | 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000
    );
}

#[test]
fn planner_emits_moved_and_dragged_events_based_on_pressed_buttons() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1001.0, 501.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    // No button pressed -> Moved.
    assert_eq!(
        planner.plan_move_pointer(0, 0),
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::Moved,
            x: 0.0,
            y: 0.0,
            click_state: 0,
        }
    );

    // Left button down -> LeftDragged on move.
    let down = planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 0, 0, 100);
    assert_eq!(
        down,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            x: 0.0,
            y: 0.0,
            click_state: 1,
        }
    );
    assert_eq!(
        planner.plan_move_pointer(u16::MAX, u16::MAX),
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDragged,
            x: 1000.0,
            y: 500.0,
            click_state: 0,
        }
    );
    let _ = planner.plan_mouse_button(
        MouseButton::Left,
        ButtonState::Released,
        u16::MAX,
        u16::MAX,
        150,
    );

    // Right button down -> RightDragged.
    let _ = planner.plan_mouse_button(MouseButton::Right, ButtonState::Pressed, 0, 0, 200);
    assert_eq!(
        planner.plan_move_pointer(u16::MAX, 0),
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::RightDragged,
            x: 1000.0,
            y: 0.0,
            click_state: 0,
        }
    );
    let _ = planner.plan_mouse_button(MouseButton::Right, ButtonState::Released, u16::MAX, 0, 220);

    // Middle/Back/Forward -> OtherDown/OtherDragged/OtherUp with button numbers 2, 3, 4.
    for (button, expected_num) in [
        (MouseButton::Middle, 2),
        (MouseButton::Back, 3),
        (MouseButton::Forward, 4),
    ] {
        assert_eq!(
            planner.plan_mouse_button(button, ButtonState::Pressed, 0, 0, 1000),
            MacOsPlannedEvent::Mouse {
                kind: MacOsMouseEventKind::OtherDown(expected_num),
                x: 0.0,
                y: 0.0,
                click_state: 1,
            }
        );
        assert_eq!(
            planner.plan_move_pointer(0, u16::MAX),
            MacOsPlannedEvent::Mouse {
                kind: MacOsMouseEventKind::OtherDragged(expected_num),
                x: 0.0,
                y: 500.0,
                click_state: 0,
            }
        );
        assert_eq!(
            planner.plan_mouse_button(button, ButtonState::Released, 0, u16::MAX, 1050),
            MacOsPlannedEvent::Mouse {
                kind: MacOsMouseEventKind::OtherUp(expected_num),
                x: 0.0,
                y: 500.0,
                click_state: 1,
            }
        );
    }
}

#[test]
fn planner_tracks_single_double_triple_click_within_500ms_and_5px() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1001.0, 1001.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    // Click 1 at (0, 0), t = 100ms -> click_state 1.
    let c1 = planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 0, 0, 100);
    let _ = planner.plan_mouse_button(MouseButton::Left, ButtonState::Released, 0, 0, 120);
    // Click 2 within 500ms and <= 5px -> click_state 2.
    let c2 = planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 100, 100, 300);
    let _ = planner.plan_mouse_button(MouseButton::Left, ButtonState::Released, 100, 100, 320);
    // Click 3 within 500ms and <= 5px -> click_state 3.
    let c3 = planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 150, 150, 500);
    let _ = planner.plan_mouse_button(MouseButton::Left, ButtonState::Released, 150, 150, 520);

    // Click after >500ms resets to 1.
    let c4_slow =
        planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 150, 150, 1200);
    let _ = planner.plan_mouse_button(MouseButton::Left, ButtonState::Released, 150, 150, 1220);

    // Click far away (>5px) resets to 1 even within 500ms.
    let c5_far =
        planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 20000, 20000, 1300);

    assert_eq!(
        c1,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            x: 0.0,
            y: 0.0,
            click_state: 1,
        }
    );
    assert!(matches!(
        c2,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            click_state: 2,
            ..
        }
    ));
    assert!(matches!(
        c3,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            click_state: 3,
            ..
        }
    ));
    assert!(matches!(
        c4_slow,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            click_state: 1,
            ..
        }
    ));
    assert!(matches!(
        c5_far,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            click_state: 1,
            ..
        }
    ));
}

#[test]
fn planner_scroll_preserves_direction_and_small_nonzero_deltas() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1920.0, 1080.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    assert_eq!(planner.plan_scroll(0, 0), None);

    let small_pos = planner.plan_scroll(1, 2);
    assert_eq!(
        small_pos,
        Some(MacOsPlannedEvent::Scroll {
            delta_x_px: 1,
            delta_y_px: 1,
        })
    );

    let small_neg = planner.plan_scroll(-1, -2);
    assert_eq!(
        small_neg,
        Some(MacOsPlannedEvent::Scroll {
            delta_x_px: -1,
            delta_y_px: -1,
        })
    );

    let detent = planner.plan_scroll(120, -120);
    match detent {
        Some(MacOsPlannedEvent::Scroll {
            delta_x_px,
            delta_y_px,
        }) => {
            assert!(delta_x_px > 0, "expected positive horizontal scroll");
            assert!(delta_y_px < 0, "expected negative vertical scroll");
            assert_eq!(delta_x_px, -delta_y_px);
        }
        other => panic!("unexpected scroll plan: {other:?}"),
    }
}

#[test]
fn planner_key_event_maps_evdev_tracks_state_and_rejects_unmapped() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1920.0, 1080.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    let press = planner
        .plan_key_event(evdev::KEY_C, KeyState::Pressed, ModifierFlags::SUPER)
        .unwrap();
    assert_eq!(
        press,
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_ANSI_C,
            key_down: true,
            flags: MacOsModifierMask::COMMAND.0,
        }
    );
    assert!(planner.pressed_keys().contains(&mac::VK_ANSI_C));

    let release = planner
        .plan_key_event(evdev::KEY_C, KeyState::Released, ModifierFlags::SUPER)
        .unwrap();
    assert_eq!(
        release,
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_ANSI_C,
            key_down: false,
            flags: MacOsModifierMask::COMMAND.0,
        }
    );
    assert!(!planner.pressed_keys().contains(&mac::VK_ANSI_C));

    assert!(matches!(
        planner.plan_key_event(evdev::KEY_INSERT, KeyState::Pressed, ModifierFlags::empty()),
        Err(InputError::InvalidArgument(_))
    ));
}

#[test]
fn planner_unicode_text_chunks_within_20_utf16_units_without_splitting_surrogates() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1920.0, 1080.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    assert!(matches!(
        planner.plan_unicode_text(""),
        Err(InputError::InvalidArgument(_))
    ));

    // All 18 Polish diacritics + phrase.
    let polish = "zażółć gęślą jaźń ZAŻÓŁĆ GĘŚLĄ JAŹŃ";
    let events = planner.plan_unicode_text(polish).unwrap();
    assert!(events.len() >= 2, "phrase > 20 chars should be chunked");
    let mut reconstructed = Vec::new();
    for event in &events {
        match event {
            MacOsPlannedEvent::UnicodeText { utf16_units } => {
                assert!(!utf16_units.is_empty());
                assert!(utf16_units.len() <= 20);
                // Must decode cleanly as valid UTF-16 (no broken surrogates).
                assert!(String::from_utf16(utf16_units).is_ok());
                reconstructed.extend_from_slice(utf16_units);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(String::from_utf16(&reconstructed).unwrap(), polish);

    // 19 ASCII units followed by a 2-unit emoji (surrogate pair) MUST NOT split the emoji.
    let boundary_emoji = format!("{}🚀✨", "a".repeat(19));
    let emoji_events = planner.plan_unicode_text(&boundary_emoji).unwrap();
    assert_eq!(emoji_events.len(), 2);
    let mut emoji_reconstructed = Vec::new();
    for event in &emoji_events {
        match event {
            MacOsPlannedEvent::UnicodeText { utf16_units } => {
                assert!(utf16_units.len() <= 20);
                assert!(
                    String::from_utf16(utf16_units).is_ok(),
                    "surrogate pair must never be split across CGEvent chunks"
                );
                emoji_reconstructed.extend_from_slice(utf16_units);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(
        String::from_utf16(&emoji_reconstructed).unwrap(),
        boundary_emoji
    );
}

#[test]
fn planner_release_all_releases_every_held_key_and_button_and_clears_state() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 1001.0, 501.0).unwrap();
    let mut planner = MacOsEventPlanner::new(bounds).unwrap();

    let _ = planner
        .plan_key_event(evdev::KEY_LEFTMETA, KeyState::Pressed, ModifierFlags::SUPER)
        .unwrap();
    let _ = planner
        .plan_key_event(evdev::KEY_A, KeyState::Pressed, ModifierFlags::SUPER)
        .unwrap();
    let _ = planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, u16::MAX, 0, 100);
    let _ = planner.plan_mouse_button(MouseButton::Middle, ButtonState::Pressed, u16::MAX, 0, 110);

    let released = planner.plan_release_all();
    assert_eq!(
        released,
        vec![
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_ANSI_A,
                key_down: false,
                flags: 0,
            },
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_COMMAND,
                key_down: false,
                flags: 0,
            },
            MacOsPlannedEvent::Mouse {
                kind: MacOsMouseEventKind::LeftUp,
                x: 1000.0,
                y: 0.0,
                click_state: 0,
            },
            MacOsPlannedEvent::Mouse {
                kind: MacOsMouseEventKind::OtherUp(2),
                x: 1000.0,
                y: 0.0,
                click_state: 0,
            },
        ]
    );

    assert!(planner.pressed_keys().is_empty());
    assert!(planner.pressed_buttons().is_empty());
    assert_eq!(planner.active_modifiers(), ModifierFlags::empty());
    assert!(planner.plan_release_all().is_empty());
}

fn make_cluster_contacts(n: usize, cx: f64, cy: f64) -> Vec<TouchpadContact> {
    let mut contacts = Vec::with_capacity(n);
    let spacing = 0.04;
    let start_x = cx - spacing * (n.saturating_sub(1) as f64) * 0.5;
    for slot in 0..n {
        let x = (start_x + spacing * slot as f64).clamp(0.0, 1.0);
        let y = cy.clamp(0.0, 1.0);
        contacts.push(TouchpadContact {
            slot: slot as u8,
            x_norm: (x * f64::from(u16::MAX)).round() as u16,
            y_norm: (y * f64::from(u16::MAX)).round() as u16,
        });
    }
    contacts
}

fn make_pinch_contacts(spread: f64) -> Vec<TouchpadContact> {
    let half = (spread * 0.5).clamp(0.0, 0.45);
    vec![
        TouchpadContact {
            slot: 0,
            x_norm: ((0.5 - half) * f64::from(u16::MAX)).round() as u16,
            y_norm: u16::MAX / 2,
        },
        TouchpadContact {
            slot: 1,
            x_norm: ((0.5 + half) * f64::from(u16::MAX)).round() as u16,
            y_norm: u16::MAX / 2,
        },
    ]
}

#[test]
fn planner_translates_three_and_four_finger_swipes_to_mission_control_and_spaces() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 3440.0, 1440.0).expect("valid bounds");
    let mut planner = MacOsEventPlanner::new(bounds).expect("planner");

    // 4-finger swipe up -> Ctrl + Up (Mission Control), triggered once until lift
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.5))
        .is_empty());
    let up = planner.plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.38));
    let arrow_ctrl_flags = MacOsModifierMask::CONTROL.0
        | MacOsModifierMask::NUMERIC_PAD.0
        | MacOsModifierMask::SECONDARY_FN.0;
    assert_eq!(
        up,
        vec![
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_CONTROL,
                key_down: true,
                flags: MacOsModifierMask::CONTROL.0,
            },
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_UP_ARROW,
                key_down: true,
                flags: arrow_ctrl_flags,
            },
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_UP_ARROW,
                key_down: false,
                flags: arrow_ctrl_flags,
            },
            MacOsPlannedEvent::Key {
                mac_keycode: mac::VK_CONTROL,
                key_down: false,
                flags: 0,
            },
        ]
    );
    // Continued motion before lift must not re-fire
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.25))
        .is_empty());
    // Lift resets state
    assert!(planner.plan_touchpad_frame(&[]).is_empty());

    // 3-finger swipe left -> Ctrl + Right (natural Space switch to right)
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(3, 0.5, 0.5))
        .is_empty());
    let left_swipe = planner.plan_touchpad_frame(&make_cluster_contacts(3, 0.38, 0.5));
    assert_eq!(left_swipe.len(), 4);
    assert!(matches!(
        left_swipe[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_RIGHT_ARROW,
            key_down: true,
            ..
        }
    ));
    assert!(planner.plan_touchpad_frame(&[]).is_empty());

    // 4-finger swipe right -> Ctrl + Left, and swipe down -> Ctrl + Down
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.5))
        .is_empty());
    let right_swipe = planner.plan_touchpad_frame(&make_cluster_contacts(4, 0.62, 0.5));
    assert!(matches!(
        right_swipe[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_LEFT_ARROW,
            key_down: true,
            ..
        }
    ));
    assert!(planner.plan_touchpad_frame(&[]).is_empty());

    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.5))
        .is_empty());
    let down_swipe = planner.plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.62));
    assert!(matches!(
        down_swipe[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_DOWN_ARROW,
            key_down: true,
            ..
        }
    ));
}

#[test]
fn planner_does_not_double_fire_swipe_when_finger_count_changes_during_staggered_lift() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 3440.0, 1440.0).expect("valid bounds");
    let mut planner = MacOsEventPlanner::new(bounds).expect("planner");

    // 4-finger swipe up fires Mission Control once.
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.60))
        .is_empty());
    let up = planner.plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.48));
    assert_eq!(up.len(), 4);
    assert!(matches!(
        up[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_UP_ARROW,
            key_down: true,
            ..
        }
    ));

    // Staggered lift: 4 -> 3 contacts while fingers still travel upward must NOT re-trigger.
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(3, 0.5, 0.45))
        .is_empty());
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(3, 0.5, 0.30))
        .is_empty());

    // Staggered brush back up 3 -> 4 before lifting must also NOT re-trigger.
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.28))
        .is_empty());
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(4, 0.5, 0.14))
        .is_empty());

    // After full lift, a fresh 3-finger swipe fires cleanly.
    assert!(planner.plan_touchpad_frame(&[]).is_empty());
    assert!(planner
        .plan_touchpad_frame(&make_cluster_contacts(3, 0.5, 0.50))
        .is_empty());
    let fresh_left = planner.plan_touchpad_frame(&make_cluster_contacts(3, 0.38, 0.50));
    assert_eq!(fresh_left.len(), 4);
    assert!(matches!(
        fresh_left[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_RIGHT_ARROW,
            key_down: true,
            ..
        }
    ));
}

#[test]
fn planner_translates_two_finger_pinch_to_cmd_zoom_steps() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 3440.0, 1440.0).expect("valid bounds");
    let mut planner = MacOsEventPlanner::new(bounds).expect("planner");

    // Anchor at 0.30 spread
    assert!(planner
        .plan_touchpad_frame(&make_pinch_contacts(0.30))
        .is_empty());
    // Tiny jitter below 14% threshold emits nothing
    assert!(planner
        .plan_touchpad_frame(&make_pinch_contacts(0.32))
        .is_empty());
    // Spread to 0.36 (+20% -> 1 step) emits Cmd + '='
    let zoom_in = planner.plan_touchpad_frame(&make_pinch_contacts(0.36));
    assert_eq!(zoom_in.len(), 4);
    assert!(matches!(
        zoom_in[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_ANSI_EQUAL,
            key_down: true,
            flags,
        } if flags == MacOsModifierMask::COMMAND.0
    ));
    // Lift and pinch in (0.30 -> 0.24 = -20% -> 1 step) emits Cmd + '-'
    assert!(planner.plan_touchpad_frame(&[]).is_empty());
    assert!(planner
        .plan_touchpad_frame(&make_pinch_contacts(0.30))
        .is_empty());
    let zoom_out = planner.plan_touchpad_frame(&make_pinch_contacts(0.24));
    assert_eq!(zoom_out.len(), 4);
    assert!(matches!(
        zoom_out[1],
        MacOsPlannedEvent::Key {
            mac_keycode: mac::VK_ANSI_MINUS,
            key_down: true,
            flags,
        } if flags == MacOsModifierMask::COMMAND.0
    ));
}

#[test]
fn app_input_rejects_missing_window_or_process_instead_of_targeting_the_desktop() {
    let bounds = CgDisplayBounds::new(0.0, 0.0, 640.0, 480.0).unwrap();
    for (window, owner) in [(0, 123), (1, 0), (1, -1)] {
        assert!(matches!(
            MacOsCgEventInjector::connect_window(window, owner, bounds),
            Err(InputError::InvalidArgument(_))
        ));
    }
}

#[test]
fn macos_input_config_defaults_to_main_display_without_override() {
    let config = MacOsInputConfig::default();
    assert_eq!(config.display_id, None);
    assert_eq!(config.bounds_override, None);
}

#[test]
fn macos_cgevent_injector_implements_input_injector_and_send() {
    fn assert_send_injector<T: InputInjector + Send>() {}
    assert_send_injector::<MacOsCgEventInjector>();
}

#[test]
fn macos_cgevent_injector_is_accessibility_trusted_is_read_only_callable() {
    let trusted = MacOsCgEventInjector::is_accessibility_trusted();
    #[cfg(not(target_os = "macos"))]
    assert!(!trusted);
    #[cfg(target_os = "macos")]
    let _ = trusted;
}

#[test]
fn macos_cgevent_injector_rejects_invalid_bounds_override_without_posting_events() {
    let invalid_config = MacOsInputConfig {
        display_id: None,
        bounds_override: Some(CgDisplayBounds {
            origin_x: 0.0,
            origin_y: 0.0,
            width: 0.0,
            height: 1080.0,
        }),
    };
    let result = MacOsCgEventInjector::connect(invalid_config);
    #[cfg(target_os = "macos")]
    assert!(matches!(result, Err(InputError::InvalidArgument(_))));
    #[cfg(not(target_os = "macos"))]
    assert!(matches!(result, Err(InputError::UnsupportedPlatform(_))));
}

#[test]
fn macos_cgevent_injector_connect_and_stop_lifecycle_is_safe_and_honest() {
    let result = MacOsCgEventInjector::connect(MacOsInputConfig::default());

    #[cfg(not(target_os = "macos"))]
    {
        assert!(matches!(result, Err(InputError::UnsupportedPlatform(_))));
    }

    #[cfg(target_os = "macos")]
    {
        if MacOsCgEventInjector::is_accessibility_trusted() {
            let mut injector = result.expect("trusted macOS process should connect cleanly");
            assert_eq!(injector.backend_kind(), InputBackendKind::MacOsCgEvent);
            assert!(injector.bounds().width > 0.0);
            assert!(injector.bounds().height > 0.0);
            // Stop immediately without posting any live mouse or keyboard events.
            injector.stop();
            // After stop(), calling move_pointer_absolute must fail rather than posting to desktop.
            assert!(matches!(
                injector.move_pointer_absolute(0, 0),
                Err(InputError::BackendUnavailable(_))
            ));
        } else {
            match result {
                Err(InputError::PermissionDenied(msg)) => {
                    assert!(
                        msg.contains("Accessibility"),
                        "permission error should mention Accessibility: {msg}"
                    );
                }
                other => panic!("expected PermissionDenied when untrusted, got {other:?}"),
            }
        }
    }
}

#[test]
fn macos_cgevent_injector_connect_window_with_mode_validates_identity_and_bounds() {
    let valid_bounds = CgDisplayBounds::new(100.0, 120.0, 800.0, 600.0).unwrap();
    assert_eq!(
        MacOsWindowInputMode::default(),
        MacOsWindowInputMode::Background
    );

    for mode in [
        MacOsWindowInputMode::Background,
        MacOsWindowInputMode::Foreground,
    ] {
        assert!(matches!(
            MacOsCgEventInjector::connect_window_with_mode(0, 1234, valid_bounds, mode),
            Err(InputError::InvalidArgument(_))
        ));
        assert!(matches!(
            MacOsCgEventInjector::connect_window_with_mode(42, 0, valid_bounds, mode),
            Err(InputError::InvalidArgument(_))
        ));
        assert!(matches!(
            MacOsCgEventInjector::connect_window_with_mode(
                42,
                1234,
                CgDisplayBounds {
                    origin_x: 0.0,
                    origin_y: 0.0,
                    width: 0.0,
                    height: 100.0,
                },
                mode,
            ),
            Err(InputError::InvalidArgument(_))
        ));
    }
}

#[test]
fn cursor_reveal_tracker_reveals_on_start_after_typing_and_when_hidden_with_cooldown() {
    let mut tracker = MacOsCursorRevealTracker::new();

    // First pointer event of a desktop session always reveals once.
    assert!(tracker.should_reveal(10, Some(true)));
    // Steady-state motion while visible must not emit redundant reveal calls.
    assert!(!tracker.should_reveal(18, Some(true)));
    assert!(!tracker.should_reveal(200, Some(true)));
    assert!(!tracker.should_reveal(400, None));

    // Typing marks the cursor as potentially obscured and reveals immediately on next motion
    // without waiting for the cooldown window.
    tracker.mark_keyboard_activity();
    assert!(tracker.should_reveal(405, Some(true)));
    assert!(!tracker.should_reveal(412, Some(true)));

    // Explicitly hidden cursor (`Some(false)`, e.g. ref-counted CGDisplayHideCursor) respects
    // cooldown to avoid IPC bursts, then retries cleanly until WindowServer reports visible.
    assert!(!tracker.should_reveal(405 + CURSOR_REVEAL_MIN_INTERVAL_MS - 1, Some(false)));
    assert!(tracker.should_reveal(405 + CURSOR_REVEAL_MIN_INTERVAL_MS, Some(false)));
    assert!(!tracker.should_reveal(405 + CURSOR_REVEAL_MIN_INTERVAL_MS + 10, Some(false)));
    assert!(tracker.should_reveal(405 + CURSOR_REVEAL_MIN_INTERVAL_MS * 2, Some(false)));
    assert!(!tracker.should_reveal(405 + CURSOR_REVEAL_MIN_INTERVAL_MS * 3, Some(true)));
}
