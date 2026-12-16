use quickmote_input::{
    char_to_xkb_keysym, evdev, format_bridge_command, normalized_to_pixel, parse_bridge_error_line,
    parse_bridge_ready_line, unicode_text_to_bridge_commands, BridgeCommand, BridgeReadyInfo,
    InputBackendKind, InputError, WaylandInputBackendPreference, WaylandInputConfig,
    WaylandRemoteDesktopInjector,
};
use quickmote_protocol::{ButtonState, KeyState, MouseButton};

#[test]
fn wayland_backend_preference_as_str_matches_expected_values() {
    assert_eq!(WaylandInputBackendPreference::Auto.as_str(), "auto");
    assert_eq!(
        WaylandInputBackendPreference::MutterDirect.as_str(),
        "mutter"
    );
    assert_eq!(WaylandInputBackendPreference::XdgPortal.as_str(), "portal");
}

#[test]
fn normalized_to_pixel_maps_endpoints_midpoint_and_degenerate_extents() {
    assert!((normalized_to_pixel(0, 1920) - 0.0).abs() < 1e-9);
    assert!((normalized_to_pixel(u16::MAX, 1920) - 1919.0).abs() < 1e-9);
    assert!((normalized_to_pixel(u16::MAX, 1080) - 1079.0).abs() < 1e-9);

    let mid = normalized_to_pixel(32_768, 1920);
    assert!((mid - 959.5146).abs() < 0.05, "unexpected midpoint {mid}");

    assert_eq!(normalized_to_pixel(32_768, 0), 0.0);
    assert_eq!(normalized_to_pixel(u16::MAX, 1), 0.0);
}

#[test]
fn format_bridge_command_encodes_all_command_variants() {
    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Move {
                x_norm: 0,
                y_norm: u16::MAX,
            },
            1920,
            1080,
        ),
        "MOVE 0.000 1079.000"
    );

    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Button {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x_norm: u16::MAX,
                y_norm: 0,
            },
            1920,
            1080,
        ),
        format!(
            "BUTTON {} 1 1919.000 0.000",
            MouseButton::Left.linux_evdev_code()
        )
    );

    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Button {
                button: MouseButton::Right,
                state: ButtonState::Released,
                x_norm: 0,
                y_norm: 0,
            },
            1920,
            1080,
        ),
        format!(
            "BUTTON {} 0 0.000 0.000",
            MouseButton::Right.linux_evdev_code()
        )
    );

    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Scroll {
                dx_120: -120,
                dy_120: 240,
            },
            1920,
            1080,
        ),
        "SCROLL -120 240"
    );

    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Key {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
            },
            1920,
            1080,
        ),
        "KEY 46 1"
    );
    assert_eq!(
        format_bridge_command(
            &BridgeCommand::Key {
                evdev_code: evdev::KEY_C,
                state: KeyState::Released,
            },
            1920,
            1080,
        ),
        "KEY 46 0"
    );

    assert_eq!(
        format_bridge_command(&BridgeCommand::ReleaseAll, 1920, 1080),
        "RELEASE_ALL"
    );
    assert_eq!(
        format_bridge_command(&BridgeCommand::Quit, 1920, 1080),
        "QUIT"
    );
}

#[test]
fn format_bridge_command_encodes_polish_keysyms_without_newlines() {
    let sym = char_to_xkb_keysym('ą');
    let press = format_bridge_command(
        &BridgeCommand::Keysym {
            keysym: sym,
            state: KeyState::Pressed,
        },
        1920,
        1080,
    );
    let release = format_bridge_command(
        &BridgeCommand::Keysym {
            keysym: sym,
            state: KeyState::Released,
        },
        1920,
        1080,
    );
    assert_eq!(press, format!("KEYSYM {sym} 1"));
    assert_eq!(release, format!("KEYSYM {sym} 0"));
    assert!(!press.contains('\n') && !press.contains('\r'));
}

