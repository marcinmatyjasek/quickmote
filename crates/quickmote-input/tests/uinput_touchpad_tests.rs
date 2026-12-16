use quickmote_input::uinput_touchpad::{
    ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y,
    BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_QUADTAP, BTN_TOOL_QUINTTAP, BTN_TOOL_TRIPLETAP,
    BTN_TOUCH, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT,
};
use quickmote_input::{
    FakeInputInjector, InputError, InputInjector, NoopInputInjector, RawInputEvent,
    RecordedInputAction, TouchpadSlotState, TOUCHPAD_HEIGHT_UNITS, TOUCHPAD_RESOLUTION_PER_MM,
    TOUCHPAD_WIDTH_UNITS,
};
use quickmote_protocol::{InputEventPayload, TouchpadContact};

#[cfg(not(target_os = "linux"))]
use quickmote_input::UinputTouchpad;

#[test]
fn geometry_constants_and_scaling_match_macbook_trackpad() {
    assert_eq!(TOUCHPAD_WIDTH_UNITS, 13_000);
    assert_eq!(TOUCHPAD_HEIGHT_UNITS, 8_000);
    assert_eq!(TOUCHPAD_RESOLUTION_PER_MM, 100);

    assert_eq!(TouchpadSlotState::scale_x(0), 0);
    assert_eq!(TouchpadSlotState::scale_x(32_768), 6_500);
    assert_eq!(TouchpadSlotState::scale_x(u16::MAX), 13_000);

    assert_eq!(TouchpadSlotState::scale_y(0), 0);
    assert_eq!(TouchpadSlotState::scale_y(32_768), 4_000);
    assert_eq!(TouchpadSlotState::scale_y(u16::MAX), 8_000);
}

#[test]
fn two_finger_down_move_and_lift_emits_exact_mt_b_sequence() {
    let mut state = TouchpadSlotState::default();

    // Pass contacts out of slot order to verify deterministic slot sorting.
    let down = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 1,
                x_norm: 49_151,
                y_norm: 32_768,
            },
            TouchpadContact {
                slot: 0,
                x_norm: 16_384,
                y_norm: 32_768,
            },
        ])
        .unwrap();

    let x0 = TouchpadSlotState::scale_x(16_384);
    let y0 = TouchpadSlotState::scale_y(32_768);
    let x1 = TouchpadSlotState::scale_x(49_151);
    let y1 = TouchpadSlotState::scale_y(32_768);

    assert_eq!(
        down,
        vec![
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 0),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, 1),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_X, x0),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y0),
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 1),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, 2),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_X, x1),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y1),
            RawInputEvent::new(EV_ABS, ABS_X, x0),
            RawInputEvent::new(EV_ABS, ABS_Y, y0),
            RawInputEvent::new(EV_KEY, BTN_TOUCH, 1),
            RawInputEvent::new(EV_KEY, BTN_TOOL_DOUBLETAP, 1),
            RawInputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    );
    assert_eq!(state.active_count(), 2);
    assert!(state.is_touch_down());

    // Move both fingers vertically only (X unchanged, Y changed).
    let moved = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 0,
                x_norm: 16_384,
                y_norm: 16_384,
            },
            TouchpadContact {
                slot: 1,
                x_norm: 49_151,
                y_norm: 16_384,
            },
        ])
        .unwrap();

    let y_moved = TouchpadSlotState::scale_y(16_384);
    assert_eq!(
        moved,
        vec![
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 0),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y_moved),
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 1),
            RawInputEvent::new(EV_ABS, ABS_MT_POSITION_Y, y_moved),
            RawInputEvent::new(EV_ABS, ABS_Y, y_moved),
            RawInputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    );

    // Repeating identical coordinates emits no redundant events.
    let unchanged = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 0,
                x_norm: 16_384,
                y_norm: 16_384,
            },
            TouchpadContact {
                slot: 1,
                x_norm: 49_151,
                y_norm: 16_384,
            },
        ])
        .unwrap();
    assert!(unchanged.is_empty());

    // Lift both fingers.
    let lift = state.diff_to_events(&[]).unwrap();
    assert_eq!(
        lift,
        vec![
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 0),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1),
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 1),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1),
            RawInputEvent::new(EV_KEY, BTN_TOUCH, 0),
            RawInputEvent::new(EV_KEY, BTN_TOOL_DOUBLETAP, 0),
            RawInputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    );
    assert_eq!(state.active_count(), 0);
    assert!(!state.is_touch_down());
}

