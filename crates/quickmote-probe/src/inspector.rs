//! Read-only system inspection abstraction for live probing and deterministic testing.
//!
//! All probes query host state exclusively through [`SystemInspector`]. Production code
//! uses [`LiveSystemInspector`], while unit and integration tests can inject
//! [`MockSystemInspector`] to simulate Linux and macOS environments deterministically.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use crate::model::SupportStatus;

/// Captured output from a read-only external command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit code if the process terminated normally.
    pub status_code: Option<i32>,
    /// Whether the process exited with a zero status code.
    pub success: bool,
    /// Lossy UTF-8 standard output.
    pub stdout: String,
    /// Lossy UTF-8 standard error.
    pub stderr: String,
}

impl CommandOutput {
    /// Constructs a successful command output with exit code `0`.
    #[must_use]
    pub fn success(stdout: impl Into<String>) -> Self {
        Self {
            status_code: Some(0),
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    /// Constructs a non-zero command output with the given exit code and stderr.
    #[must_use]
    pub fn failure(code: i32, stdout: impl Into<String>, stderr: impl Into<String>) -> Self {
        Self {
            status_code: Some(code),
            success: false,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }
}

/// Result of attempting to run a read-only system command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandResult {
    /// Command executed and returned its exit status and captured streams.
    Ok(CommandOutput),
    /// Executable was not found in `PATH` or at the requested path.
    NotFound,
    /// Command could not be spawned due to an OS error other than `NotFound`.
    Failed(String),
}

/// Strictly read-only interface to host environment, filesystem, commands, and permissions.
pub trait SystemInspector {
    /// Reads an environment variable if set and valid UTF-8.
    fn env_var(&self, key: &str) -> Option<String>;

    /// Returns whether a filesystem path exists.
    fn path_exists(&self, path: &str) -> bool;

    /// Reads a UTF-8 text file if it exists and is readable.
    fn read_to_string(&self, path: &str) -> Option<String>;

    /// Lists entry names directly inside a directory, sorted lexicographically.
    fn list_dir(&self, path: &str) -> Option<Vec<String>>;

    /// Runs a read-only command with arguments and returns its captured output.
    fn run_command(&self, program: &str, args: &[&str]) -> CommandResult;

    /// Checks macOS Screen Recording permission without prompting the user.
    ///
    /// On non-macOS hosts this returns [`SupportStatus::Unknown`].
    fn screen_capture_permission(&self) -> SupportStatus;

    /// Checks macOS Accessibility permission without prompting the user.
    ///
    /// On non-macOS hosts this returns [`SupportStatus::Unknown`].
    fn accessibility_permission(&self) -> SupportStatus;

    /// Returns a fallback architecture name when `uname -m` is unavailable.
    fn target_arch(&self) -> String {
        env::consts::ARCH.to_string()
    }
}

/// Production [`SystemInspector`] backed by the live host OS.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveSystemInspector;

impl SystemInspector for LiveSystemInspector {
    fn env_var(&self, key: &str) -> Option<String> {
        env::var(key).ok()
    }

    fn path_exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn read_to_string(&self, path: &str) -> Option<String> {
        fs::read_to_string(path).ok()
    }

    fn list_dir(&self, path: &str) -> Option<Vec<String>> {
        let entries = fs::read_dir(path).ok()?;
        let mut names = Vec::new();
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        names.sort();
        Some(names)
    }

    fn run_command(&self, program: &str, args: &[&str]) -> CommandResult {
        let mut command = Command::new(program);
        command.args(args);
        if program == "tailscale"
            || program.ends_with("/tailscale")
            || program.ends_with("/Tailscale")
        {
            command.env("TAILSCALE_BE_CLI", "1");
        }
        match command.output() {
            Ok(output) => CommandResult::Ok(CommandOutput {
                status_code: output.status.code(),
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            }),
            Err(err) if err.kind() == ErrorKind::NotFound => CommandResult::NotFound,
            Err(err) => CommandResult::Failed(err.to_string()),
        }
    }

    fn screen_capture_permission(&self) -> SupportStatus {
        #[cfg(target_os = "macos")]
        {
            macos_tcc::screen_capture_permission()
        }
        #[cfg(not(target_os = "macos"))]
        {
            SupportStatus::Unknown
        }
    }

    fn accessibility_permission(&self) -> SupportStatus {
        #[cfg(target_os = "macos")]
        {
            macos_tcc::accessibility_permission()
        }
        #[cfg(not(target_os = "macos"))]
        {
            SupportStatus::Unknown
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_tcc {
    use crate::model::SupportStatus;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }

    pub(super) fn screen_capture_permission() -> SupportStatus {
        // SAFETY: `CGPreflightScreenCaptureAccess` takes no arguments, performs a
        // strictly read-only TCC preflight without prompting the user, and returns
        // a C99 `bool`.
        let granted = unsafe { CGPreflightScreenCaptureAccess() };
        if granted {
            SupportStatus::Confirmed
        } else {
            SupportStatus::MissingPermission
        }
    }

    pub(super) fn accessibility_permission() -> SupportStatus {
        // SAFETY: `AXIsProcessTrusted` takes no arguments, performs a strictly
        // read-only TCC preflight without prompting the user, and returns a macOS
        // `Boolean` (`unsigned char`).
        let trusted = unsafe { AXIsProcessTrusted() } != 0;
        if trusted {
            SupportStatus::Confirmed
        } else {
            SupportStatus::MissingPermission
        }
    }
}

/// Deterministic in-memory [`SystemInspector`] for testing Linux and macOS probes.
#[derive(Debug, Clone)]
pub struct MockSystemInspector {
    env_vars: BTreeMap<String, String>,
    paths: BTreeSet<String>,
    files: BTreeMap<String, String>,
    dirs: BTreeMap<String, Vec<String>>,
    commands: BTreeMap<(String, Vec<String>), CommandResult>,
    screen_capture_perm: SupportStatus,
    accessibility_perm: SupportStatus,
    arch: String,
}

impl Default for MockSystemInspector {
    fn default() -> Self {
        Self {
            env_vars: BTreeMap::new(),
            paths: BTreeSet::new(),
            files: BTreeMap::new(),
            dirs: BTreeMap::new(),
            commands: BTreeMap::new(),
            screen_capture_perm: SupportStatus::Unknown,
            accessibility_perm: SupportStatus::Unknown,
            arch: "x86_64".to_string(),
        }
    }
}

impl MockSystemInspector {
    /// Creates an empty mock inspector with all commands returning [`CommandResult::NotFound`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets an environment variable in the mock host.
    pub fn set_env(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.env_vars.insert(key.into(), value.into());
        self
    }

    /// Marks a filesystem path as existing.
    pub fn add_path(&mut self, path: impl Into<String>) -> &mut Self {
        self.paths.insert(path.into());
        self
    }

    /// Inserts a text file and also marks its path as existing.
    pub fn add_file(&mut self, path: impl Into<String>, content: impl Into<String>) -> &mut Self {
        let path_str = path.into();
        self.paths.insert(path_str.clone());
        self.files.insert(path_str, content.into());
        self
    }

    /// Registers directory entries and marks the directory path as existing.
    pub fn add_dir(&mut self, path: impl Into<String>, entries: &[&str]) -> &mut Self {
        let path_str = path.into();
        self.paths.insert(path_str.clone());
        let mut sorted: Vec<String> = entries.iter().map(|entry| (*entry).to_string()).collect();
        sorted.sort();
        self.dirs.insert(path_str, sorted);
        self
    }

    /// Registers the response for a specific `(program, args)` invocation.
    pub fn set_command(
        &mut self,
        program: impl Into<String>,
        args: &[&str],
        result: CommandResult,
    ) -> &mut Self {
        let key = (
            program.into(),
            args.iter().map(|arg| (*arg).to_string()).collect(),
        );
        self.commands.insert(key, result);
        self
    }

    /// Sets the simulated macOS Screen Recording TCC status.
    pub fn set_screen_capture_permission(&mut self, status: SupportStatus) -> &mut Self {
        self.screen_capture_perm = status;
        self
    }

    /// Sets the simulated macOS Accessibility TCC status.
    pub fn set_accessibility_permission(&mut self, status: SupportStatus) -> &mut Self {
        self.accessibility_perm = status;
        self
    }

    /// Sets the fallback architecture string.
    pub fn set_arch(&mut self, arch: impl Into<String>) -> &mut Self {
        self.arch = arch.into();
        self
    }
}

impl SystemInspector for MockSystemInspector {
    fn env_var(&self, key: &str) -> Option<String> {
        self.env_vars.get(key).cloned()
    }

    fn path_exists(&self, path: &str) -> bool {
        self.paths.contains(path) || self.files.contains_key(path) || self.dirs.contains_key(path)
    }

    fn read_to_string(&self, path: &str) -> Option<String> {
        self.files.get(path).cloned()
    }

    fn list_dir(&self, path: &str) -> Option<Vec<String>> {
        self.dirs.get(path).cloned()
    }

    fn run_command(&self, program: &str, args: &[&str]) -> CommandResult {
        let key = (
            program.to_string(),
            args.iter().map(|arg| (*arg).to_string()).collect(),
        );
        self.commands
            .get(&key)
            .cloned()
            .unwrap_or(CommandResult::NotFound)
    }

    fn screen_capture_permission(&self) -> SupportStatus {
        self.screen_capture_perm
    }

    fn accessibility_permission(&self) -> SupportStatus {
        self.accessibility_perm
    }

    fn target_arch(&self) -> String {
        self.arch.clone()
    }
}
