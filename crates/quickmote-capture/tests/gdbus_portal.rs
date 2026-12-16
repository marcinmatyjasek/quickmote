use quickmote_capture::{
    CaptureError, GdbusPortalArgsBuilder, ParsedPortalStart, PersistMode, PortalCursorMode,
    PortalSessionRequest, PortalSourceType,
};

#[test]
fn gdbus_builder_constructs_exact_screencast_dbus_arguments() {
    let create_args =
        GdbusPortalArgsBuilder::create_session_args("req_1", "sess_1").expect("create args");
    assert_eq!(
        create_args,
        vec![
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.ScreenCast.CreateSession",
            "{'handle_token': <'req_1'>, 'session_handle_token': <'sess_1'>}",
        ]
    );

    let req = PortalSessionRequest {
        profile: "ubuntu".into(),
        source_types: vec![PortalSourceType::Monitor, PortalSourceType::Virtual],
        cursor_mode: PortalCursorMode::Embedded,
        persist_mode: PersistMode::UntilRevoked,
        allow_interactive_fallback: false,
    };

    let select_without_token = GdbusPortalArgsBuilder::select_sources_args(
        "/org/freedesktop/portal/desktop/session/1_42/sess_1",
        "req_2",
        &req,
        None,
    )
    .expect("select without token");
    assert_eq!(
        select_without_token,
        vec![
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.ScreenCast.SelectSources",
            "/org/freedesktop/portal/desktop/session/1_42/sess_1",
            "{'handle_token': <'req_2'>, 'types': <uint32 5>, 'cursor_mode': <uint32 2>, 'persist_mode': <uint32 2>}",
        ]
    );

    let select_with_token = GdbusPortalArgsBuilder::select_sources_args(
        "/org/freedesktop/portal/desktop/session/1_42/sess_1",
        "req_3",
        &req,
        Some("restore-tok-99"),
    )
    .expect("select with token");
    assert_eq!(
        select_with_token.last().map(String::as_str),
        Some(
            "{'handle_token': <'req_3'>, 'types': <uint32 5>, 'cursor_mode': <uint32 2>, 'persist_mode': <uint32 2>, 'restore_token': <'restore-tok-99'>}"
        )
    );

    let start_args = GdbusPortalArgsBuilder::start_args(
        "/org/freedesktop/portal/desktop/session/1_42/sess_1",
        "req_4",
        "",
    )
    .expect("start args");
    assert_eq!(
        start_args,
        vec![
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.ScreenCast.Start",
            "/org/freedesktop/portal/desktop/session/1_42/sess_1",
            "",
            "{'handle_token': <'req_4'>}",
        ]
    );

    let remote_args = GdbusPortalArgsBuilder::open_pipewire_remote_args(
        "/org/freedesktop/portal/desktop/session/1_42/sess_1",
    )
    .expect("open pipewire remote args");
    assert_eq!(
        remote_args,
        vec![
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.ScreenCast.OpenPipeWireRemote",
            "/org/freedesktop/portal/desktop/session/1_42/sess_1",
            "{}",
        ]
    );
}

#[test]
fn gdbus_builder_rejects_unsafe_gvariant_characters_and_invalid_handles() {
    assert!(matches!(
        GdbusPortalArgsBuilder::create_session_args("bad'quote", "sess_1"),
        Err(CaptureError::InvalidConfig(_))
    ));
    for bad_path in [
        "relative/path",
        "/org/freedesktop//portal",
        "/org/freedesktop/portal/",
        "///",
    ] {
        assert!(
            matches!(
                GdbusPortalArgsBuilder::open_pipewire_remote_args(bad_path),
                Err(CaptureError::InvalidConfig(_))
            ),
            "expected invalid D-Bus object path error for `{bad_path}`"
        );
    }
    for bad_parent in [
        "--system",
        "-d",
        "x11:0x1234 --dest",
        "x11:0x1234\\n",
        "bad'quote",
    ] {
        assert!(
            matches!(
                GdbusPortalArgsBuilder::start_args(
                    "/org/freedesktop/portal/desktop/session/1_42/sess_1",
                    "req_4",
                    bad_parent,
                ),
                Err(CaptureError::InvalidConfig(_))
            ),
            "expected invalid parent_window error for `{bad_parent}`"
        );
    }
    // Valid non-empty XDG parent_window handles remain allowed
    let valid_start = GdbusPortalArgsBuilder::start_args(
        "/org/freedesktop/portal/desktop/session/1_42/sess_1",
        "req_4",
        "wayland:handle_1-a.b",
    )
    .expect("valid XDG parent_window should be accepted");
    assert_eq!(
        valid_start.get(9).map(String::as_str),
        Some("wayland:handle_1-a.b")
    );
}

#[test]
fn gdbus_parser_extracts_node_id_size_restore_token_and_response_errors() {
    let full = "(uint32 0, {'streams': <[(uint32 42, {'position': <(0, 0)>, 'size': <(1920, 1080)>, 'source_type': <uint32 1>})]>, 'restore_token': <'tok-xyz-123'>})";
    let parsed: ParsedPortalStart =
        GdbusPortalArgsBuilder::parse_start_response_gvariant(full).expect("parse full");
    assert_eq!(parsed.pipewire_node_id, 42);
    assert_eq!(parsed.width, Some(1920));
    assert_eq!(parsed.height, Some(1080));
    assert_eq!(parsed.restore_token.as_deref(), Some("tok-xyz-123"));

    let int32_size =
        "(uint32 0, {'streams': <[(uint32 55, {'size': <(int32 2560, int32 1440)>})]>})";
    let parsed_i32 = GdbusPortalArgsBuilder::parse_start_response_gvariant(int32_size)
        .expect("parse int32 size");
    assert_eq!(parsed_i32.pipewire_node_id, 55);
    assert_eq!(parsed_i32.width, Some(2560));
    assert_eq!(parsed_i32.height, Some(1440));

    let neg_size = "(uint32 0, {'streams': <[(uint32 56, {'size': <(int32 -1, int32 1080)>})]>})";
    let parsed_neg =
        GdbusPortalArgsBuilder::parse_start_response_gvariant(neg_size).expect("parse neg size");
    assert_eq!(parsed_neg.width, None);
    assert_eq!(parsed_neg.height, None);

    let minimal = "(0, {'streams': <[(77, {'source_type': <uint32 1>})]>})";
    let parsed_min =
        GdbusPortalArgsBuilder::parse_start_response_gvariant(minimal).expect("parse minimal");
    assert_eq!(parsed_min.pipewire_node_id, 77);
    assert_eq!(parsed_min.width, None);
    assert_eq!(parsed_min.height, None);
    assert_eq!(parsed_min.restore_token, None);

    let cancelled = "(uint32 1, {})";
    assert!(matches!(
        GdbusPortalArgsBuilder::parse_start_response_gvariant(cancelled),
        Err(CaptureError::PermissionDenied(_))
    ));

    let failed = "(uint32 2, {})";
    assert!(matches!(
        GdbusPortalArgsBuilder::parse_start_response_gvariant(failed),
        Err(CaptureError::BackendUnavailable(_))
    ));

    let obj_path = GdbusPortalArgsBuilder::parse_object_path_gvariant(
        "(objectpath '/org/freedesktop/portal/desktop/request/1_42/req_1',)",
    )
    .expect("parse objectpath");
    assert_eq!(
        obj_path,
        "/org/freedesktop/portal/desktop/request/1_42/req_1"
    );
}