#[test]
fn unicode_text_to_bridge_commands_neutralizes_newline_and_control_injection() {
    let malicious = "ą\nQUIT\r\0\x1bź";
    let cmds = unicode_text_to_bridge_commands(malicious);

    // Every formatted line must be strictly single-line and never emit a raw QUIT command.
    let lines: Vec<String> = cmds
        .iter()
        .map(|cmd| format_bridge_command(cmd, 1920, 1080))
        .collect();

    assert!(!lines.is_empty());
    for line in &lines {
        assert!(!line.contains('\n'));
        assert!(!line.contains('\r'));
        assert!(!line.starts_with("QUIT"));
        assert!(line.starts_with("KEYSYM ") || line.starts_with("KEY "));
    }

    // Verify Polish 'ą' and 'ź' were emitted as XKB keysym press+release pairs and '\n' became KEY_ENTER.
    assert!(cmds.contains(&BridgeCommand::Keysym {
        keysym: char_to_xkb_keysym('ą'),
        state: KeyState::Pressed,
    }));
    assert!(cmds.contains(&BridgeCommand::Keysym {
        keysym: char_to_xkb_keysym('ź'),
        state: KeyState::Released,
    }));
    assert!(cmds.contains(&BridgeCommand::Key {
        evdev_code: evdev::KEY_ENTER,
        state: KeyState::Pressed,
    }));
}

#[test]
fn parse_bridge_ready_line_parses_mutter_and_portal_with_token() {
    let mutter = parse_bridge_ready_line(
        "READY backend=mutter-remote-desktop used_restore_token=false restore_token=\n",
    )
    .unwrap();
    assert_eq!(
        mutter,
        BridgeReadyInfo {
            backend: InputBackendKind::MutterRemoteDesktop,
            used_restore_token: false,
            restore_token: None,
        }
    );

    let portal = parse_bridge_ready_line(
        "READY backend=xdg-remote-desktop-portal used_restore_token=true restore_token=tok-abc-123",
    )
    .unwrap();
    assert_eq!(
        portal,
        BridgeReadyInfo {
            backend: InputBackendKind::XdgRemoteDesktopPortal,
            used_restore_token: true,
            restore_token: Some("tok-abc-123".to_owned()),
        }
    );
}

#[test]
fn parse_bridge_ready_line_maps_error_lines_and_rejects_malformed() {
    let denied =
        parse_bridge_ready_line("ERROR code=permission_denied msg=user cancelled remote desktop")
            .unwrap_err();
    assert!(matches!(denied, InputError::PermissionDenied(_)));

    let unavail =
        parse_bridge_ready_line("ERROR code=backend_unavailable msg=no session bus available")
            .unwrap_err();
    assert!(matches!(unavail, InputError::BackendUnavailable(_)));

    let bad_prefix = parse_bridge_ready_line("HELLO world").unwrap_err();
    assert!(matches!(bad_prefix, InputError::BackendUnavailable(_)));

    let bad_backend = parse_bridge_ready_line("READY backend=unknown").unwrap_err();
    assert!(matches!(bad_backend, InputError::BackendUnavailable(_)));

    let bad_bool =
        parse_bridge_ready_line("READY backend=mutter-remote-desktop used_restore_token=maybe")
            .unwrap_err();
    assert!(matches!(bad_bool, InputError::InvalidArgument(_)));
}

#[test]
fn parse_bridge_error_line_extracts_code_and_message() {
    assert_eq!(
        parse_bridge_error_line("ERROR code=injection_failed msg=pipe broken\n"),
        Some(("injection_failed".to_owned(), "pipe broken".to_owned()))
    );
    assert_eq!(
        parse_bridge_error_line("ERROR code=permission_denied"),
        Some(("permission_denied".to_owned(), String::new()))
    );
    assert_eq!(
        parse_bridge_error_line("READY backend=mutter-remote-desktop"),
        None
    );
}

#[test]
fn wayland_injector_connect_rejects_zero_dimensions_and_non_linux_honestly() {
    let zero_cfg = WaylandInputConfig::new(0, 1080);
    let err = WaylandRemoteDesktopInjector::connect(zero_cfg).unwrap_err();
    assert!(matches!(err, InputError::InvalidArgument(_)));

    #[cfg(not(target_os = "linux"))]
    {
        let valid_cfg = WaylandInputConfig::new(1920, 1080);
        let err = WaylandRemoteDesktopInjector::connect(valid_cfg).unwrap_err();
        assert!(
            matches!(err, InputError::UnsupportedPlatform(_)),
            "expected UnsupportedPlatform on non-Linux host, got: {err}"
        );
    }
}
