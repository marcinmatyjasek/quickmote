use std::sync::{Arc, Mutex};

use quickmote_input::{
    evdev, FakeInputInjector, InputBackendKind, InputError, InputInjector, NoopInputInjector,
    RecordedInputAction,
};
use quickmote_protocol::{ButtonState, InputEventPayload, KeyState, ModifierFlags, MouseButton};

#[test]
fn input_backend_kind_as_str_matches_expected_names() {
    assert_eq!(
        InputBackendKind::MutterRemoteDesktop.as_str(),
        "mutter-remote-desktop"
    );
    assert_eq!(
        InputBackendKind::XdgRemoteDesktopPortal.as_str(),
        "xdg-remote-desktop-portal"
    );
    assert_eq!(InputBackendKind::Fake.as_str(), "fake");
    assert_eq!(InputBackendKind::Disabled.as_str(), "disabled");
}

#[test]
fn fake_injector_tracks_pointer_position_and_moves() {
    let mut fake = FakeInputInjector::new();
    assert_eq!(fake.backend_kind(), InputBackendKind::Fake);
    assert_eq!(fake.pointer_position(), (0, 0));

    fake.move_pointer_absolute(12_345, 54_321).unwrap();
    fake.move_pointer_absolute(32_768, 32_768).unwrap();

    assert_eq!(fake.pointer_position(), (32_768, 32_768));
    assert_eq!(fake.pointer_moves(), 2);
    assert_eq!(
        fake.actions(),
        &[
            RecordedInputAction::MovePointer {
                x_norm: 12_345,
                y_norm: 54_321,
            },
            RecordedInputAction::MovePointer {
                x_norm: 32_768,
                y_norm: 32_768,
            },
        ]
    );
}

#[test]
fn fake_injector_tracks_mouse_buttons_clicks_and_callback() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);

    let mut fake =
        FakeInputInjector::new().with_click_callback(Box::new(move |btn, state, x, y| {
            seen_clone.lock().unwrap().push((btn, state, x, y));
        }));

    fake.mouse_button(MouseButton::Left, ButtonState::Pressed, 1000, 2000)
        .unwrap();
    assert!(fake.pressed_buttons().contains(&MouseButton::Left));
    assert_eq!(fake.pointer_position(), (1000, 2000));
    assert_eq!(fake.clicks(), 1);
    assert_eq!(fake.mouse_button_events(), 1);

    fake.mouse_button(MouseButton::Left, ButtonState::Released, 1000, 2000)
        .unwrap();
    assert!(fake.pressed_buttons().is_empty());
    assert_eq!(fake.clicks(), 1);
    assert_eq!(fake.mouse_button_events(), 2);

    let logged = seen.lock().unwrap().clone();
    assert_eq!(
        logged,
        vec![
            (MouseButton::Left, ButtonState::Pressed, 1000, 2000),
            (MouseButton::Left, ButtonState::Released, 1000, 2000),
        ]
    );
}

#[test]
fn fake_injector_accumulates_scroll_deltas() {
    let mut fake = FakeInputInjector::new();
    fake.scroll(120, -240).unwrap();
    fake.scroll(-60, 120).unwrap();

    assert_eq!(fake.total_scroll(), (60, -120));
    assert_eq!(fake.scrolls(), 2);
}

#[test]
fn fake_injector_tracks_pressed_keys_and_repeat() {
    let mut fake = FakeInputInjector::new();
    fake.key_event(evdev::KEY_LEFTCTRL, KeyState::Pressed, ModifierFlags::CTRL)
        .unwrap();
    fake.key_event(evdev::KEY_C, KeyState::Pressed, ModifierFlags::CTRL)
        .unwrap();
    fake.key_event(evdev::KEY_C, KeyState::Repeat, ModifierFlags::CTRL)
        .unwrap();

    assert!(fake.pressed_keys().contains(&evdev::KEY_LEFTCTRL));
    assert!(fake.pressed_keys().contains(&evdev::KEY_C));
    assert_eq!(fake.key_events(), 3);

    fake.key_event(evdev::KEY_C, KeyState::Released, ModifierFlags::CTRL)
        .unwrap();
    assert!(!fake.pressed_keys().contains(&evdev::KEY_C));
    assert!(fake.pressed_keys().contains(&evdev::KEY_LEFTCTRL));
}

#[test]
fn fake_injector_tracks_unicode_text_and_rejects_empty() {
    let mut fake = FakeInputInjector::new();
    fake.unicode_text("zażółć gęślą jaźń").unwrap();
    assert_eq!(fake.typed_texts(), &["zażółć gęślą jaźń".to_owned()]);
    assert_eq!(fake.unicode_events(), 1);

    let err = fake.unicode_text("").unwrap_err();
    assert!(matches!(err, InputError::InvalidArgument(_)));
}

#[test]
fn fake_injector_release_all_clears_held_keys_and_buttons() {
    let mut fake = FakeInputInjector::new();
    fake.mouse_button(MouseButton::Right, ButtonState::Pressed, 10, 20)
        .unwrap();
    fake.key_event(
        evdev::KEY_LEFTSHIFT,
        KeyState::Pressed,
        ModifierFlags::SHIFT,
    )
    .unwrap();
    fake.key_event(evdev::KEY_A, KeyState::Pressed, ModifierFlags::SHIFT)
        .unwrap();

    assert_eq!(fake.pressed_buttons().len(), 1);
    assert_eq!(fake.pressed_keys().len(), 2);

    fake.release_all().unwrap();
    assert!(fake.pressed_buttons().is_empty());
    assert!(fake.pressed_keys().is_empty());
    assert_eq!(fake.release_alls(), 1);

    fake.stop();
    assert!(fake.is_stopped());
}

#[test]
fn apply_event_dispatches_all_five_protocol_payload_variants() {
    let mut fake = FakeInputInjector::new();

    fake.apply_event(&InputEventPayload::MouseButton {
        button: MouseButton::Middle,
        state: ButtonState::Pressed,
        x_norm: 4000,
        y_norm: 5000,
    })
    .unwrap();
    fake.apply_event(&InputEventPayload::MouseScroll {
        dx_120: 0,
        dy_120: 120,
    })
    .unwrap();
    fake.apply_event(&InputEventPayload::KeyEvent {
        evdev_code: evdev::KEY_ENTER,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::empty(),
    })
    .unwrap();
    fake.apply_event(&InputEventPayload::UnicodeText {
        text: "Łódź".to_owned(),
    })
    .unwrap();
    fake.apply_event(&InputEventPayload::ReleaseAll).unwrap();

    assert_eq!(fake.clicks(), 1);
    assert_eq!(fake.scrolls(), 1);
    assert_eq!(fake.key_events(), 1);
    assert_eq!(fake.unicode_events(), 1);
    assert_eq!(fake.release_alls(), 1);
    assert!(fake.pressed_buttons().is_empty());
    assert!(fake.pressed_keys().is_empty());
}

#[test]
fn noop_injector_accepts_all_operations_as_disabled() {
    let mut noop = NoopInputInjector::new();
    assert_eq!(noop.backend_kind(), InputBackendKind::Disabled);

    noop.move_pointer_absolute(100, 200).unwrap();
    noop.mouse_button(MouseButton::Left, ButtonState::Pressed, 100, 200)
        .unwrap();
    noop.scroll(120, -120).unwrap();
    noop.key_event(evdev::KEY_A, KeyState::Pressed, ModifierFlags::empty())
        .unwrap();
    noop.unicode_text("ą").unwrap();
    noop.release_all().unwrap();
    noop.stop();
}