#[test]
fn three_finger_to_two_finger_to_lift_transitions_tools_and_single_touch_mirror() {
    let mut state = TouchpadSlotState::new();

    let three_down = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 0,
                x_norm: 10_000,
                y_norm: 20_000,
            },
            TouchpadContact {
                slot: 1,
                x_norm: 30_000,
                y_norm: 25_000,
            },
            TouchpadContact {
                slot: 2,
                x_norm: 50_000,
                y_norm: 30_000,
            },
        ])
        .unwrap();

    assert!(three_down.contains(&RawInputEvent::new(EV_KEY, BTN_TOUCH, 1)));
    assert!(three_down.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_TRIPLETAP, 1)));
    assert_eq!(
        three_down.last(),
        Some(&RawInputEvent::new(EV_SYN, SYN_REPORT, 0))
    );

    // Lift slot 0 so slots 1 and 2 remain; ABS_X/ABS_Y should now mirror slot 1, and
    // BTN_TOOL_TRIPLETAP should switch mutually exclusively to BTN_TOOL_DOUBLETAP.
    let two_remaining = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 1,
                x_norm: 30_000,
                y_norm: 25_000,
            },
            TouchpadContact {
                slot: 2,
                x_norm: 50_000,
                y_norm: 30_000,
            },
        ])
        .unwrap();

    let x1 = TouchpadSlotState::scale_x(30_000);
    let y1 = TouchpadSlotState::scale_y(25_000);

    assert_eq!(
        two_remaining,
        vec![
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 0),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1),
            RawInputEvent::new(EV_ABS, ABS_X, x1),
            RawInputEvent::new(EV_ABS, ABS_Y, y1),
            RawInputEvent::new(EV_KEY, BTN_TOOL_TRIPLETAP, 0),
            RawInputEvent::new(EV_KEY, BTN_TOOL_DOUBLETAP, 1),
            RawInputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    );
    assert_eq!(state.active_count(), 2);

    // Lift remaining two fingers.
    let all_lifted = state.diff_to_events(&[]).unwrap();
    assert_eq!(
        all_lifted,
        vec![
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 1),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1),
            RawInputEvent::new(EV_ABS, ABS_MT_SLOT, 2),
            RawInputEvent::new(EV_ABS, ABS_MT_TRACKING_ID, -1),
            RawInputEvent::new(EV_KEY, BTN_TOUCH, 0),
            RawInputEvent::new(EV_KEY, BTN_TOOL_DOUBLETAP, 0),
            RawInputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    );
    assert_eq!(state.active_count(), 0);
    assert!(!state.is_touch_down());
}

#[test]
fn one_four_and_five_finger_tool_codes_are_mutually_exclusive() {
    let mut state = TouchpadSlotState::new();

    let one = state
        .diff_to_events(&[TouchpadContact {
            slot: 0,
            x_norm: 1_000,
            y_norm: 2_000,
        }])
        .unwrap();
    assert!(one.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_FINGER, 1)));

    let four = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 0,
                x_norm: 1_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 1,
                x_norm: 10_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 2,
                x_norm: 20_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 3,
                x_norm: 30_000,
                y_norm: 2_000,
            },
        ])
        .unwrap();
    assert!(four.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_FINGER, 0)));
    assert!(four.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_QUADTAP, 1)));

    let five = state
        .diff_to_events(&[
            TouchpadContact {
                slot: 0,
                x_norm: 1_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 1,
                x_norm: 10_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 2,
                x_norm: 20_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 3,
                x_norm: 30_000,
                y_norm: 2_000,
            },
            TouchpadContact {
                slot: 4,
                x_norm: 40_000,
                y_norm: 2_000,
            },
        ])
        .unwrap();
    assert!(five.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_QUADTAP, 0)));
    assert!(five.contains(&RawInputEvent::new(EV_KEY, BTN_TOOL_QUINTTAP, 1)));
}

