//! Application catalog, self-exclusion, launch policy inheritance, validated project shortcuts,
//! launch resolution with concurrent deduplication, and live window picker.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::contracts::{HostOsFamily, SurfaceId, WindowGeneration};

/// Catalog entry representing a launchable application on a specific host device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Stable application identifier (bundle ID, desktop file ID, or manual ID).
    pub app_id: String,
    /// User-visible application name.
    pub name: String,
    /// Host device identifier where this application is installed.
    pub host_device_id: String,
    /// Host-side launch command or bundle path.
    pub launch_command: String,
    /// Deterministic SHA-256 hex digest of icon metadata or content.
    pub icon_hash: String,
    /// Whether the user has hidden this entry from default views.
    pub hidden: bool,
    /// Whether this entry was added manually rather than discovered.
    pub manual: bool,
    /// Whether this entry is pinned to favorites.
    pub pinned: bool,
    /// Optional profile names permitted for this application.
    pub allowed_profiles: Vec<String>,
    /// Operating system family of the host.
    pub os_kind: HostOsFamily,
    /// Optional organizational group tag.
    pub group: Option<String>,
    /// Deterministic display ordering index.
    pub sort_order: usize,
}

/// Returns `true` if the application metadata refers to Quickmote itself.
///
/// Quickmote is always excluded from Seamless Apps catalogs and live window pickers
/// to prevent recursive self-capture loops.
#[must_use]
pub fn is_quickmote_self_app(app_id: &str, name: &str, launch_command: &str) -> bool {
    let id_lower = app_id.trim().to_ascii_lowercase();
    let name_lower = name.trim().to_ascii_lowercase();
    let cmd_lower = launch_command.trim().to_ascii_lowercase();

    if matches!(
        id_lower.as_str(),
        "io.quickmote.app" | "dev.quickmote.desktopapp" | "quickmote" | "quickmote.desktop"
    ) || id_lower.starts_with("io.quickmote.")
        || id_lower.starts_with("dev.quickmote.")
    {
        return true;
    }

    if name_lower == "quickmote" || name_lower.starts_with("quickmote ") {
        return true;
    }

    let first_token = cmd_lower.split_whitespace().next().unwrap_or("");
    let basename = first_token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first_token)
        .trim_end_matches(".app")
        .trim_end_matches(".exe");
    basename == "quickmote" || basename == "quickmote-desktop" || basename == "quickmote-cli"
}

