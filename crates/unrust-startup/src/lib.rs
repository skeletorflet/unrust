//! Startup Manager: Run/RunOnce keys + Startup folders, enable/disable by moving.
//!
//! Registry entries live under
//! `Software\Microsoft\Windows\CurrentVersion\Run` / `...\RunOnce` in the
//! HKLM 64-bit view, HKLM 32-bit view and HKCU. Disabling a registry entry
//! moves its value to the sibling key `...\RunDisabledByUnrust` /
//! `...\RunOnceDisabledByUnrust` (same hive/view); enabling moves it back.
//! Startup-folder entries are moved into/out of a `DisabledByUnrust`
//! subdirectory of the folder. Nothing is deleted by disable.

use std::path::{Path, PathBuf};
use unrust_core::{Hive, RegView, RegistryLocation};
use unrust_registry::{copy_value, delete_value, enum_value_names, get_string_value};

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub location: String,
    pub kind: String,
    pub enabled: bool,
    pub registry: Option<RegistryLocation>,
    pub folder_path: Option<PathBuf>,
}

const RUN_KIND: &str = "Run";
const RUN_ONCE_KIND: &str = "RunOnce";
const FOLDER_KIND: &str = "Folder";
const DISABLED_FOLDER_NAME: &str = "DisabledByUnrust";
const CURRENT_VERSION_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion";

/// List every startup item: enabled registry values, disabled registry
/// values, enabled Startup-folder files, then disabled folder files.
pub fn list_startup_items() -> Vec<StartupItem> {
    let mut out = Vec::new();

    for (loc, kind) in registry_sources(true) {
        collect_registry_items(&loc, kind, true, &mut out);
    }
    for (loc, kind) in registry_sources(false) {
        collect_registry_items(&loc, kind, false, &mut out);
    }

    let folders = startup_folders();
    for (folder, location) in &folders {
        collect_folder_items(folder, location, true, &mut out);
    }
    for (folder, location) in &folders {
        let disabled = disabled_folder(folder);
        collect_folder_items(&disabled, location, false, &mut out);
    }

    out
}

/// Enable or disable one item by moving its registry value / folder file.
pub fn set_enabled(item: &StartupItem, enabled: bool) -> Result<(), String> {
    if item.registry.is_some() {
        set_registry_enabled(item, enabled)
    } else if item.folder_path.is_some() {
        set_folder_enabled(item, enabled)
    } else {
        Err(format!(
            "startup item '{}' has no registry location or folder path",
            item.name
        ))
    }
}

/// Permanently remove one item (delete its registry value / folder file).
pub fn remove_item(item: &StartupItem) -> Result<(), String> {
    if let Some(loc) = &item.registry {
        return match delete_value(loc, &item.name) {
            Ok(()) => Ok(()),
            // Removing an already-gone value is not an error.
            Err(e) if is_not_found_error(&e) => Ok(()),
            Err(e) => Err(e),
        };
    }
    if let Some(path) = &item.folder_path {
        if !is_startup_folder_path(path) {
            return Err(format!(
                "refusing to remove startup item '{}': path is not in a Startup folder: {}",
                item.name,
                path.display()
            ));
        }
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(_) if path.is_dir() => std::fs::remove_dir_all(path)
                .map_err(|e| format!("failed to remove startup item '{}': {e}", item.name)),
            Err(e) => Err(format!(
                "failed to remove startup item '{}': {e}",
                item.name
            )),
        };
    }
    Err(format!(
        "startup item '{}' has no registry location or folder path",
        item.name
    ))
}

// ---------------------------------------------------------------------------
// Registry sources
// ---------------------------------------------------------------------------

fn run_key_path(kind: &str) -> String {
    format!(r"{CURRENT_VERSION_PATH}\{kind}")
}

/// All Run/RunOnce keys, in label order: HKLM 64-bit, HKLM 32-bit, HKCU,
/// for `Run` first and then `RunOnce`. With `enabled == false` the paths
/// point at the disabled-store keys instead.
fn registry_sources(enabled: bool) -> Vec<(RegistryLocation, &'static str)> {
    let hive_views = [
        (Hive::Hklm, RegView::View64),
        (Hive::Hklm, RegView::View32),
        (Hive::Hkcu, RegView::CurrentUser),
    ];
    let mut out = Vec::with_capacity(6);
    for kind in [RUN_KIND, RUN_ONCE_KIND] {
        for (hive, view) in hive_views {
            let base = run_key_path(kind);
            let path = if enabled {
                base
            } else {
                disabled_key_path(&base)
            };
            out.push((RegistryLocation::new(hive, view, path), kind));
        }
    }
    out
}

