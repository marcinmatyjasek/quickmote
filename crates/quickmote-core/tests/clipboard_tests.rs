use quickmote_core::clipboard::{
    ClipboardBackend, ClipboardSyncEngine, FakeClipboardBackend, OutboundClipboardUpdate,
    SystemClipboardBackend, MAX_CLIPBOARD_SYNC_BYTES,
};
use quickmote_core::error::MvpError;

#[test]
fn bidirectional_sync_between_two_peers_never_loops() {
    let mut host = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 1, true);
    let mut client = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 2, true);

    // 1. Client copies UTF-8 text including Polish diacritics
    client
        .backend_mut()
        .set_external_text(Some("Zażółć gęślą jaźń — Quickmote!".to_string()));

    let update = client
        .poll_local_change()
        .expect("client poll should succeed")
        .expect("client should emit outbound clipboard update");
    assert_eq!(
        update,
        OutboundClipboardUpdate {
            seq: 1,
            origin_id: 2,
            text: "Zażółć gęślą jaźń — Quickmote!".to_string(),
        }
    );

    // Polling client again without changes emits nothing
    assert_eq!(client.poll_local_change().unwrap(), None);

    // 2. Host applies remote update from client
    let applied = host
        .apply_remote_update(update.seq, update.origin_id, &update.text)
        .expect("host apply should succeed");
    assert!(applied);
    assert_eq!(
        host.backend().current_text.as_deref(),
        Some("Zażółć gęślą jaźń — Quickmote!")
    );
    assert_eq!(host.backend().write_count, 1);

    // 3. Host polls immediately after applying remote update -> MUST NOT echo back!
    assert_eq!(host.poll_local_change().unwrap(), None);

    // 4. Host user copies new text -> syncs back to client
    host.backend_mut()
        .set_external_text(Some("Response from host".to_string()));
    let host_update = host
        .poll_local_change()
        .unwrap()
        .expect("host should emit new update");
    assert_eq!(host_update.origin_id, 1);
    assert_eq!(host_update.seq, 1);
    assert_eq!(host_update.text, "Response from host");

    assert!(client
        .apply_remote_update(host_update.seq, host_update.origin_id, &host_update.text)
        .unwrap());
    assert_eq!(
        client.backend().current_text.as_deref(),
        Some("Response from host")
    );
    // Client does not echo host's update back
    assert_eq!(client.poll_local_change().unwrap(), None);
}

#[test]
fn self_origin_and_duplicate_hash_updates_are_ignored() {
    let mut engine = ClipboardSyncEngine::new(
        FakeClipboardBackend::new(Some("already here".to_string())),
        42,
        true,
    );

    // Self-echo guard: origin_id == local_origin_id
    let applied_self = engine
        .apply_remote_update(1, 42, "something new")
        .expect("self echo should not error");
    assert!(!applied_self);
    assert_eq!(engine.backend().write_count, 0);

    // Duplicate content already in local clipboard: no redundant write
    let applied_dup = engine
        .apply_remote_update(2, 99, "already here")
        .expect("duplicate check should not error");
    assert!(!applied_dup);
    assert_eq!(engine.backend().write_count, 0);
}

#[test]
fn disabling_clipboard_permission_blocks_both_directions_live() {
    let mut engine = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 1, true);
    engine
        .backend_mut()
        .set_external_text(Some("before revoke".to_string()));
    assert!(engine.poll_local_change().unwrap().is_some());

    // Live permission revocation
    engine.set_enabled(false);
    assert!(!engine.is_enabled());

    // Local changes do not leave the device
    engine
        .backend_mut()
        .set_external_text(Some("secret local copy".to_string()));
    assert_eq!(engine.poll_local_change().unwrap(), None);

    // Incoming remote updates are ignored
    let applied = engine.apply_remote_update(5, 2, "remote payload").unwrap();
    assert!(!applied);
    assert_eq!(
        engine.backend().current_text.as_deref(),
        Some("secret local copy")
    );

    // Re-enabling resumes synchronization
    engine.set_enabled(true);
    let update = engine
        .poll_local_change()
        .unwrap()
        .expect("re-enabled clipboard should emit pending change");
    assert_eq!(update.text, "secret local copy");
}

#[test]
fn oversized_payloads_are_rejected_in_both_directions() {
    assert_eq!(MAX_CLIPBOARD_SYNC_BYTES, 1024 * 1024);
    let oversized = "a".repeat(MAX_CLIPBOARD_SYNC_BYTES + 1);

    let mut engine = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 1, true);
    let remote_err = engine
        .apply_remote_update(1, 2, &oversized)
        .expect_err("oversized remote payload must fail");
    assert!(matches!(remote_err, MvpError::Clipboard(_)));
    assert_eq!(engine.backend().write_count, 0);

    engine.backend_mut().set_external_text(Some(oversized));
    let local_err = engine
        .poll_local_change()
        .expect_err("oversized local payload must fail");
    assert!(matches!(local_err, MvpError::Clipboard(_)));
}

#[test]
fn system_clipboard_backend_is_constructible_and_implements_trait() {
    fn assert_backend<B: ClipboardBackend>(_b: B) {}
    assert_backend(SystemClipboardBackend::new());
}

#[test]
fn boundary_payload_and_repeated_value_after_change_sync_correctly() {
    let exact_limit = "x".repeat(MAX_CLIPBOARD_SYNC_BYTES);
    let mut engine = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 1, true);
    assert!(engine.apply_remote_update(1, 2, &exact_limit).unwrap());

    // Switching back to an earlier value after an intermediate change must still emit an update
    engine
        .backend_mut()
        .set_external_text(Some("alpha".to_string()));
    let u1 = engine.poll_local_change().unwrap().unwrap();
    assert_eq!(u1.text, "alpha");

    engine
        .backend_mut()
        .set_external_text(Some("beta".to_string()));
    let u2 = engine.poll_local_change().unwrap().unwrap();
    assert_eq!(u2.text, "beta");

    engine
        .backend_mut()
        .set_external_text(Some("alpha".to_string()));
    let u3 = engine.poll_local_change().unwrap().unwrap();
    assert_eq!(u3.text, "alpha");
    assert_eq!(u3.seq, 3);
}