/// Computes a deterministic SHA-256 hex hash for icon metadata or bytes.
#[must_use]
pub fn compute_icon_hash(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Filter and search query over [`AppCatalog`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogQuery {
    /// Optional case-insensitive substring matched against name, app ID, or group.
    pub search: Option<String>,
    /// Optional host device filter.
    pub host_device_id: Option<String>,
    /// Optional group filter.
    pub group: Option<String>,
    /// Optional host operating system filter.
    pub os_kind: Option<HostOsFamily>,
    /// Whether hidden entries should be included in results.
    pub include_hidden: bool,
    /// Whether only pinned entries should be returned.
    pub pinned_only: bool,
}

/// Error returned when mutating [`AppCatalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// Attempted to add or expose Quickmote itself in the catalog.
    SelfCaptureExcluded,
    /// Entry was not found in the catalog.
    EntryNotFound {
        /// Host device identifier.
        host_device_id: String,
        /// Application identifier.
        app_id: String,
    },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SelfCaptureExcluded => {
                write!(f, "Quickmote cannot be added to the Seamless Apps catalog")
            }
            Self::EntryNotFound {
                host_device_id,
                app_id,
            } => write!(f, "app `{app_id}` not found on host `{host_device_id}`"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// Multi-host application catalog with offline device-scoped cache, user customization,
/// and mandatory Quickmote self-exclusion.
#[derive(Debug, Clone, Default)]
pub struct AppCatalog {
    entries: BTreeMap<(String, String), AppEntry>,
    exclusions: BTreeSet<(String, String)>,
    offline_cache: BTreeMap<String, Vec<AppEntry>>,
    next_sort_order: usize,
}

impl AppCatalog {
    /// Creates an empty [`AppCatalog`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Performs a lazy on-demand scan of macOS `.app` bundles under `bundle_dirs`,
    /// always excluding Quickmote itself.
    #[must_use]
    pub fn scan_macos_app_bundles(host_device_id: &str, bundle_dirs: &[&Path]) -> Vec<AppEntry> {
        let mut results = Vec::new();
        for dir in bundle_dirs {
            let Ok(read_dir) = fs::read_dir(dir) else {
                continue;
            };
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("app") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let plist_path = path.join("Contents").join("Info.plist");
                let plist_text = fs::read_to_string(&plist_path).unwrap_or_default();
                let bundle_id = extract_plist_string(&plist_text, "CFBundleIdentifier")
                    .unwrap_or_else(|| format!("macos.bundle.{}", stem.to_ascii_lowercase()));
                let display_name = extract_plist_string(&plist_text, "CFBundleDisplayName")
                    .or_else(|| extract_plist_string(&plist_text, "CFBundleName"))
                    .unwrap_or_else(|| stem.to_string());
                let launch_command = path.to_string_lossy().into_owned();

                if is_quickmote_self_app(&bundle_id, &display_name, &launch_command) {
                    continue;
                }

                let icon_seed = extract_plist_string(&plist_text, "CFBundleIconFile")
                    .unwrap_or_else(|| bundle_id.clone());
                results.push(AppEntry {
                    app_id: bundle_id,
                    name: display_name,
                    host_device_id: host_device_id.to_string(),
                    launch_command,
                    icon_hash: compute_icon_hash(icon_seed.as_bytes()),
                    hidden: false,
                    manual: false,
                    pinned: false,
                    allowed_profiles: Vec::new(),
                    os_kind: HostOsFamily::MacOs,
                    group: None,
                    sort_order: 0,
                });
            }
        }
        results.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.app_id.cmp(&b.app_id)));
        results
    }

    /// Performs a lazy on-demand scan of Linux `.desktop` files under `desktop_dirs`,
    /// always excluding Quickmote itself, `NoDisplay=true`, `Hidden=true`, `Terminal=true`,
    /// non-application entries, console/screensaver/settings-panel categories, and privileged
    /// launchers, while honoring directory precedence shadowing.
    #[must_use]
    pub fn scan_linux_desktop_entries(
        host_device_id: &str,
        desktop_dirs: &[&Path],
    ) -> Vec<AppEntry> {
        Self::scan_linux_desktop_entries_with_options(
            host_device_id,
            desktop_dirs,
            &LinuxDesktopScanOptions::default(),
        )
    }

    /// Performs a lazy on-demand scan of Linux `.desktop` files under `desktop_dirs` using the
    /// supplied [`LinuxDesktopScanOptions`] (such as `XDG_CURRENT_DESKTOP` matching and
    /// `TryExec`/`Exec` executable verification).
    #[must_use]
    pub fn scan_linux_desktop_entries_with_options(
        host_device_id: &str,
        desktop_dirs: &[&Path],
        options: &LinuxDesktopScanOptions,
    ) -> Vec<AppEntry> {
        let mut results = Vec::new();
        let mut seen_stems = HashSet::new();
        for dir in desktop_dirs {
            let Ok(read_dir) = fs::read_dir(dir) else {
                continue;
            };
            let mut paths: Vec<_> = read_dir.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                // Higher-priority desktop directories shadow lower ones even when the override
                // hides an entry via `NoDisplay=true` or `Hidden=true`.
                if !seen_stems.insert(stem.to_string()) {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                if let Some(parsed) =
                    parse_desktop_entry_with_options(host_device_id, stem, &content, options)
                {
                    if !is_quickmote_self_app(&parsed.app_id, &parsed.name, &parsed.launch_command)
                    {
                        results.push(parsed);
                    }
                }
            }
        }
        results.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.app_id.cmp(&b.app_id)));
        results
    }

    /// Ingests discovered entries for a host, enforcing Quickmote self-exclusion and user
    /// exclusions while preserving pinned/hidden/group/order preferences and updating the
    /// offline device-scoped cache.
    pub fn ingest_discovered(&mut self, host_device_id: &str, discovered: Vec<AppEntry>) {
        let mut accepted = Vec::new();
        for mut entry in discovered {
            entry.host_device_id = host_device_id.to_string();
            if is_quickmote_self_app(&entry.app_id, &entry.name, &entry.launch_command) {
                continue;
            }
            let key = (entry.host_device_id.clone(), entry.app_id.clone());
            if self.exclusions.contains(&key) {
                continue;
            }
            if let Some(existing) = self.entries.get(&key) {
                entry.hidden = existing.hidden;
                entry.pinned = existing.pinned;
                entry.group = existing.group.clone();
                entry.sort_order = existing.sort_order;
                if existing.allowed_profiles.len() > entry.allowed_profiles.len() {
                    entry.allowed_profiles = existing.allowed_profiles.clone();
                }
            } else {
                entry.sort_order = self.next_sort_order;
                self.next_sort_order += 1;
            }
            self.entries.insert(key, entry.clone());
            accepted.push(entry);
        }
        self.offline_cache
            .insert(host_device_id.to_string(), accepted);
    }

    /// Adds a manually configured application entry.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::SelfCaptureExcluded`] if the entry points to Quickmote.
    pub fn add_manual_entry(&mut self, mut entry: AppEntry) -> Result<(), CatalogError> {
        if is_quickmote_self_app(&entry.app_id, &entry.name, &entry.launch_command) {
            return Err(CatalogError::SelfCaptureExcluded);
        }
        entry.manual = true;
        entry.sort_order = self.next_sort_order;
        self.next_sort_order += 1;
        let key = (entry.host_device_id.clone(), entry.app_id.clone());
        self.exclusions.remove(&key);
        self.entries.insert(key, entry);
        self.refresh_device_cache_for(&self.entries.keys().cloned().collect::<Vec<_>>());
        Ok(())
    }

    fn refresh_device_cache_for(&mut self, _keys: &[(String, String)]) {
        let mut grouped: BTreeMap<String, Vec<AppEntry>> = BTreeMap::new();
        for entry in self.entries.values() {
            grouped
                .entry(entry.host_device_id.clone())
                .or_default()
                .push(entry.clone());
        }
        for (host, list) in grouped {
            self.offline_cache.insert(host, list);
        }
    }

    /// Excludes an application on a host and removes it from active entries.
    pub fn exclude_app(&mut self, host_device_id: &str, app_id: &str) {
        let key = (host_device_id.to_string(), app_id.to_string());
        self.exclusions.insert(key.clone());
        self.entries.remove(&key);
        if let Some(cached) = self.offline_cache.get_mut(host_device_id) {
            cached.retain(|e| e.app_id != app_id);
        }
    }

    /// Removes an exclusion so future scans can rediscover the application.
    pub fn unexclude_app(&mut self, host_device_id: &str, app_id: &str) {
        self.exclusions
            .remove(&(host_device_id.to_string(), app_id.to_string()));
    }

    /// Sets the pinned state of an existing catalog entry.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::EntryNotFound`] if the entry does not exist.
    pub fn set_pinned(
        &mut self,
        host_device_id: &str,
        app_id: &str,
        pinned: bool,
    ) -> Result<(), CatalogError> {
        let entry = self.entry_mut(host_device_id, app_id)?;
        entry.pinned = pinned;
        Ok(())
    }

    /// Sets the hidden state of an existing catalog entry.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::EntryNotFound`] if the entry does not exist.
    pub fn set_hidden(
        &mut self,
        host_device_id: &str,
        app_id: &str,
        hidden: bool,
    ) -> Result<(), CatalogError> {
        let entry = self.entry_mut(host_device_id, app_id)?;
        entry.hidden = hidden;
        Ok(())
    }

    /// Sets an organizational group on an existing catalog entry.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::EntryNotFound`] if the entry does not exist.
    pub fn set_group(
        &mut self,
        host_device_id: &str,
        app_id: &str,
        group: Option<String>,
    ) -> Result<(), CatalogError> {
        let entry = self.entry_mut(host_device_id, app_id)?;
        entry.group = group;
        Ok(())
    }

    /// Reorders entries for a host according to the provided `ordered_app_ids`.
    pub fn reorder(&mut self, host_device_id: &str, ordered_app_ids: &[&str]) {
        for (idx, app_id) in ordered_app_ids.iter().enumerate() {
            if let Some(entry) = self
                .entries
                .get_mut(&(host_device_id.to_string(), (*app_id).to_string()))
            {
                entry.sort_order = idx;
            }
        }
    }

    /// Returns a reference to an entry if present.
    #[must_use]
    pub fn get(&self, host_device_id: &str, app_id: &str) -> Option<&AppEntry> {
        self.entries
            .get(&(host_device_id.to_string(), app_id.to_string()))
    }

    /// Returns total number of active entries across all hosts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the catalog contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the offline cached entries for a specific host device.
    #[must_use]
    pub fn offline_cache_for_device(&self, host_device_id: &str) -> &[AppEntry] {
        self.offline_cache
            .get(host_device_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Purges all catalog entries and offline cache belonging to `host_device_id`.
    pub fn purge_device(&mut self, host_device_id: &str) {
        self.entries.retain(|(host, _), _| host != host_device_id);
        self.offline_cache.remove(host_device_id);
    }

    /// Queries catalog entries with search, host/group/OS filtering, and pinned-first ordering.
    #[must_use]
    pub fn query(&self, query: &CatalogQuery) -> Vec<&AppEntry> {
        let needle = query.search.as_deref().map(str::to_ascii_lowercase);
        let mut results: Vec<&AppEntry> = self
            .entries
            .values()
            .filter(|entry| {
                if !query.include_hidden && entry.hidden {
                    return false;
                }
                if query.pinned_only && !entry.pinned {
                    return false;
                }
                if let Some(host) = &query.host_device_id {
                    if &entry.host_device_id != host {
                        return false;
                    }
                }
                if let Some(group) = &query.group {
                    if entry.group.as_deref() != Some(group.as_str()) {
                        return false;
                    }
                }
                if let Some(os) = query.os_kind {
                    if entry.os_kind != os {
                        return false;
                    }
                }
                if let Some(ref q) = needle {
                    let in_name = entry.name.to_ascii_lowercase().contains(q);
                    let in_id = entry.app_id.to_ascii_lowercase().contains(q);
                    let in_group = entry
                        .group
                        .as_deref()
                        .is_some_and(|g| g.to_ascii_lowercase().contains(q));
                    if !in_name && !in_id && !in_group {
                        return false;
                    }
                }
                true
            })
            .collect();

        results.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.sort_order.cmp(&b.sort_order))
                .then_with(|| a.name.cmp(&b.name))
        });
        results
    }

    fn entry_mut(
        &mut self,
        host_device_id: &str,
        app_id: &str,
    ) -> Result<&mut AppEntry, CatalogError> {
        self.entries
            .get_mut(&(host_device_id.to_string(), app_id.to_string()))
            .ok_or_else(|| CatalogError::EntryNotFound {
                host_device_id: host_device_id.to_string(),
                app_id: app_id.to_string(),
            })
    }
}