fn collect_registry_items(
    loc: &RegistryLocation,
    kind: &str,
    enabled: bool,
    out: &mut Vec<StartupItem>,
) {
    let location = registry_location_label(loc, kind);
    for name in enum_value_names(loc) {
        // The default value has an empty name; it is not a startup entry.
        if name.is_empty() {
            continue;
        }
        // Keep the entry even if its value cannot be read as a string, so it
        // can still be removed; `command` is then empty.
        let command = get_string_value(loc, &name).unwrap_or_default();
        out.push(StartupItem {
            id: registry_id(loc, &name),
            name,
            command,
            location: location.clone(),
            kind: kind.to_string(),
            enabled,
            registry: Some(loc.clone()),
            folder_path: None,
        });
    }
}

fn set_registry_enabled(item: &StartupItem, enabled: bool) -> Result<(), String> {
    let source = item
        .registry
        .clone()
        .ok_or_else(|| format!("startup item '{}' has no registry location", item.name))?;

    let target_path = if enabled {
        enabled_key_path(&source.path)
    } else {
        disabled_key_path(&source.path)
    };
    if target_path == source.path {
        // Already in the requested form, or an unrecognised key whose last
        // segment cannot be mapped between enabled/disabled forms.
        let already_enabled_form = disabled_key_path(&source.path) != source.path;
        let already_disabled_form = enabled_key_path(&source.path) != source.path;
        if (enabled && already_enabled_form)
            || (!enabled && already_disabled_form)
            || item.enabled == enabled
        {
            return Ok(());
        }
        return Err(format!(
            "cannot {} startup item '{}': unrecognised key '{}'",
            if enabled { "enable" } else { "disable" },
            item.name,
            source.path
        ));
    }
    let target = RegistryLocation::new(source.hive, source.view, target_path);

    // Refuse to overwrite an existing target value (M-2). The source is
    // left untouched in this case.
    if target_value_exists(&target, &item.name) {
        return Err(format!(
            "startup value '{}' already exists at {} — refusing to overwrite",
            item.name,
            target.display_path()
        ));
    }

    let verb = if enabled { "enable" } else { "disable" };
    // Move raw typed bytes (M-3): preserves REG_EXPAND_SZ / REG_MULTI_SZ /
    // DWORD / binary values instead of lossily round-tripping as REG_SZ.
    // If the copy fails there is no string fallback — propagate the error.
    copy_value(&source, &item.name, &target, &item.name)
        .map_err(|e| format!("failed to {verb} startup item '{}': {e}", item.name))?;
    if let Err(e) = delete_value(&source, &item.name) {
        // Best effort: undo the copy so the item is not left enabled+disabled.
        // Safe to delete the target here: the check above proved no value
        // pre-existed at the target.
        let _ = delete_value(&target, &item.name);
        return Err(format!(
            "failed to {verb} startup item '{}': {e}",
            item.name
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Startup folders
// ---------------------------------------------------------------------------

fn startup_folder_under(base: &str) -> PathBuf {
    PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs\Startup")
}

/// (folder, UI location label) for the current-user and all-users Startup
/// folders, skipping any whose environment root is unset.
fn startup_folders() -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            out.push((
                startup_folder_under(&appdata),
                "Startup folder (current user)",
            ));
        }
    }
    if let Ok(program_data) = std::env::var("ProgramData") {
        if !program_data.is_empty() {
            out.push((
                startup_folder_under(&program_data),
                "Startup folder (all users)",
            ));
        }
    }
    out
}

fn collect_folder_items(folder: &Path, location: &str, enabled: bool, out: &mut Vec<StartupItem>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| path.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default();
        out.push(StartupItem {
            id: file_id(&path),
            command: path.display().to_string(),
            name,
            location: location.to_string(),
            kind: FOLDER_KIND.to_string(),
            enabled,
            registry: None,
            folder_path: Some(path),
        });
    }
}