#[test]
fn empty_release_when_idle_is_idempotent_noop() {
    let mut state = TouchpadSlotState::new();
    assert!(state.diff_to_events(&[]).unwrap().is_empty());

    let _ = state
        .diff_to_events(&[TouchpadContact {
            slot: 0,
            x_norm: 5_000,
            y_norm: 5_000,
        }])
        .unwrap();
    assert!(!state.diff_to_events(&[]).unwrap().is_empty());
    // Subsequent empty releases must produce zero events.
    assert!(state.diff_to_events(&[]).unwrap().is_empty());
    assert!(state.diff_to_events(&[]).unwrap().is_empty());
}

#[test]
fn validation_rejects_too_many_contacts_out_of_range_slot_and_duplicates() {
    let mut state = TouchpadSlotState::new();
    // Seed an active slot so we can verify failed validation leaves state intact.
    let _ = state
        .diff_to_events(&[TouchpadContact {
            slot: 0,
            x_norm: 10_000,
            y_norm: 10_000,
        }])
        .unwrap();

    let too_many = (0u8..6)
        .map(|slot| TouchpadContact {
            slot: slot % 5,
            x_norm: 1_000,
            y_norm: 1_000,
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        state.diff_to_events(&too_many),
        Err(InputError::InvalidArgument(_))
    ));

    let out_of_range = [TouchpadContact {
        slot: 5,
        x_norm: 1_000,
        y_norm: 1_000,
    }];
    assert!(matches!(
        state.diff_to_events(&out_of_range),
        Err(InputError::InvalidArgument(_))
    ));

    let duplicate_slot = [
        TouchpadContact {
            slot: 2,
            x_norm: 1_000,
            y_norm: 1_000,
        },
        TouchpadContact {
            slot: 2,
            x_norm: 2_000,
            y_norm: 2_000,
        },
    ];
    assert!(matches!(
        state.diff_to_events(&duplicate_slot),
        Err(InputError::InvalidArgument(_))
    ));

    // Original active slot must remain intact after rejected frames.
    assert_eq!(state.active_count(), 1);
    assert!(state.is_touch_down());
}

#[test]
fn fake_injector_applies_and_records_touchpad_frames() {
    let mut fake = FakeInputInjector::new();
    assert!(fake.supports_touchpad_multitouch());

    let contacts = vec![
        TouchpadContact {
            slot: 0,
            x_norm: 12_000,
            y_norm: 24_000,
        },
        TouchpadContact {
            slot: 1,
            x_norm: 36_000,
            y_norm: 24_000,
        },
    ];
    fake.apply_event(&InputEventPayload::TouchpadFrame {
        contacts: contacts.clone(),
    })
    .unwrap();
    fake.apply_event(&InputEventPayload::TouchpadFrame {
        contacts: Vec::new(),
    })
    .unwrap();

    assert_eq!(fake.touchpad_frames(), 2);
    assert_eq!(
        fake.actions(),
        &[
            RecordedInputAction::TouchpadFrame { contacts },
            RecordedInputAction::TouchpadFrame {
                contacts: Vec::new(),
            },
        ]
    );

    let mut noop = NoopInputInjector::new();
    assert!(!noop.supports_touchpad_multitouch());
    noop.apply_event(&InputEventPayload::TouchpadFrame {
        contacts: Vec::new(),
    })
    .unwrap();
}

#[cfg(not(target_os = "linux"))]
#[test]
fn uinput_touchpad_open_returns_unsupported_platform_on_non_linux() {
    let err = UinputTouchpad::open().unwrap_err();
    assert!(matches!(err, InputError::UnsupportedPlatform(_)));
}