fn extract_plist_string(plist: &str, key: &str) -> Option<String> {
    let key_tag = format!("<key>{key}</key>");
    let start = plist.find(&key_tag)? + key_tag.len();
    let after_key = &plist[start..];
    let str_open = after_key.find("<string>")? + "<string>".len();
    let rest = &after_key[str_open..];
    let str_close = rest.find("</string>")?;
    let val = rest[..str_close].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

/// Options controlling Freedesktop `.desktop` filtering during Linux app catalog discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxDesktopScanOptions {
    /// Active desktop environment identifiers (e.g. from `XDG_CURRENT_DESKTOP`) used to evaluate
    /// `OnlyShowIn` and `NotShowIn`. When `None`, desktop-environment filtering is skipped.
    pub current_desktops: Option<Vec<String>>,
    /// When `true`, require `TryExec` (if present) and the resolved `Exec` program to exist as an
    /// executable file on disk or on `PATH`.
    pub verify_executables: bool,
}

impl LinuxDesktopScanOptions {
    /// Builds scan options from the live Linux host environment (`XDG_CURRENT_DESKTOP` +
    /// executable verification enabled).
    #[must_use]
    pub fn from_live_env() -> Self {
        let current_desktops = std::env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .map(|raw| {
                raw.split(':')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|list| !list.is_empty());
        Self {
            current_desktops,
            verify_executables: true,
        }
    }
}

fn split_desktop_list(raw: &str) -> Vec<&str> {
    raw.split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

fn extract_exec_program(exec: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in exec.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => escaped = true,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '\\' => escaped = true,
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut idx = 0;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if base == "env" {
            idx += 1;
            while idx < tokens.len() {
                let next = &tokens[idx];
                if next.starts_with('-') || (next.contains('=') && !next.starts_with('=')) {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if tok.contains('=') && !tok.starts_with('/') && !tok.starts_with('=') {
            idx += 1;
            continue;
        }
        return (!tok.is_empty()).then(|| tok.clone());
    }
    None
}

fn is_privileged_launcher(program: &str) -> bool {
    let base = program.rsplit('/').next().unwrap_or(program);
    matches!(
        base,
        "pkexec" | "sudo" | "gksudo" | "gksu" | "kdesudo" | "kdesu" | "su-to-root"
    )
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn desktop_executable_exists(program: &str) -> bool {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains('/') {
        return is_executable_file(Path::new(trimmed));
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(trimmed)))
}

fn parse_desktop_entry_with_options(
    host_device_id: &str,
    stem: &str,
    content: &str,
    options: &LinuxDesktopScanOptions,
) -> Option<AppEntry> {
    let mut in_desktop_entry = false;
    let mut name: Option<String> = None;
    let mut entry_type: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut try_exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut no_display = false;
    let mut hidden = false;
    let mut terminal = false;
    let mut categories_raw: Option<String> = None;
    let mut only_show_in_raw: Option<String> = None;
    let mut not_show_in_raw: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Name" if name.is_none() => name = Some(v.trim().to_string()),
            "Type" => entry_type = Some(v.trim().to_string()),
            "Exec" => exec = Some(v.trim().to_string()),
            "TryExec" => try_exec = Some(v.trim().to_string()),
            "Icon" => icon = Some(v.trim().to_string()),
            "NoDisplay" => no_display = v.trim().eq_ignore_ascii_case("true"),
            "Hidden" => hidden = v.trim().eq_ignore_ascii_case("true"),
            "Terminal" => terminal = v.trim().eq_ignore_ascii_case("true"),
            "Categories" => categories_raw = Some(v.trim().to_string()),
            "OnlyShowIn" => only_show_in_raw = Some(v.trim().to_string()),
            "NotShowIn" => not_show_in_raw = Some(v.trim().to_string()),
            _ => {}
        }
    }

    if no_display || hidden || terminal {
        return None;
    }
    if let Some(ref kind) = entry_type {
        if !kind.eq_ignore_ascii_case("Application") {
            return None;
        }
    }
    if let Some(ref cats) = categories_raw {
        if split_desktop_list(cats).iter().any(|cat| {
            cat.eq_ignore_ascii_case("ConsoleOnly")
                || cat.eq_ignore_ascii_case("Screensaver")
                || cat.eq_ignore_ascii_case("X-GNOME-Settings-Panel")
        }) {
            return None;
        }
    }
    if let Some(ref desktops) = options.current_desktops {
        if !desktops.is_empty() {
            if let Some(ref only_raw) = only_show_in_raw {
                let allowed = split_desktop_list(only_raw);
                if !allowed.is_empty()
                    && !desktops
                        .iter()
                        .any(|d| allowed.iter().any(|a| d.eq_ignore_ascii_case(a)))
                {
                    return None;
                }
            }
            if let Some(ref not_raw) = not_show_in_raw {
                let blocked = split_desktop_list(not_raw);
                if desktops
                    .iter()
                    .any(|d| blocked.iter().any(|b| d.eq_ignore_ascii_case(b)))
                {
                    return None;
                }
            }
        }
    }

    let name = name?;
    let exec = exec?;
    let exec_program = extract_exec_program(&exec)?;
    if is_privileged_launcher(&exec_program) {
        return None;
    }
    if options.verify_executables {
        if let Some(ref te) = try_exec {
            if !desktop_executable_exists(te) {
                return None;
            }
        }
        if !desktop_executable_exists(&exec_program) {
            return None;
        }
    }
    let icon_seed = icon.unwrap_or_else(|| stem.to_string());

    Some(AppEntry {
        app_id: stem.to_string(),
        name,
        host_device_id: host_device_id.to_string(),
        launch_command: exec,
        icon_hash: compute_icon_hash(icon_seed.as_bytes()),
        hidden: false,
        manual: false,
        pinned: false,
        allowed_profiles: Vec::new(),
        os_kind: HostOsFamily::LinuxWayland,
        group: None,
        sort_order: 0,
    })
}

/// Policy determining how launching an application behaves relative to already-running windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LaunchPolicy {
    /// Reuse a running window if present, otherwise launch a new instance.
    #[default]
    ReuseOrLaunch,
    /// Only attach to existing windows; never spawn a new instance.
    AttachOnly,
    /// Always launch a new instance even if windows already exist.
    AlwaysNew,
    /// Always prompt the user when running instances exist.
    Ask,
}

/// Resolves [`LaunchPolicy`] using `global -> host -> app` inheritance.
#[derive(Debug, Clone, Default)]
pub struct LaunchPolicyResolver {
    /// Global fallback launch policy.
    pub global: LaunchPolicy,
    host_overrides: BTreeMap<String, LaunchPolicy>,
    app_overrides: BTreeMap<(String, String), LaunchPolicy>,
}

impl LaunchPolicyResolver {
    /// Creates a new policy resolver with the given global default.
    #[must_use]
    pub fn new(global: LaunchPolicy) -> Self {
        Self {
            global,
            host_overrides: BTreeMap::new(),
            app_overrides: BTreeMap::new(),
        }
    }

