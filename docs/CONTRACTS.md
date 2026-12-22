# Crate contracts (frozen for parallel agent work)

All crates are Windows-only in practice. Error type is `Result<T, String>` everywhere
unless documented otherwise: messages are user-facing English.

## unrust-core (lead-owned, complete)
- `InstalledApp` — one row in the Program list.
- `Source` — `Registry { hive, view, key_path }` where `key_path` is the full path below
  the hive root, e.g. `Software\Microsoft\Windows\CurrentVersion\Uninstall\Foo`, or
  `Store { package_full_name }`.
- `RegistryLocation { hive, view, path }` — generic registry address used by
  registry/startup/scanner crates. `path` is below the hive root, backslash separated.
- `Group::{Apps, System, Hidden, Store}`, `Hive::{Hklm, Hkcu}`, `RegView::{View64, View32, CurrentUser}`.
- Pure helpers: `parse_command_line`, `rewrite_for_quiet`, `msi_product_code`,
  `parse_install_date`, `classify_group`, `is_probably_update`, `fuzzy_score`,
  `dedupe_apps`, `DateVal::today()`, `DateVal::days_between`.
- `LeftoverItem { path, kind, size_bytes, confidence, reason }`,
  `LeftoverKind::{File, Dir, RegistryKey}`. For registry items `path` is the
  `Display`-style string `HKLM\Software\...` (see `RegistryLocation::display_path`).

## unrust-registry
```rust
pub fn enumerate_installed_apps() -> Vec<InstalledApp>
pub fn location_from_app(app: &InstalledApp) -> Option<RegistryLocation>
pub fn list_subkeys(loc: &RegistryLocation) -> Vec<String>        // subkey names only
pub fn enum_value_names(loc: &RegistryLocation) -> Vec<String>
pub fn key_exists(loc: &RegistryLocation) -> bool
pub fn get_string_value(loc: &RegistryLocation, name: &str) -> Option<String>
pub fn set_string_value(loc: &RegistryLocation, name: &str, value: &str) -> Result<(), String>
pub fn delete_value(loc: &RegistryLocation, name: &str) -> Result<(), String>
pub fn delete_tree(loc: &RegistryLocation) -> Result<(), String>
pub fn export_key(loc: &RegistryLocation, dest: &Path) -> Result<PathBuf, String> // via reg.exe
```
Implementation: hand-written Win32 FFI (`RegOpenKeyExW` etc.), explicit
`KEY_WOW64_64KEY`/`KEY_WOW64_32KEY` views, never `winreg`. Enumeration reads all three
views (HKLM-64, HKLM-32, HKCU), skips keys without `DisplayName` (e.g. pure update
rollups still have DisplayName — keep those; only skip missing/blank), builds
`InstalledApp` via core parsers, sets `group = classify_group(...)`.

## unrust-scanner (deps: core, registry)
```rust
pub fn scan_leftovers(app: &InstalledApp) -> Vec<LeftoverItem>         // files + registry
pub fn scan_registry_leftovers(app: &InstalledApp) -> Vec<LeftoverItem>
pub fn dir_size(path: &Path) -> u64
```
Heuristics: remnants under `install_location`'s parent/siblings, `%ProgramData%\<publisher|name>`,
`%AppData%`/`%LocalAppData%` dirs whose name matches app/publisher tokens, registry
`Software\<name|publisher>` keys, shortcut/icon paths parsed from uninstall strings.
Confidence: 90+ exact install-location/name match, 70 token match, <70 only with strong
reason. Never return Program Files shared dirs or other apps' uninstall keys.

## unrust-uninstall (deps: core, registry)
```rust
pub enum UninstallMode { Normal, Quiet }
pub struct UninstallOutcome { exit_code: Option<i32>, success: bool, message: String }
pub fn run_uninstall(app: &InstalledApp, mode: UninstallMode) -> Result<UninstallOutcome, String>
pub fn backup_uninstall_key(app: &InstalledApp, backup_dir: &Path) -> Result<PathBuf, String>
pub fn force_remove(app: &InstalledApp, leftovers: &[LeftoverItem], backup_dir: &Path)
    -> Result<Vec<String>, String>   // per-item log lines; also removes the uninstall key last
```
`run_uninstall`: parse via core, `rewrite_for_quiet` when Quiet, spawn, wait.
success = exit_code in {0, 1641, 3010} (3010 = success reboot required).
`force_remove`: export uninstall key + any RegistryKey leftovers to
`<backup_dir>/<app-name-slug>-<unix>.reg` first, then delete files (retry x3,
pending-reboot fallback) then registry trees. Refuse paths that are drive roots,
`%SystemRoot%`, or `%ProgramFiles%` itself.

