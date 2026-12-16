//! Integration tests that execute the compiled `quickmote-probe` CLI binary.

use std::process::Command;

use quickmote_probe::sanitize::parse_json;

fn probe_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_quickmote-probe"))
}

#[test]
fn cli_help_exits_zero_with_usage() {
    let output = probe_bin()
        .arg("--help")
        .output()
        .expect("failed to execute quickmote-probe --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("USAGE:"));
    assert!(stdout.contains("--json"));
    assert!(stdout.contains("--text"));
}

#[test]
fn cli_version_exits_zero_with_crate_version() {
    let output = probe_bin()
        .arg("--version")
        .output()
        .expect("failed to execute quickmote-probe --version");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("quickmote-probe"));
    assert!(stdout.contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn cli_text_emits_human_readable_report_with_five_session_states() {
    let output = probe_bin()
        .arg("--text")
        .output()
        .expect("failed to execute quickmote-probe --text");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Quickmote Capability Probe Report"));
    assert!(stdout.contains("active_desktop"));
    assert!(stdout.contains("locked_screen"));
    assert!(stdout.contains("no_signed_in_user"));
    assert!(stdout.contains("post_reboot_pre_login"));
    assert!(stdout.contains("headless_no_monitor"));
}

#[test]
fn cli_json_emits_valid_sanitized_rfc8259_json() {
    let output = probe_bin()
        .arg("--json")
        .output()
        .expect("failed to execute quickmote-probe --json");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);

    let parsed = parse_json(&stdout).expect("CLI --json output must be valid RFC 8259 JSON");
    assert_eq!(
        parsed.get("schema_version").and_then(|v| match v {
            quickmote_probe::sanitize::JsonValue::Number(n) => Some(n.as_str()),
            _ => None,
        }),
        Some("1")
    );
    assert!(parsed.get("platform").and_then(|v| v.as_str()).is_some());
    assert!(
        parsed
            .get("capabilities")
            .and_then(|v| v.as_array())
            .is_some_and(|caps| !caps.is_empty()),
        "capabilities array should be non-empty"
    );
    assert_eq!(
        parsed
            .get("session_matrix")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(5)
    );

    // Verify no personal home directory paths or `.ts.net` hostnames appear in live output.
    let mac_home_prefix = format!("{}{}/", "/", "Users");
    let ts_suffix = format!(".{}.{}", "ts", "net");
    assert!(!stdout.contains(&mac_home_prefix));
    assert!(!stdout.contains(&ts_suffix));
}

#[test]
fn cli_invalid_and_conflicting_flags_exit_with_code_two() {
    let invalid = probe_bin()
        .arg("--not-a-flag")
        .output()
        .expect("failed to execute quickmote-probe --not-a-flag");
    assert_eq!(invalid.status.code(), Some(2));
    assert!(!invalid.stderr.is_empty());

    let conflict = probe_bin()
        .args(["--text", "--json"])
        .output()
        .expect("failed to execute quickmote-probe --text --json");
    assert_eq!(conflict.status.code(), Some(2));
    assert!(!conflict.stderr.is_empty());
}