    /// Sets a host-level policy override.
    pub fn set_host_policy(&mut self, host_device_id: impl Into<String>, policy: LaunchPolicy) {
        self.host_overrides.insert(host_device_id.into(), policy);
    }

    /// Sets an app-level policy override scoped to a host.
    pub fn set_app_policy(
        &mut self,
        host_device_id: impl Into<String>,
        app_id: impl Into<String>,
        policy: LaunchPolicy,
    ) {
        self.app_overrides
            .insert((host_device_id.into(), app_id.into()), policy);
    }

    /// Resolves the effective [`LaunchPolicy`] for `(host_device_id, app_id)`.
    #[must_use]
    pub fn resolve(&self, host_device_id: &str, app_id: &str) -> LaunchPolicy {
        if let Some(policy) = self
            .app_overrides
            .get(&(host_device_id.to_string(), app_id.to_string()))
        {
            return *policy;
        }
        if let Some(policy) = self.host_overrides.get(host_device_id) {
            return *policy;
        }
        self.global
    }
}

/// Structured project or profile shortcut referencing an allowlisted host application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectShortcut {
    /// Stable shortcut identifier.
    pub shortcut_id: String,
    /// Target allowlisted application identifier.
    pub app_id: String,
    /// Project directory or document path validated against host roots.
    pub project_path: String,
    /// Optional profile name validated against application allowlist.
    pub profile_name: Option<String>,
    /// Structured, non-shell arguments validated against host allowlist.
    pub structured_args: Vec<String>,
}