## unrust-store (deps: core)
```rust
pub fn list_store_apps() -> Vec<InstalledApp>
pub fn remove_store_app(app: &InstalledApp) -> Result<String, String>
```
PowerShell: `Get-AppxPackage | Select Name,Version,Publisher,PackageFullName,InstallLocation,NonRemovable | ConvertTo-Json -Compress`.
Skip `NonRemovable=true` entries into group Hidden with uninstall_string=None.
Remove: `Remove-AppxPackage -Package <full name>`.

## unrust-startup (deps: core, registry)
```rust
pub struct StartupItem { id, name, command, location: String, kind: String, enabled: bool,
                         registry: Option<RegistryLocation>, folder_path: Option<PathBuf> }
pub fn list_startup_items() -> Vec<StartupItem>
pub fn set_enabled(item: &StartupItem, enabled: bool) -> Result<(), String>
pub fn remove_item(item: &StartupItem) -> Result<(), String>
```
Sources: HKLM/HKCU `Software\Microsoft\Windows\CurrentVersion\Run` (64+32 views),
disabled store `...\RunDisabledByUnrust`, and Startup folders (user + ProgramData).
Disable = move value/file, never delete. IDs stable: `reg:<display-path>|<value-name>` or `file:<path>`.

## unrust-tracker (deps: core, registry, notify =6.1.1)
```rust
pub struct Snapshot { files: HashMap<PathBuf, (u64, i64)>, registry_keys: Vec<String>, taken_at_unix: i64 }
pub enum TrackedKind { Created, Modified, RegistryKey }
pub struct TrackedChange { path: PathBuf, kind: TrackedKind, size_bytes: u64 }
pub fn default_roots() -> Vec<PathBuf>   // Program Files, Program Files (x86), ProgramData, AppData, LocalAppData
pub fn take_snapshot() -> Snapshot       // recursive walk of roots; registry: top-2 levels under Software in HKLM/HKCU
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> Vec<TrackedChange>
pub fn scan_registry_keys() -> Vec<String>
```
Snapshot walk must tolerate locked files and missing dirs. `files` value = (len, mtime_unix).

## unrust-updater (deps: core, ureq 2 rustls, sha2)
```rust
pub const REPO: &str = "skeletorflet/unrust";
pub struct UpdateInfo { version, download_url, sha256, release_url }
pub fn check_for_update(current_version: &str) -> Result<Option<UpdateInfo>, String>
pub fn download_update(info: &UpdateInfo, dest: &Path) -> Result<PathBuf, String>
pub fn apply_update(downloaded: &Path) -> Result<(), String>
```
GitHub `GET /repos/skeletorflet/unrust/releases/latest`; asset name contains
`x86_64` (or `aarch64` matching `std::env::consts::ARCH`); `latest.json` asset preferred
for sha256+url. `apply_update`: rename running exe to `<name>.old.exe`, copy new exe into
place, spawn it. Startup cleanup of `.old.exe` belongs to the app crate.

## unrust-app (binary; lead integrates, GUI agent owns)
CLI: `list [--json] [--group <apps|system|hidden|store|all>]`, `scan <id> [--json]`,
`uninstall <id> [--quiet|--force] [--yes]`, `startup list`, `update check`, `--version`, `--help`.
`<id>` = stable `InstalledApp.id` or 0-based index from `list`.
GUI: eframe+glow tabs Programs (Apps/System/Hidden), Store, Startup, Tracker; search
type-to-filter with `core::fuzzy_score`; detail pane; confirm dialogs; background
threads + `mpsc` + `request_repaint_after`. Elevation: GUI shows "Restart as
administrator" via ShellExecuteW `runas` when a destructive action fails with
access-denied (no embedded manifest in v1).
