use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_capture::{
    CaptureError, FileTokenStore, InMemoryTokenStore, RestoreTokenRecord, RestoreTokenStore,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "quickmote-capture-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn in_memory_token_store_roundtrips_and_validates_inputs() {
    let mut store = InMemoryTokenStore::new();

    assert_eq!(store.load("default").expect("missing profile"), None);

    store
        .save("default", "portal-token-v1")
        .expect("save initial token");
    assert_eq!(
        store.load("default").expect("load saved token"),
        Some("portal-token-v1".into())
    );

    let rec: RestoreTokenRecord = store
        .load_record("default")
        .expect("load record")
        .expect("record exists");
    assert_eq!(rec.profile, "default");
    assert_eq!(rec.token, "portal-token-v1");
    assert!(rec.updated_epoch_secs > 0);

    store
        .save("default", "portal-token-v2")
        .expect("overwrite token");
    assert_eq!(
        store.load("default").expect("load updated token"),
        Some("portal-token-v2".into())
    );

    store.clear("default").expect("clear existing token");
    assert_eq!(store.load("default").expect("load after clear"), None);
    store.clear("default").expect("clear missing is idempotent");

    for bad_token in ["", "   ", "bad\ntoken", "bad\0token"] {
        assert!(matches!(
            store.save("default", bad_token),
            Err(CaptureError::InvalidConfig(_))
        ));
    }
    for bad_profile in ["", ".", "..", "../escape", "sub/dir", "sub\\dir", ".hidden"] {
        assert!(matches!(
            store.save(bad_profile, "valid-token"),
            Err(CaptureError::InvalidConfig(_))
        ));
        assert!(matches!(
            store.load(bad_profile),
            Err(CaptureError::InvalidConfig(_))
        ));
        assert!(matches!(
            store.clear(bad_profile),
            Err(CaptureError::InvalidConfig(_))
        ));
    }
}

#[test]
fn file_token_store_persists_atomically_with_0600_permissions() {
    let dir = unique_temp_dir("token-store");
    let mut store = FileTokenStore::new(&dir);

    assert_eq!(store.load("workstation").expect("empty load"), None);

    store
        .save("workstation", "tok-first-123")
        .expect("save first token");
    store
        .save("workstation", "tok-rotated-456")
        .expect("atomic overwrite");

    // Re-open with a fresh FileTokenStore to prove persistence on disk.
    let reopened = FileTokenStore::new(&dir);
    assert_eq!(
        reopened.load("workstation").expect("reopened load"),
        Some("tok-rotated-456".into())
    );
    let record = reopened
        .load_record("workstation")
        .expect("reopened record")
        .expect("record present");
    assert_eq!(record.profile, "workstation");
    assert_eq!(record.token, "tok-rotated-456");
    assert!(record.updated_epoch_secs > 0);

    // Ensure no temporary files remain and file permissions are strictly 0600 on Unix.
    let entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read dir")
        .map(|e| e.expect("dir entry").path())
        .collect();
    assert_eq!(entries.len(), 1, "expected single persisted token file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&dir)
            .expect("stat token root dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "token store directory must have 0700 permissions"
        );

        let mode = fs::metadata(&entries[0])
            .expect("stat token file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file must have 0600 permissions");
    }

    // Corrupt persisted token files must return an Io error rather than panicking or trusting bad data
    fs::write(
        &entries[0],
        "profile=wrong-profile\ntoken=abc\nupdated_epoch_secs=1\n",
    )
    .expect("write mismatched profile");
    assert!(matches!(
        reopened.load("workstation"),
        Err(CaptureError::Io(_))
    ));
    fs::write(
        &entries[0],
        "profile=workstation\ntoken=abc\nupdated_epoch_secs=notanumber\n",
    )
    .expect("write invalid timestamp");
    assert!(matches!(
        reopened.load("workstation"),
        Err(CaptureError::Io(_))
    ));

    // Reject path traversal and empty tokens without modifying disk.
    assert!(matches!(
        store.save("../escape", "tok"),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        store.save("a/b", "tok"),
        Err(CaptureError::InvalidConfig(_))
    ));
    assert!(matches!(
        store.save("workstation", ""),
        Err(CaptureError::InvalidConfig(_))
    ));

    store.clear("workstation").expect("clear persisted token");
    assert_eq!(reopened.load("workstation").expect("after clear"), None);
    store.clear("workstation").expect("idempotent clear");

    let _ = fs::remove_dir_all(&dir);
}