/// Host-side allowlist governing valid [`ProjectShortcut`] launches.
#[derive(Debug, Clone, Default)]
pub struct ShortcutAllowlist {
    /// Set of application IDs allowed to be launched via shortcuts.
    pub allowed_app_ids: BTreeSet<String>,
    /// Allowed project root path prefixes on the host.
    pub allowed_project_roots: Vec<String>,
    /// Per-application allowlisted profile names.
    pub allowed_profiles_by_app: BTreeMap<String, BTreeSet<String>>,
    /// Per-application allowlisted structured argument flags/prefixes.
    pub allowed_arg_flags_by_app: BTreeMap<String, BTreeSet<String>>,
}

/// Error returned when a [`ProjectShortcut`] fails host-side allowlist validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutValidationError {
    /// Target application is not in the host allowlist or is Quickmote itself.
    DisallowedApp(String),
    /// Shortcut contains forbidden shell metacharacters or control bytes.
    ShellMetacharacterRejected(String),
    /// Project path escapes allowed roots or contains traversal components.
    DisallowedProjectPath(String),
    /// Profile name is not permitted for the target application.
    DisallowedProfile(String),
    /// Structured argument is not permitted for the target application.
    DisallowedArgument(String),
}

impl fmt::Display for ShortcutValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisallowedApp(app) => write!(f, "application `{app}` is not allowlisted"),
            Self::ShellMetacharacterRejected(field) => {
                write!(f, "shell metacharacters rejected in `{field}`")
            }
            Self::DisallowedProjectPath(path) => {
                write!(f, "project path `{path}` is outside allowed host roots")
            }
            Self::DisallowedProfile(prof) => write!(f, "profile `{prof}` is not allowlisted"),
            Self::DisallowedArgument(arg) => write!(f, "argument `{arg}` is not allowlisted"),
        }
    }
}

