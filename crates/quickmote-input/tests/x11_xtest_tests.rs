use quickmote_input::{
    evdev, evdev_to_x11_keycode, mouse_button_to_x11, normalized_to_x11_pixel,
    scroll_delta_to_x11_clicks, InputBackendKind, InputError, X11XTestConfig, X11XTestInjector,
    MAX_X11_SCROLL_CLICKS,
};
use quickmote_protocol::MouseButton;

#[test]
fn backend_kind_x11_xtest_canonical_string() {
    assert_eq!(InputBackendKind::X11XTest.as_str(), "x11-xtest");
}

#[test]
fn normalized_to_x11_pixel_maps_endpoints_midpoints_and_edge_extents() {
    assert_eq!(normalized_to_x11_pixel(0, 1920), 0);
    assert_eq!(normalized_to_x11_pixel(u16::MAX, 1920), 1919);
    assert_eq!(normalized_to_x11_pixel(32_768, 1920), 960);

    assert_eq!(normalized_to_x11_pixel(0, 1080), 0);
    assert_eq!(normalized_to_x11_pixel(u16::MAX, 1080), 1079);
    assert_eq!(normalized_to_x11_pixel(32_768, 1080), 540);

    // Degenerate extents safely clamp to 0
    assert_eq!(normalized_to_x11_pixel(0, 0), 0);
    assert_eq!(normalized_to_x11_pixel(u16::MAX, 0), 0);
    assert_eq!(normalized_to_x11_pixel(u16::MAX, 1), 0);
    assert_eq!(normalized_to_x11_pixel(u16::MAX, 2), 1);
}

#[test]
fn evdev_to_x11_keycode_applies_offset_and_rejects_out_of_range() {
    assert_eq!(evdev_to_x11_keycode(0), None);
    assert_eq!(evdev_to_x11_keycode(evdev::KEY_ESC), Some(9));
    assert_eq!(evdev_to_x11_keycode(evdev::KEY_A), Some(38));
    assert_eq!(evdev_to_x11_keycode(evdev::KEY_ENTER), Some(36));
    assert_eq!(evdev_to_x11_keycode(evdev::KEY_LEFTSHIFT), Some(50));
    assert_eq!(evdev_to_x11_keycode(247), Some(255));
    assert_eq!(evdev_to_x11_keycode(248), None);
    assert_eq!(evdev_to_x11_keycode(u16::MAX), None);
}

#[test]
fn mouse_button_to_x11_maps_all_five_buttons() {
    assert_eq!(mouse_button_to_x11(MouseButton::Left), 1);
    assert_eq!(mouse_button_to_x11(MouseButton::Middle), 2);
    assert_eq!(mouse_button_to_x11(MouseButton::Right), 3);
    assert_eq!(mouse_button_to_x11(MouseButton::Back), 8);
    assert_eq!(mouse_button_to_x11(MouseButton::Forward), 9);
}

#[test]
fn scroll_delta_to_x11_clicks_handles_zero_small_detents_and_clamping() {
    assert_eq!(scroll_delta_to_x11_clicks(0), (0, 0));

    // Any non-zero delta emits at least 1 click in the corresponding direction
    assert_eq!(scroll_delta_to_x11_clicks(1), (1, 0));
    assert_eq!(scroll_delta_to_x11_clicks(-1), (0, 1));
    assert_eq!(scroll_delta_to_x11_clicks(15), (1, 0));
    assert_eq!(scroll_delta_to_x11_clicks(-15), (0, 1));

    // Standard 120-unit detents
    assert_eq!(scroll_delta_to_x11_clicks(120), (1, 0));
    assert_eq!(scroll_delta_to_x11_clicks(-120), (0, 1));
    assert_eq!(scroll_delta_to_x11_clicks(240), (2, 0));
    assert_eq!(scroll_delta_to_x11_clicks(-360), (0, 3));

    // Clamped to MAX_X11_SCROLL_CLICKS including i32 extremes
    assert_eq!(
        scroll_delta_to_x11_clicks(120 * 50),
        (MAX_X11_SCROLL_CLICKS, 0)
    );
    assert_eq!(
        scroll_delta_to_x11_clicks(-120 * 50),
        (0, MAX_X11_SCROLL_CLICKS)
    );
    assert_eq!(
        scroll_delta_to_x11_clicks(i32::MAX),
        (MAX_X11_SCROLL_CLICKS, 0)
    );
    assert_eq!(
        scroll_delta_to_x11_clicks(i32::MIN),
        (0, MAX_X11_SCROLL_CLICKS)
    );
}

#[test]
fn config_validation_rejects_empty_display_nul_and_zero_dimensions() {
    assert!(matches!(
        X11XTestConfig::new("", 1920, 1080).validate(),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        X11XTestConfig::new("   ", 1920, 1080).validate(),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        X11XTestConfig::new(":97\0bad", 1920, 1080).validate(),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        X11XTestConfig::new(":97", 0, 1080).validate(),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        X11XTestConfig::new(":97", 1920, 0).validate(),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(X11XTestConfig::new(":97", 1920, 1080).validate().is_ok());

    // `connect` also surfaces validation failures before attempting platform/display setup
    assert!(matches!(
        X11XTestInjector::connect(X11XTestConfig::new("", 1920, 1080)),
        Err(InputError::InvalidArgument(_))
    ));
    assert!(matches!(
        X11XTestInjector::connect(X11XTestConfig::new(":97", 0, 1080)),
        Err(InputError::InvalidArgument(_))
    ));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn connect_returns_unsupported_platform_on_non_linux() {
    let err = X11XTestInjector::connect(X11XTestConfig::new(":97", 1920, 1080))
        .expect_err("non-Linux connect must return UnsupportedPlatform");
    assert!(matches!(err, InputError::UnsupportedPlatform(_)));
}

#[cfg(target_os = "linux")]
#[test]
fn connect_returns_backend_unavailable_for_unreachable_display() {
    let err = X11XTestInjector::connect(X11XTestConfig::new(":999999", 1920, 1080))
        .expect_err("unreachable display must return BackendUnavailable");
    assert!(matches!(err, InputError::BackendUnavailable(_)));
}