fn set_folder_enabled(item: &StartupItem, enabled: bool) -> Result<(), String> {
    let source = item
        .folder_path
        .clone()
        .ok_or_else(|| format!("startup item '{}' has no folder path", item.name))?;
    if !source.exists() {
        return Err(format!("startup file not found: {}", source.display()));
    }
    let dest = if enabled {
        folder_enabled_path(&source)
    } else {
        folder_disabled_path(&source)
    };
    if dest == source {
        return Ok(()); // already in the requested location
    }
    if dest.exists() {
        return Err(format!("destination already exists: {}", dest.display()));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    std::fs::rename(&source, &dest).map_err(|e| {
        format!(
            "failed to {} startup item '{}': {e}",
            if enabled { "enable" } else { "disable" },
            item.name
        )
    })
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------------

/// `...\Run` -> `...\RunDisabledByUnrust`, `...\RunOnce` ->
/// `...\RunOnceDisabledByUnrust`. Only the last path segment is replaced;
/// already-disabled and unrecognised paths are returned unchanged.
fn disabled_key_path(path: &str) -> String {
    replace_last_segment(
        path,
        &[
            (RUN_KIND, "RunDisabledByUnrust"),
            (RUN_ONCE_KIND, "RunOnceDisabledByUnrust"),
        ],
    )
}

/// Inverse of [`disabled_key_path`].
fn enabled_key_path(path: &str) -> String {
    replace_last_segment(
        path,
        &[
            ("RunDisabledByUnrust", RUN_KIND),
            ("RunOnceDisabledByUnrust", RUN_ONCE_KIND),
        ],
    )
}

fn replace_last_segment(path: &str, replacements: &[(&str, &str)]) -> String {
    let trimmed = path.trim_end_matches('\\');
    let (prefix, last) = match trimmed.rsplit_once('\\') {
        Some((prefix, last)) => (Some(prefix), last),
        None => (None, trimmed),
    };
    for (from, to) in replacements {
        if last.eq_ignore_ascii_case(from) {
            return match prefix {
                Some(prefix) => format!(r"{prefix}\{to}"),
                None => to.to_string(),
            };
        }
    }
    trimmed.to_string()
}

fn registry_id(loc: &RegistryLocation, name: &str) -> String {
    format!("reg:{}:{}|{}", loc.display_path(), loc.view.as_str(), name)
}

fn file_id(path: &Path) -> String {
    format!("file:{}", path.display())
}

fn view_label(view: RegView) -> &'static str {
    match view {
        RegView::View64 => "64-bit",
        RegView::View32 => "32-bit",
        RegView::CurrentUser => "current user",
    }
}

fn registry_location_label(loc: &RegistryLocation, kind: &str) -> String {
    format!("{} {} ({})", loc.hive.short(), kind, view_label(loc.view))
}

/// The `DisabledByUnrust` subdirectory of a Startup folder.
fn disabled_folder(folder: &Path) -> PathBuf {
    folder.join(DISABLED_FOLDER_NAME)
}

/// Pure predicate for the M-2 overwrite refusal: an existing value at the
/// move target (including an empty string) means the move would overwrite.
fn would_overwrite(existing: Option<String>) -> bool {
    existing.is_some()
}

/// Whether any value (string or not) already exists at `loc`/`name`.
/// Read-only; used by the M-2 refusal check in `set_registry_enabled`.
/// `enum_value_names` sees DWORD/binary values that `get_string_value`
/// cannot read, so both checks are combined.
fn target_value_exists(loc: &RegistryLocation, name: &str) -> bool {
    enum_value_names(loc).iter().any(|n| n == name) || would_overwrite(get_string_value(loc, name))
}

/// Whether `path` looks like a file inside a Startup folder: at least
/// 4 components, and some ancestor directory is named `Startup`
/// (case-insensitive). This covers both `...\Programs\Startup\foo.lnk`
/// and the disabled store `...\Startup\DisabledByUnrust\foo.lnk`.
fn is_startup_folder_path(path: &Path) -> bool {
    if path.components().count() < 4 {
        return false;
    }
    let mut ancestor = path.parent();
    while let Some(dir) = ancestor {
        if let Some(name) = dir.file_name() {
            if name.to_string_lossy().eq_ignore_ascii_case("Startup") {
                return true;
            }
        }
        ancestor = dir.parent();
    }
    false
}

fn parent_is_disabled_folder(file: &Path) -> bool {
    file.parent()
        .and_then(|parent| parent.file_name())
        .is_some_and(|name| {
            name.to_string_lossy()
                .eq_ignore_ascii_case(DISABLED_FOLDER_NAME)
        })
}

/// `...\Startup\foo.lnk` -> `...\Startup\DisabledByUnrust\foo.lnk`.
/// A file already inside the disabled subdir maps to itself.
fn folder_disabled_path(file: &Path) -> PathBuf {
    if parent_is_disabled_folder(file) {
        return file.to_path_buf();
    }
    match (file.parent(), file.file_name()) {
        (Some(parent), Some(file_name)) => disabled_folder(parent).join(file_name),
        _ => file.to_path_buf(),
    }
}

/// `...\Startup\DisabledByUnrust\foo.lnk` -> `...\Startup\foo.lnk`.
/// A file already in the Startup folder itself maps to itself.
fn folder_enabled_path(file: &Path) -> PathBuf {
    if !parent_is_disabled_folder(file) {
        return file.to_path_buf();
    }
    let parent = match file.parent() {
        Some(parent) => parent,
        None => return file.to_path_buf(),
    };
    match (parent.parent(), file.file_name()) {
        (Some(grandparent), Some(file_name)) => grandparent.join(file_name),
        _ => file.to_path_buf(),
    }
}

fn is_not_found_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    // The registry crate reports Win32 failures as "(error N)"; 2 is
    // ERROR_FILE_NOT_FOUND and 3 is ERROR_PATH_NOT_FOUND.
    m.contains("not found")
        || m.contains("does not exist")
        || m.contains("no such")
        || m.contains("cannot find")
        || m.contains("file_not_found")
        || m.contains("(error 2)")
        || m.contains("(error 3)")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";

    #[test]
    fn disabled_key_path_replaces_last_segment() {
        assert_eq!(
            disabled_key_path(RUN),
            r"Software\Microsoft\Windows\CurrentVersion\RunDisabledByUnrust"
        );
        assert_eq!(
            disabled_key_path(RUN_ONCE),
            r"Software\Microsoft\Windows\CurrentVersion\RunOnceDisabledByUnrust"
        );
    }

    #[test]
    fn enabled_key_path_reverses_disabled_key_path() {
        assert_eq!(enabled_key_path(&disabled_key_path(RUN)), RUN);
        assert_eq!(enabled_key_path(&disabled_key_path(RUN_ONCE)), RUN_ONCE);
        assert_eq!(
            enabled_key_path(r"Software\Microsoft\Windows\CurrentVersion\RunDisabledByUnrust"),
            RUN
        );
        assert_eq!(
            enabled_key_path(r"Software\Microsoft\Windows\CurrentVersion\RunOnceDisabledByUnrust"),
            RUN_ONCE
        );
    }

    #[test]
    fn key_path_helpers_are_idempotent_and_segment_exact() {
        // Already in the target form: unchanged.
        assert_eq!(
            disabled_key_path(&disabled_key_path(RUN)),
            disabled_key_path(RUN)
        );
        assert_eq!(enabled_key_path(RUN), RUN);
        assert_eq!(enabled_key_path(RUN_ONCE), RUN_ONCE);
        // Trailing separator is ignored.
        assert_eq!(
            disabled_key_path(r"Software\Run\"),
            r"Software\RunDisabledByUnrust"
        );
        // Only the last segment is replaced, and only on an exact match.
        assert_eq!(
            disabled_key_path(r"Software\Run\Subkey"),
            r"Software\Run\Subkey"
        );
        assert_eq!(
            disabled_key_path(r"Software\Microsoft\Windows\CurrentVersion\RunSomething"),
            r"Software\Microsoft\Windows\CurrentVersion\RunSomething"
        );
        assert_eq!(disabled_key_path(""), "");
        assert_eq!(enabled_key_path(""), "");
        assert_eq!(disabled_key_path("Run"), "RunDisabledByUnrust");
        assert_eq!(enabled_key_path("RunOnceDisabledByUnrust"), "RunOnce");
    }

    #[test]
    fn registry_and_file_ids() {
        let loc = RegistryLocation::new(Hive::Hklm, RegView::View64, RUN);
        assert_eq!(
            registry_id(&loc, "My App"),
            r"reg:HKLM\Software\Microsoft\Windows\CurrentVersion\Run:64|My App"
        );
        let loc = RegistryLocation::new(Hive::Hklm, RegView::View32, RUN);
        assert_eq!(
            registry_id(&loc, "My App"),
            r"reg:HKLM\Software\Microsoft\Windows\CurrentVersion\Run:32|My App"
        );
        let loc = RegistryLocation::new(Hive::Hkcu, RegView::CurrentUser, RUN_ONCE);
        assert_eq!(
            registry_id(&loc, "My App"),
            r"reg:HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce:HKCU|My App"
        );
        assert_eq!(
            file_id(Path::new(r"C:\Startup\foo.lnk")),
            r"file:C:\Startup\foo.lnk"
        );
    }

    #[test]
    fn registry_id_includes_view_no_collision() {
        // HKLM 64-bit and 32-bit views of the same key/name must differ (L-7).
        let loc64 = RegistryLocation::new(Hive::Hklm, RegView::View64, RUN);
        let loc32 = RegistryLocation::new(Hive::Hklm, RegView::View32, RUN);
        assert_ne!(
            registry_id(&loc64, "OneDrive"),
            registry_id(&loc32, "OneDrive")
        );
        assert_eq!(
            registry_id(&loc32, "OneDrive"),
            r"reg:HKLM\Software\Microsoft\Windows\CurrentVersion\Run:32|OneDrive"
        );
    }

    #[test]
    fn would_overwrite_predicate() {
        // M-2: any existing target value (even empty) refuses the move.
        assert!(!would_overwrite(None));
        assert!(would_overwrite(Some(String::new())));
        assert!(would_overwrite(Some("C:\\App\\app.exe".to_string())));
    }

    #[test]
    fn is_startup_folder_path_cases() {
        assert!(is_startup_folder_path(Path::new(
            r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\foo.lnk"
        )));
        assert!(!is_startup_folder_path(Path::new(r"C:\Temp\foo.lnk")));
        assert!(is_startup_folder_path(Path::new(
            r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\DisabledByUnrust\foo.lnk"
        )));
        // Shallow paths (<4 components) refused even though a segment is Startup.
        // (On Windows `C:\foo.lnk` is 3 components: prefix, root, name.)
        assert!(!is_startup_folder_path(Path::new(r"C:\foo.lnk")));
        assert!(!is_startup_folder_path(Path::new(r"Startup\foo.lnk")));
        // Case-insensitive ancestor match.
        assert!(is_startup_folder_path(Path::new(
            r"C:\Users\me\startup\foo.lnk"
        )));
        // A file merely named Startup* under a non-Startup dir is not enough:
        // the filename itself is not an ancestor directory.
        assert!(!is_startup_folder_path(Path::new(
            r"C:\Users\me\Temp\Startup.lnk"
        )));
    }

    #[test]
    fn registry_location_labels() {
        let hklm64 = RegistryLocation::new(Hive::Hklm, RegView::View64, RUN);
        assert_eq!(registry_location_label(&hklm64, "Run"), "HKLM Run (64-bit)");
        let hklm32 = RegistryLocation::new(Hive::Hklm, RegView::View32, RUN);
        assert_eq!(registry_location_label(&hklm32, "Run"), "HKLM Run (32-bit)");
        let hkcu = RegistryLocation::new(Hive::Hkcu, RegView::CurrentUser, RUN_ONCE);
        assert_eq!(
            registry_location_label(&hkcu, "RunOnce"),
            "HKCU RunOnce (current user)"
        );
    }

    #[test]
    fn folder_disabled_and_enabled_paths() {
        let startup = Path::new(r"C:\Startup");
        let file = startup.join("foo.lnk");
        let disabled = startup.join("DisabledByUnrust").join("foo.lnk");

        assert_eq!(disabled_folder(startup), startup.join("DisabledByUnrust"));
        assert_eq!(folder_disabled_path(&file), disabled);
        assert_eq!(folder_enabled_path(&disabled), file);
        // Idempotent in both directions.
        assert_eq!(folder_disabled_path(&disabled), disabled);
        assert_eq!(folder_enabled_path(&file), file);
        // Round-trip.
        assert_eq!(folder_enabled_path(&folder_disabled_path(&file)), file);
        assert_eq!(
            folder_disabled_path(&folder_enabled_path(&disabled)),
            disabled
        );
    }

    #[test]
    fn startup_folder_under_environment_root() {
        assert_eq!(
            startup_folder_under(r"C:\Users\me\AppData\Roaming"),
            PathBuf::from(r"C:\Users\me\AppData\Roaming")
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup")
        );
    }

    #[test]
    fn run_key_paths() {
        assert_eq!(run_key_path("Run"), RUN);
        assert_eq!(run_key_path("RunOnce"), RUN_ONCE);
    }

    #[test]
    fn not_found_error_detection() {
        assert!(is_not_found_error("value not found"));
        assert!(is_not_found_error("file does not exist"));
        assert!(is_not_found_error(
            r"RegDeleteValueW failed (error 2) for HKLM\Software\Run"
        ));
        assert!(!is_not_found_error("Access is denied"));
        assert!(!is_not_found_error(
            r"RegOpenKeyExW failed (error 5) for HKLM\Software\Run"
        ));
    }
}