impl std::error::Error for ShortcutValidationError {}

impl ProjectShortcut {
    /// Strictly validates this shortcut against the host-side [`ShortcutAllowlist`].
    ///
    /// Rejects shell metacharacters, path traversal, and arbitrary client commands.
    ///
    /// # Errors
    ///
    /// Returns [`ShortcutValidationError`] describing the rejected field.
    pub fn validate(&self, allowlist: &ShortcutAllowlist) -> Result<(), ShortcutValidationError> {
        if is_quickmote_self_app(&self.app_id, "", "")
            || !allowlist.allowed_app_ids.contains(&self.app_id)
        {
            return Err(ShortcutValidationError::DisallowedApp(self.app_id.clone()));
        }

        if contains_shell_metacharacters(&self.project_path) {
            return Err(ShortcutValidationError::ShellMetacharacterRejected(
                "project_path".to_string(),
            ));
        }

        if self.project_path.contains("..")
            || !allowlist
                .allowed_project_roots
                .iter()
                .any(|root| path_is_under_root(&self.project_path, root))
        {
            return Err(ShortcutValidationError::DisallowedProjectPath(
                self.project_path.clone(),
            ));
        }

        if let Some(ref profile) = self.profile_name {
            if contains_shell_metacharacters(profile) {
                return Err(ShortcutValidationError::ShellMetacharacterRejected(
                    "profile_name".to_string(),
                ));
            }
            let allowed = allowlist
                .allowed_profiles_by_app
                .get(&self.app_id)
                .is_some_and(|set| set.contains(profile));
            if !allowed {
                return Err(ShortcutValidationError::DisallowedProfile(profile.clone()));
            }
        }

        let allowed_flags = allowlist.allowed_arg_flags_by_app.get(&self.app_id);
        for arg in &self.structured_args {
            if contains_shell_metacharacters(arg) {
                return Err(ShortcutValidationError::ShellMetacharacterRejected(
                    "structured_args".to_string(),
                ));
            }
            let flag_name = arg.split('=').next().unwrap_or(arg.as_str());
            let permitted = allowed_flags.is_some_and(|set| set.contains(flag_name));
            if !permitted {
                return Err(ShortcutValidationError::DisallowedArgument(arg.clone()));
            }
        }

        Ok(())
    }
}

fn contains_shell_metacharacters(input: &str) -> bool {
    input.chars().any(|c| {
        matches!(
            c,
            ';' | '|' | '&' | '$' | '`' | '>' | '<' | '\n' | '\r' | '\0' | '(' | ')' | '{' | '}'
        )
    })
}

fn path_is_under_root(path: &str, root: &str) -> bool {
    let norm_root = root.trim_end_matches('/');
    if norm_root.is_empty() {
        return false;
    }
    path == norm_root || path.starts_with(&format!("{norm_root}/"))
}

/// Strategy when multiple running windows match an application launch request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MultiMatchPreference {
    /// Prompt the user with the live window picker.
    #[default]
    Picker,
    /// Automatically attach to the most recently active matching window.
    LastActive,
    /// Attach to all matching windows at once.
    All,
}

/// Candidate live window supplied to [`LaunchResolver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCandidateWindow {
    /// Surface identifier of the running window.
    pub surface_id: SurfaceId,
    /// Monotonic timestamp (milliseconds) when the window was last active.
    pub last_active_ms: u64,
}

/// Deterministic launch resolution decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchDecision {
    /// Launch a new application instance with an assigned in-flight deduplication token.
    LaunchNew {
        /// Deduplication token that must be completed once launch finishes.
        launch_token: u64,
    },
    /// Attach to a single matching existing window.
    AttachExisting(SurfaceId),
    /// Show the picker for the matching windows.
    PromptPicker(Vec<SurfaceId>),
    /// Attach to all matching windows simultaneously.
    AttachAll(Vec<SurfaceId>),
    /// Policy is `AttachOnly` and no matching windows exist.
    CannotLaunchAttachOnly,
    /// An identical launch request is already in flight and has been deduplicated.
    InFlightDeduplicated {
        /// Token of the currently in-flight launch request.
        launch_token: u64,
    },
}

/// Key uniquely identifying an in-flight launch request for deduplication.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaunchDedupeKey {
    /// Target host device identifier.
    pub host_device_id: String,
    /// Target application identifier.
    pub app_id: String,
    /// Optional shortcut identifier.
    pub shortcut_id: Option<String>,
}

/// Deterministic launch resolver with concurrent in-flight launch deduplication.
#[derive(Debug, Clone, Default)]
pub struct LaunchResolver {
    in_flight: BTreeMap<LaunchDedupeKey, u64>,
    next_token: u64,
}

impl LaunchResolver {
    /// Creates a new [`LaunchResolver`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            in_flight: BTreeMap::new(),
            next_token: 1,
        }
    }

    /// Resolves a launch request deterministically against current matching windows and policy.
    pub fn resolve(
        &mut self,
        key: LaunchDedupeKey,
        policy: LaunchPolicy,
        multi_match: MultiMatchPreference,
        matches: &[LaunchCandidateWindow],
    ) -> LaunchDecision {
        if matches.is_empty() {
            return match policy {
                LaunchPolicy::AttachOnly => LaunchDecision::CannotLaunchAttachOnly,
                LaunchPolicy::ReuseOrLaunch | LaunchPolicy::AlwaysNew | LaunchPolicy::Ask => {
                    self.begin_or_dedupe_launch(key)
                }
            };
        }

        if policy == LaunchPolicy::AlwaysNew {
            return self.begin_or_dedupe_launch(key);
        }

        if matches.len() == 1 {
            let only = matches[0].surface_id;
            return match policy {
                LaunchPolicy::ReuseOrLaunch | LaunchPolicy::AttachOnly => {
                    LaunchDecision::AttachExisting(only)
                }
                LaunchPolicy::Ask => LaunchDecision::PromptPicker(vec![only]),
                LaunchPolicy::AlwaysNew => unreachable!(),
            };
        }

        // Multiple matching windows (N >= 2)
        if policy == LaunchPolicy::Ask {
            return LaunchDecision::PromptPicker(matches.iter().map(|m| m.surface_id).collect());
        }

        match multi_match {
            MultiMatchPreference::Picker => {
                LaunchDecision::PromptPicker(matches.iter().map(|m| m.surface_id).collect())
            }
            MultiMatchPreference::LastActive => {
                let best = matches
                    .iter()
                    .max_by_key(|m| (m.last_active_ms, m.surface_id.0))
                    .map(|m| m.surface_id)
                    .expect("matches is non-empty");
                LaunchDecision::AttachExisting(best)
            }
            MultiMatchPreference::All => {
                LaunchDecision::AttachAll(matches.iter().map(|m| m.surface_id).collect())
            }
        }
    }

    /// Marks an in-flight launch request complete so future launches are allowed.
    pub fn complete_launch(&mut self, key: &LaunchDedupeKey) -> bool {
        self.in_flight.remove(key).is_some()
    }

    fn begin_or_dedupe_launch(&mut self, key: LaunchDedupeKey) -> LaunchDecision {
        if let Some(&existing_token) = self.in_flight.get(&key) {
            return LaunchDecision::InFlightDeduplicated {
                launch_token: existing_token,
            };
        }
        let token = self.next_token;
        self.next_token = self.next_token.saturating_add(1);
        self.in_flight.insert(key, token);
        LaunchDecision::LaunchNew {
            launch_token: token,
        }
    }
}

/// Summary of a running host window exposed in [`LiveWindowPicker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningWindowSummary {
    /// Opaque window surface identifier.
    pub surface_id: SurfaceId,
    /// Generation counter incremented whenever a surface ID is recycled.
    pub window_generation: WindowGeneration,
    /// Owning application identifier.
    pub app_id: String,
    /// Window title text.
    pub title: String,
    /// Host process identifier.
    pub process_id: u32,
    /// Parent surface ID if this window is a child or modal dialog.
    pub parent_surface_id: Option<SurfaceId>,
    /// Whether this window is a modal dialog attached to its parent.
    pub is_modal: bool,
    /// Monotonic timestamp (milliseconds) when the window was last active.
    pub last_active_ms: u64,
    /// Host device identifier.
    pub host_device_id: String,
}

/// Tree node representing a root window and its attached child/modal windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowHierarchyNode {
    /// Root or parent window summary.
    pub window: RunningWindowSummary,
    /// Attached child and modal dialogs ordered deterministically.
    pub children: Vec<WindowHierarchyNode>,
}

/// Error returned when selecting a window from [`LiveWindowPicker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerError {
    /// Window is no longer open (closed before selection completed).
    WindowClosed(SurfaceId),
    /// Window generation changed since the picker snapshot was rendered.
    StaleGeneration {
        /// Target surface identifier.
        surface_id: SurfaceId,
        /// Generation expected by the caller.
        expected: WindowGeneration,
        /// Current live generation on the host.
        actual: WindowGeneration,
    },
    /// Window title changed concurrently and the caller required an exact title match.
    TitleChanged {
        /// Target surface identifier.
        surface_id: SurfaceId,
        /// Expected window title.
        expected: String,
        /// Current live window title.
        actual: String,
    },
}

impl fmt::Display for PickerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowClosed(id) => write!(f, "window {id} closed before selection"),
            Self::StaleGeneration {
                surface_id,
                expected,
                actual,
            } => write!(
                f,
                "stale window reference for {surface_id}: expected {expected}, got {actual}"
            ),
            Self::TitleChanged {
                surface_id,
                expected,
                actual,
            } => write!(
                f,
                "window {surface_id} title changed from `{expected}` to `{actual}`"
            ),
        }
    }
}

impl std::error::Error for PickerError {}

/// Live running-window picker excluding Quickmote windows, preserving modal/child
/// hierarchies, and rejecting stale window references across rename/close races.
#[derive(Debug, Clone, Default)]
pub struct LiveWindowPicker {
    windows: BTreeMap<SurfaceId, RunningWindowSummary>,
}

impl LiveWindowPicker {
    /// Creates an empty [`LiveWindowPicker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the live snapshot with `windows`, strictly filtering out Quickmote windows
    /// while preserving third-party application windows whose document titles mention Quickmote.
    pub fn update_snapshot(&mut self, windows: Vec<RunningWindowSummary>) {
        self.windows.clear();
        for win in windows {
            let is_self = is_quickmote_self_app(&win.app_id, "", "")
                || (win.app_id.trim().is_empty() && is_quickmote_self_app("", &win.title, ""));
            if is_self {
                continue;
            }
            self.windows.insert(win.surface_id, win);
        }
    }

    /// Lists running windows scoped optionally by `host_device_id` and `app_id`.
    #[must_use]
    pub fn list_scoped(
        &self,
        host_device_id: Option<&str>,
        app_id: Option<&str>,
    ) -> Vec<&RunningWindowSummary> {
        let mut items: Vec<&RunningWindowSummary> = self
            .windows
            .values()
            .filter(|w| {
                host_device_id.is_none_or(|h| w.host_device_id == h)
                    && app_id.is_none_or(|a| w.app_id == a)
            })
            .collect();
        items.sort_by(|a, b| {
            b.last_active_ms
                .cmp(&a.last_active_ms)
                .then_with(|| a.surface_id.cmp(&b.surface_id))
        });
        items
    }

    /// Builds a parent/child modal window hierarchy for the current snapshot.
    #[must_use]
    pub fn hierarchy(&self) -> Vec<WindowHierarchyNode> {
        let mut roots: Vec<&RunningWindowSummary> = self
            .windows
            .values()
            .filter(|w| {
                w.parent_surface_id
                    .is_none_or(|parent| !self.windows.contains_key(&parent))
            })
            .collect();
        roots.sort_by_key(|w| w.surface_id);

        roots
            .into_iter()
            .map(|root| self.build_node(root, &mut BTreeSet::new()))
            .collect()
    }

    fn build_node(
        &self,
        win: &RunningWindowSummary,
        visited: &mut BTreeSet<SurfaceId>,
    ) -> WindowHierarchyNode {
        visited.insert(win.surface_id);
        let mut children_refs: Vec<&RunningWindowSummary> = self
            .windows
            .values()
            .filter(|w| {
                w.parent_surface_id == Some(win.surface_id) && !visited.contains(&w.surface_id)
            })
            .collect();
        children_refs.sort_by_key(|w| w.surface_id);

        let children = children_refs
            .into_iter()
            .map(|child| self.build_node(child, visited))
            .collect();

        WindowHierarchyNode {
            window: win.clone(),
            children,
        }
    }

    /// Validates and selects a window reference, rejecting stale generations, concurrent
    /// close races, or unexpected title renames.
    ///
    /// # Errors
    ///
    /// Returns [`PickerError`] if the window closed, its generation changed, or its title drifted.
    pub fn select_window(
        &self,
        surface_id: SurfaceId,
        expected_generation: WindowGeneration,
        expected_title: Option<&str>,
    ) -> Result<&RunningWindowSummary, PickerError> {
        let Some(win) = self.windows.get(&surface_id) else {
            return Err(PickerError::WindowClosed(surface_id));
        };
        if win.window_generation != expected_generation {
            return Err(PickerError::StaleGeneration {
                surface_id,
                expected: expected_generation,
                actual: win.window_generation,
            });
        }
        if let Some(title) = expected_title {
            if win.title != title {
                return Err(PickerError::TitleChanged {
                    surface_id,
                    expected: title.to_string(),
                    actual: win.title.clone(),
                });
            }
        }
        Ok(win)
    }
}
