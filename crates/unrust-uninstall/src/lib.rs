//! Uninstall execution (normal/quiet) and force removal with .reg backups.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use unrust_core::{
    parse_command_line, rewrite_for_quiet, Hive, InstalledApp, LeftoverItem, LeftoverKind, RegView,
    RegistryLocation,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UninstallMode {
    Normal,
    Quiet,
}

pub struct UninstallOutcome {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub message: String,
}

pub fn run_uninstall(app: &InstalledApp, mode: UninstallMode) -> Result<UninstallOutcome, String> {
    if app.source.is_store() {
        return Err(format!(
            "'{}' is a Microsoft Store app; remove it with Store app removal instead \
             (Remove-AppxPackage), not via a registry uninstall command",
            app.name
        ));
    }

    // Pick the command string to run. In Quiet mode a dedicated quiet string
    // wins; otherwise rewrite the normal string for quiet execution.
    let non_blank = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let (raw, from_quiet_string): (String, bool) = match mode {
        UninstallMode::Quiet => {
            if let Some(q) = non_blank(&app.quiet_uninstall_string) {
                (q, true)
            } else if let Some(u) = non_blank(&app.uninstall_string) {
                (u, false)
            } else {
                return Err(format!(
                    "no uninstall command recorded for '{}': both QuietUninstallString \
                     and UninstallString are missing",
                    app.name
                ));
            }
        }
        UninstallMode::Normal => match non_blank(&app.uninstall_string) {
            Some(u) => (u, false),
            None => {
                return Err(format!(
                    "no uninstall command recorded for '{}': UninstallString is missing",
                    app.name
                ));
            }
        },
    };

    let parsed = parse_command_line(&raw).ok_or_else(|| {
        format!(
            "could not parse uninstall command for '{}': '{raw}'",
            app.name
        )
    })?;
    let spec = if mode == UninstallMode::Quiet && !from_quiet_string {
        rewrite_for_quiet(&parsed)
    } else {
        parsed
    };

    let status = Command::new(&spec.program)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| {
            format!(
                "failed to start uninstaller for '{}' ('{}'): {e}",
                app.name,
                spec.to_command_line()
            )
        })?;

    let exit_code = status.code();
    let success = matches!(exit_code, Some(0 | 1641 | 3010));
    let message = match exit_code {
        Some(0) => format!("Uninstaller for '{}' succeeded with exit code 0.", app.name),
        Some(1641) => format!(
            "Uninstaller for '{}' succeeded with exit code 1641; the installer has \
             initiated a reboot to complete the removal.",
            app.name
        ),
        Some(3010) => format!(
            "Uninstaller for '{}' succeeded with exit code 3010; a reboot is \
             required to complete the removal.",
            app.name
        ),
        Some(code) => format!(
            "Uninstaller for '{}' failed with exit code {code}.",
            app.name
        ),
        None => format!(
            "Uninstaller for '{}' did not report an exit code (terminated abnormally).",
            app.name
        ),
    };

    Ok(UninstallOutcome {
        exit_code,
        success,
        message,
    })
}

pub fn backup_uninstall_key(app: &InstalledApp, backup_dir: &Path) -> Result<PathBuf, String> {
    if app.source.is_store() {
        return Err(format!(
            "'{}' is a Microsoft Store app and has no registry uninstall key to back up; \
             use Store app removal instead",
            app.name
        ));
    }
    let loc = unrust_registry::location_from_app(app).ok_or_else(|| {
        format!(
            "app '{}' has no registry uninstall key to back up",
            app.name
        )
    })?;
    std::fs::create_dir_all(backup_dir).map_err(|e| {
        format!(
            "could not create backup directory '{}': {e}",
            backup_dir.display()
        )
    })?;
    let file = backup_dir.join(backup_file_name(&app.name, unix_millis_now()));
    let file_display = file.display();
    unrust_registry::export_key(&loc, &file).map_err(|e| {
        format!(
            "could not export uninstall key for '{}' to '{file_display}': {e}",
            app.name
        )
    })
}

pub fn force_remove(
    app: &InstalledApp,
    leftovers: &[LeftoverItem],
    backup_dir: &Path,
) -> Result<Vec<String>, String> {
    let mut log: Vec<String> = Vec::new();

    // 1. Backups first, and they are mandatory: if the backup directory
    //    cannot be created or the uninstall-key export fails (registry
    //    apps), abort BEFORE any deletion. Store apps have no uninstall
    //    key to back up and skip this step.
    if let Err(e) = std::fs::create_dir_all(backup_dir) {
        return Err(format!(
            "could not create backup directory '{}': {e}; aborting \
             force-remove before any deletion",
            backup_dir.display()
        ));
    }
    if !app.source.is_store() {
        // If the uninstaller already ran successfully, the uninstall key is
        // gone: there is nothing to back up (same already-gone rule as for
        // leftover registry keys below), and cleanup must still proceed.
        let uninstall_key_gone = match unrust_registry::location_from_app(app) {
            Some(loc) => !unrust_registry::key_exists(&loc),
            None => false,
        };
        if uninstall_key_gone {
            log.push(format!(
                "uninstall key for '{}' already gone (removed by the uninstaller); no backup needed",
                app.name
            ));
        } else {
            match backup_uninstall_key(app, backup_dir) {
                Ok(p) => log.push(format!(
                    "backed up uninstall key for '{}' to {}",
                    app.name,
                    p.display()
                )),
                Err(e) => {
                    return Err(format!(
                        "could not back up uninstall key for '{}': {e}; aborting \
                         force-remove before any deletion",
                        app.name
                    ));
                }
            }
        }
    }

    // 2. Back up every parsable RegistryKey leftover before deleting any.
    //    Only successfully exported keys (and keys already gone) may be
    //    deleted below; on export failure the key is skipped with a
    //    warning.
    let mut backed_up_registry: HashSet<RegistryLocation> = HashSet::new();
    let mut registry_backup_no = 1usize;
    let backup_millis = unix_millis_now();
    for item in leftovers
        .iter()
        .filter(|i| i.kind == LeftoverKind::RegistryKey)
    {
        let display = item.path.to_string_lossy().trim().to_string();
        match parse_display_path(&display) {
            Some(loc) => {
                if registry_path_too_shallow(&loc) {
                    // Refused again during the deletion pass below.
                    continue;
                }
                if !unrust_registry::key_exists(&loc) {
                    backed_up_registry.insert(loc.clone());
                    log.push(format!(
                        "registry key already gone (no backup needed): {}",
                        display_with_view(&loc)
                    ));
                    continue;
                }
                let dest =
                    backup_dir.join(format!("registry-{registry_backup_no}-{backup_millis}.reg"));
                registry_backup_no += 1;
                match unrust_registry::export_key(&loc, &dest) {
                    Ok(p) => {
                        backed_up_registry.insert(loc.clone());
                        log.push(format!(
                            "backed up registry key {} to {}",
                            display_with_view(&loc),
                            p.display()
                        ));
                    }
                    Err(e) => log.push(format!(
                        "warning: could not back up registry key {}: {e}; \
                         it will be skipped",
                        display_with_view(&loc)
                    )),
                }
            }
            None => log.push(format!(
                "warning: skipping backup of unparsable registry path '{display}'"
            )),
        }
    }

    let roots = safety_roots();

    // 3. Files and directories (with safety refusals).
    for item in leftovers
        .iter()
        .filter(|i| i.kind != LeftoverKind::RegistryKey)
    {
        let path = &item.path;
        if is_refused_path(path, &roots) {
            log.push(format!(
                "refused: '{}' is empty, a drive root, or a protected system folder",
                path.display()
            ));
            continue;
        }
        delete_fs_leftover(item, &mut log);
    }

    // 4. Registry trees. RegistryKey leftovers are exempt from the
    //    filesystem checks, but shallow display paths are refused.
    for item in leftovers
        .iter()
        .filter(|i| i.kind == LeftoverKind::RegistryKey)
    {
        let display = item.path.to_string_lossy().trim().to_string();
        let loc = match parse_display_path(&display) {
            Some(loc) => loc,
            None => {
                log.push(format!(
                    "refused: '{display}' is not a valid HKLM/HKCU registry path"
                ));
                continue;
            }
        };
        if registry_path_too_shallow(&loc) {
            log.push(format!(
                "refused: registry path '{display}' has fewer than 2 path segments"
            ));
            continue;
        }
        // Mandatory backups: delete only keys that were successfully
        // exported above (or that are already gone).
        if !backed_up_registry.contains(&loc) && unrust_registry::key_exists(&loc) {
            log.push(format!(
                "warning: skipped registry key {} because its backup could \
                 not be created",
                display_with_view(&loc)
            ));
            continue;
        }
        delete_registry_tree(&loc, &mut log);
    }

    // 5. Last: the app's own uninstall key tree. The <2-segment depth
    //    floor applies here too (a crafted key_path such as "Software"
    //    must never delete a whole hive subtree); otherwise
    //    delete_registry_tree logs the result per view, warning on
    //    failure.
    match unrust_registry::location_from_app(app) {
        Some(loc) if registry_path_too_shallow(&loc) => {
            log.push(format!(
                "refused: uninstall key {} for '{}' has fewer than 2 path \
                 segments",
                display_with_view(&loc),
                app.name
            ));
        }
        Some(loc) => {
            log.push(format!(
                "removing uninstall key for '{}' ({})",
                app.name,
                display_with_view(&loc)
            ));
            delete_registry_tree(&loc, &mut log);
        }
        None => log.push(format!(
            "warning: skipping uninstall key removal for '{}': no registry \
             uninstall key (Microsoft Store app)",
            app.name
        )),
    }

    Ok(log)
}

/// Sanitized file-name slug for an app name: keep alphanumerics, spaces and
/// dashes; collapse runs of separators; trim both ends; at most 40 chars;
/// fall back to `"app"` when nothing usable remains.
fn slugify_app_name(name: &str) -> String {
    let mut slug = String::new();
    let mut last_was_sep = true;
    for ch in name.chars() {
        if ch.is_alphanumeric() {
            slug.push(ch);
            last_was_sep = false;
        } else if ch == '-' {
            if !last_was_sep {
                slug.push('-');
                last_was_sep = true;
            }
        } else if !last_was_sep {
            // Whitespace and any other punctuation act as a word separator,
            // collapsed to a single space.
            slug.push(' ');
            last_was_sep = true;
        }
    }
    let truncated: String = slug.chars().take(40).collect();
    let trimmed = truncated.trim_matches(|c| c == ' ' || c == '-');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn backup_file_name(app_name: &str, unix_millis: u128) -> String {
    format!("{}-{unix_millis}.reg", slugify_app_name(app_name))
}

fn unix_millis_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Lexical path normalization for safety comparisons: lowercase string with
/// '\\' separators where the `\\?\` / `\\?\UNC\` extended prefixes are
/// stripped, `.` segments dropped, `..` resolved lexically (popping the
/// previous normal segment), empty segments dropped, trailing '.'/' '
/// trimmed from each segment (Windows semantics), and the drive prefix
/// kept (`c:`). Returns `None` when a `..` cannot be resolved (it would
/// escape above the root/first segment) — callers must refuse such paths.
fn normalize_path_key_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_prefix = |prefix: &str| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let (rest, is_unc) = if has_prefix(r"\\?\UNC\") {
        (&trimmed[r"\\?\UNC\".len()..], true)
    } else if has_prefix(r"\\?\") {
        (&trimmed[r"\\?\".len()..], false)
    } else {
        (trimmed, false)
    };
    let is_rooted = rest.starts_with('\\') || rest.starts_with('/');
    let mut drive: Option<String> = None;
    let mut segments: Vec<String> = Vec::new();
    let mut first_segment = true;
    for raw_segment in rest.split(['\\', '/']) {
        if raw_segment.is_empty() {
            continue;
        }
        // Drive prefix ("c:") as the first segment.
        if first_segment
            && raw_segment.len() == 2
            && raw_segment.as_bytes()[0].is_ascii_alphabetic()
            && raw_segment.as_bytes()[1] == b':'
        {
            drive = Some(raw_segment.to_lowercase());
            first_segment = false;
            continue;
        }
        first_segment = false;
        let no_trailing_space = raw_segment.trim_end_matches(' ');
        if no_trailing_space == "." {
            continue;
        }
        if no_trailing_space == ".." {
            segments.pop()?;
            continue;
        }
        // Windows strips trailing dots/spaces from path segments.
        let cleaned = raw_segment.trim_end_matches(['.', ' ']);
        if cleaned.is_empty() || cleaned == "." {
            continue;
        }
        if cleaned == ".." {
            segments.pop()?;
            continue;
        }
        segments.push(cleaned.to_lowercase());
    }
    if let Some(drive) = drive {
        if segments.is_empty() {
            Some(drive)
        } else {
            Some(format!("{drive}\\{}", segments.join("\\")))
        }
    } else if is_unc {
        Some(format!("\\\\{}", segments.join("\\")))
    } else if is_rooted {
        Some(format!("\\{}", segments.join("\\")))
    } else {
        Some(segments.join("\\"))
    }
}

fn normalize_path_key(path: &Path) -> Option<String> {
    normalize_path_key_str(&path.to_string_lossy())
}

/// Protected environment roots, already lexically normalized, grouped by
/// policy category.
#[derive(Clone, Debug, Default)]
struct ProtectedRoots {
    /// `SystemRoot`, `windir` — nothing at or below these is ever allowed.
    system: Vec<String>,
    /// `ProgramFiles`, `ProgramFiles(x86)`, `ProgramW6432` — only
    /// `<root>\<Vendor>\<App>` (depth >= 2, non-shared) is allowed.
    program_files: Vec<String>,
    /// `APPDATA`, `LOCALAPPDATA`, `ProgramData` — children allowed, the
    /// roots themselves refused.
    other: Vec<String>,
}

impl ProtectedRoots {
    /// Build from raw root paths, normalizing each (unresolvable/empty
    /// roots are dropped). Test-only: production roots come from the env.
    #[cfg(test)]
    fn new(system: &[&str], program_files: &[&str], other: &[&str]) -> Self {
        fn collect(roots: &[&str]) -> Vec<String> {
            roots
                .iter()
                .filter_map(|r| normalize_path_key_str(r))
                .filter(|s| !s.is_empty())
                .collect()
        }
        ProtectedRoots {
            system: collect(system),
            program_files: collect(program_files),
            other: collect(other),
        }
    }

    /// Read the protected roots from the environment.
    fn from_env() -> Self {
        fn collect(names: &[&str]) -> Vec<String> {
            names
                .iter()
                .filter_map(std::env::var_os)
                .filter(|v| !v.is_empty())
                .filter_map(|v| normalize_path_key_str(&v.to_string_lossy()))
                .filter(|s| !s.is_empty())
                .collect()
        }
        ProtectedRoots {
            system: collect(&["SystemRoot", "windir"]),
            program_files: collect(&["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]),
            other: collect(&["APPDATA", "LOCALAPPDATA", "ProgramData"]),
        }
    }
}

/// Protected system roots taken from the environment.
fn safety_roots() -> ProtectedRoots {
    ProtectedRoots::from_env()
}

/// Remainder of `norm` below `root` (without the separating '\\'), or
/// `None` when `norm` is not at-or-under `root`. Empty remainder = equal.
fn root_remainder<'a>(norm: &'a str, root: &str) -> Option<&'a str> {
    let rest = norm.strip_prefix(root)?;
    if rest.is_empty() {
        Some("")
    } else if let Some(r) = rest.strip_prefix('\\') {
        Some(r)
    } else if root.ends_with('\\') {
        Some(rest)
    } else {
        None
    }
}

fn is_under_root(norm: &str, root: &str) -> bool {
    norm != root && root_remainder(norm, root).is_some()
}

/// First segments below a Program Files root that are always shared/system
/// directories, never a single app's leftover.
const BLOCKED_PROGRAM_FILES_FIRST_SEGMENTS: &[&str] = &[
    "common files",
    "windowsapps",
    "windows nt",
    "internet explorer",
    "windows media player",
    "microsoft office",
];

/// Protected-root policy over an already-normalized path (see
/// [`normalize_path_key_str`]; unresolved `..` must be refused by the
/// caller before this is consulted, and is also refused defensively here).
fn is_refused_normalized(norm: &str, roots: &ProtectedRoots) -> bool {
    if norm.is_empty() {
        return true;
    }
    if norm.split('\\').any(|s| s == ".." || s == ".") {
        return true;
    }
    // Bare roots: "\", "c:", "c:\"-normalized forms.
    let bytes = norm.as_bytes();
    if norm == "\\"
        || (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3 && bytes[2] == b'\\')
    {
        return true;
    }
    if roots
        .system
        .iter()
        .chain(&roots.program_files)
        .chain(&roots.other)
        .any(|r| r == norm)
    {
        return true;
    }
    // Anything at any depth under the system roots is always refused.
    if roots.system.iter().any(|r| is_under_root(norm, r)) {
        return true;
    }
    // Program Files: require >= 2 segments below the root and a first
    // segment that is not a known shared directory.
    for root in &roots.program_files {
        if let Some(rest) = root_remainder(norm, root) {
            if norm == root {
                return true;
            }
            let segments: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
            if segments.len() < 2 {
                return true;
            }
            if BLOCKED_PROGRAM_FILES_FIRST_SEGMENTS.contains(&segments[0]) {
                return true;
            }
        }
    }
    // Children of APPDATA/LOCALAPPDATA/ProgramData roots are allowed.
    false
}

/// Safety predicate for deletion: refuse empty paths and bare roots, any
/// path whose lexical normalization is unresolvable or refused by the
/// protected-root policy, and — when the path exists — any path whose
/// canonical form (junctions/`\\?\` resolved via `std::fs::canonicalize`)
/// is refused. Either form being refused is enough.
fn is_refused_path(path: &Path, roots: &ProtectedRoots) -> bool {
    if path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty() {
        return true;
    }
    match normalize_path_key(path) {
        None => return true,
        Some(norm) => {
            if is_refused_normalized(&norm, roots) {
                return true;
            }
        }
    }
    if std::fs::symlink_metadata(path).is_ok() {
        if let Ok(canonical) = std::fs::canonicalize(path) {
            match normalize_path_key(&canonical) {
                None => return true,
                Some(norm) => {
                    if is_refused_normalized(&norm, roots) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Display prefix carrying the registry view: `HKLM64`, `HKLM32`, `HKCU`.
fn registry_view_prefix(hive: Hive, view: RegView) -> &'static str {
    match (hive, view) {
        (Hive::Hklm, RegView::View32) => "HKLM32",
        (Hive::Hklm, _) => "HKLM64",
        (Hive::Hkcu, _) => "HKCU",
    }
}

/// View-carrying display path, e.g. `HKLM32\Software\Foo`.
fn display_with_view(loc: &RegistryLocation) -> String {
    format!(
        "{}\\{}",
        registry_view_prefix(loc.hive, loc.view),
        loc.path.trim_start_matches('\\')
    )
}

/// Parse a registry display path into a `RegistryLocation` below the hive
/// root, preserving the view: `HKLM64`/`HKLM` (legacy) and
/// `HKEY_LOCAL_MACHINE...` map to the 64-bit view, `HKLM32` to the 32-bit
/// view, `HKCU`/`HKEY_CURRENT_USER...` to the current-user view.
fn parse_display_path(display: &str) -> Option<RegistryLocation> {
    let s = display
        .trim()
        .trim_start_matches('"')
        .trim_end_matches('"')
        .trim();
    if s.is_empty() {
        return None;
    }
    // Longest/most-specific prefixes first; plain `HKLM` is the legacy
    // spelling of the 64-bit view.
    const PREFIXES: [(&str, Hive, RegView); 6] = [
        ("HKLM64", Hive::Hklm, RegView::View64),
        ("HKLM32", Hive::Hklm, RegView::View32),
        ("HKLM", Hive::Hklm, RegView::View64),
        ("HKEY_LOCAL_MACHINE", Hive::Hklm, RegView::View64),
        ("HKCU", Hive::Hkcu, RegView::CurrentUser),
        ("HKEY_CURRENT_USER", Hive::Hkcu, RegView::CurrentUser),
    ];
    for (prefix, hive, view) in PREFIXES {
        let Some(head) = s.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let rest = &s[prefix.len()..];
        let first = rest.chars().next()?;
        if !matches!(first, '\\' | '/' | ':') {
            continue;
        }
        let path = rest
            .trim_start_matches(['\\', '/', ':'])
            .trim_end_matches(['\\', '/']);
        if path.is_empty() {
            return None;
        }
        return Some(RegistryLocation::new(hive, view, path.replace('/', "\\")));
    }
    None
}

fn registry_path_segments(loc: &RegistryLocation) -> usize {
    loc.path
        .split('\\')
        .filter(|segment| !segment.is_empty())
        .count()
}

/// Refuse registry deletions shallower than two segments below the hive
/// (e.g. `HKLM\Software` itself).
fn registry_path_too_shallow(loc: &RegistryLocation) -> bool {
    registry_path_segments(loc) < 2
}

fn view_label(view: RegView) -> &'static str {
    match view {
        RegView::View64 => "64-bit",
        RegView::View32 => "32-bit",
        RegView::CurrentUser => "current user",
    }
}

fn is_not_found_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    if m.contains("not found")
        || m.contains("not_found")
        || m.contains("does not exist")
        || m.contains("cannot find")
        || m.contains("no such")
    {
        return true;
    }
    // Numeric Win32 codes (ERROR_FILE_NOT_FOUND = 2,
    // ERROR_PATH_NOT_FOUND = 3) mentioned alongside "error", or a bare
    // numeric message.
    let trimmed = m.trim();
    if trimmed == "2" || trimmed == "3" {
        return true;
    }
    m.contains("error")
        && m.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| token == "2" || token == "3")
}

/// Delete a registry tree in every applicable view. HKLM keys are tried in
/// the 64-bit view first, then the 32-bit view; HKCU uses the current-user
/// view only. Missing keys count as success.
fn delete_registry_tree(loc: &RegistryLocation, log: &mut Vec<String>) {
    let variants: Vec<RegistryLocation> = match loc.hive {
        Hive::Hkcu => vec![loc.clone()],
        Hive::Hklm => vec![
            RegistryLocation::new(Hive::Hklm, RegView::View64, loc.path.clone()),
            RegistryLocation::new(Hive::Hklm, RegView::View32, loc.path.clone()),
        ],
    };
    for variant in &variants {
        let label = format!(
            "{} ({} view)",
            display_with_view(variant),
            view_label(variant.view)
        );
        if !unrust_registry::key_exists(variant) {
            log.push(format!("registry key already gone: {label}"));
            continue;
        }
        match unrust_registry::delete_tree(variant) {
            Ok(()) => log.push(format!("deleted registry key: {label}")),
            Err(e) if is_not_found_error(&e) => {
                log.push(format!("registry key already gone: {label}"));
            }
            Err(e) => log.push(format!(
                "warning: could not delete registry key {label}: {e}"
            )),
        }
    }
}

/// Best-effort recursive size in bytes (files only; symlinks not followed).
fn compute_fs_size(path: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(metadata) = std::fs::symlink_metadata(&current) else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&current) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        } else {
            total += metadata.len();
        }
    }
    total
}

fn delete_fs_leftover(item: &LeftoverItem, log: &mut Vec<String>) {
    let path = &item.path;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log.push(format!("already gone: '{}' (skipped)", path.display()));
            return;
        }
        Err(e) => {
            log.push(format!(
                "warning: could not inspect '{}': {e} (skipped)",
                path.display()
            ));
            return;
        }
    };

    let is_dir = metadata.file_type().is_dir() && !metadata.file_type().is_symlink();
    let size = if item.size_bytes > 0 {
        item.size_bytes
    } else {
        compute_fs_size(path)
    };

    let mut last_err: Option<std::io::Error> = None;
    let mut deleted = false;
    for attempt in 1..=3 {
        let result = if is_dir {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match result {
            Ok(()) => {
                deleted = true;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
    if deleted {
        log.push(format!(
            "deleted {}: {} ({size} bytes)",
            if is_dir { "dir" } else { "file" },
            path.display()
        ));
        return;
    }

    let err_text = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "unknown error".to_string());

    // Locked: rename aside and schedule the renamed copy for deletion on
    // the next reboot; if even the rename fails, schedule the original.
    let pending = PathBuf::from(format!("{}.unrust-pending-delete", path.display()));
    match std::fs::rename(path, &pending) {
        Ok(()) => match schedule_delete_on_reboot(&pending) {
            Ok(()) => log.push(format!(
                "scheduled for deletion on reboot: {} (renamed from '{}' \
                 after delete failed: {err_text})",
                pending.display(),
                path.display()
            )),
            Err(e) => log.push(format!(
                "warning: could not delete '{}' ({err_text}) and could not \
                 schedule renamed copy '{}' for deletion on reboot: {e}",
                path.display(),
                pending.display()
            )),
        },
        Err(rename_err) => match schedule_delete_on_reboot(path) {
            Ok(()) => log.push(format!(
                "scheduled for deletion on reboot: {} (delete failed: \
                 {err_text}; rename to '{}' failed: {rename_err})",
                path.display(),
                pending.display()
            )),
            Err(e) => log.push(format!(
                "warning: could not delete '{}': {err_text}; rename to '{}' \
                 failed: {rename_err}; scheduling deletion on reboot failed: {e}",
                path.display(),
                pending.display()
            )),
        },
    }
}

#[cfg(windows)]
const MOVEFILE_DELAY_UNTIL_REBOOT: u32 = 4;

#[cfg(windows)]
extern "system" {
    fn MoveFileExW(existing_file_name: *const u16, new_file_name: *const u16, flags: u32) -> i32;
    fn GetLastError() -> u32;
}

/// Schedule `path` for deletion on the next reboot via `MoveFileExW`.
#[cfg(windows)]
fn schedule_delete_on_reboot(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result =
        unsafe { MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    if result != 0 {
        Ok(())
    } else {
        Err(format!("MoveFileExW failed with error {}", unsafe {
            GetLastError()
        }))
    }
}

#[cfg(not(windows))]
fn schedule_delete_on_reboot(_path: &Path) -> Result<(), String> {
    Err("scheduling deletion on reboot is only supported on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrust_core::{Group, Source};

    fn fake_app(name: &str, source: Source) -> InstalledApp {
        InstalledApp {
            id: "test-app".to_string(),
            name: name.to_string(),
            version: None,
            publisher: None,
            install_location: None,
            uninstall_string: None,
            quiet_uninstall_string: None,
            estimated_size_bytes: None,
            install_date_raw: None,
            install_date: None,
            system_component: false,
            windows_installer: false,
            msi_product_code: None,
            group: Group::Apps,
            source,
        }
    }

    fn registry_app(name: &str) -> InstalledApp {
        fake_app(
            name,
            Source::Registry {
                hive: Hive::Hklm,
                view: RegView::View64,
                key_path: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\TestApp"
                    .to_string(),
            },
        )
    }

    #[test]
    fn slug_basic_and_collapse() {
        assert_eq!(slugify_app_name("  Foo   Bar  "), "Foo Bar");
        assert_eq!(slugify_app_name("Foo---Bar"), "Foo-Bar");
        assert_eq!(slugify_app_name("Foo - Bar"), "Foo Bar");
        assert_eq!(
            slugify_app_name("Microsoft Visual C++ 2015 Redistributable"),
            "Microsoft Visual C 2015 Redistributable"
        );
        assert_eq!(slugify_app_name("App (x64)"), "App x64");
    }

    #[test]
    fn slug_fallback_and_length() {
        assert_eq!(slugify_app_name(""), "app");
        assert_eq!(slugify_app_name("!!!"), "app");
        assert_eq!(slugify_app_name("   "), "app");
        assert_eq!(slugify_app_name(&"A".repeat(50)), "A".repeat(40));
        // Truncation must not leave a trailing separator.
        let name = format!("{} BCDEF", "A".repeat(39));
        assert_eq!(slugify_app_name(&name), "A".repeat(39));
    }

    #[test]
    fn backup_file_name_format() {
        assert_eq!(backup_file_name("My App!", 42), "My App-42.reg");
        assert_eq!(backup_file_name("", 7), "app-7.reg");
    }

    #[test]
    fn backup_file_name_uses_unix_millis() {
        // Millisecond timestamps keep same-second repeats from colliding.
        let a = backup_file_name("App", 1_700_000_000_000);
        let b = backup_file_name("App", 1_700_000_000_001);
        assert_eq!(a, "App-1700000000000.reg");
        assert_eq!(b, "App-1700000000001.reg");
        assert_ne!(a, b);
    }

    fn fake_roots() -> ProtectedRoots {
        ProtectedRoots::new(
            &[r"C:\Fake\Windows"],
            &[r"C:\Fake\Program Files"],
            &[r"C:\Fake\AppData\Roaming", r"C:\Fake\ProgramData"],
        )
    }

    #[test]
    fn refused_empty_and_bare_roots() {
        let roots = fake_roots();
        assert!(is_refused_path(Path::new(""), &roots));
        assert!(is_refused_path(Path::new("   "), &roots));
        assert!(is_refused_path(Path::new(r"C:\"), &roots));
        assert!(is_refused_path(Path::new("C:/"), &roots));
        assert!(is_refused_path(Path::new(r"C:"), &roots));
        assert!(is_refused_path(Path::new("\\"), &roots));
    }

    #[test]
    fn refused_protected_roots_case_insensitive() {
        let roots = fake_roots();
        assert!(is_refused_path(Path::new(r"c:\fake\windows"), &roots));
        assert!(is_refused_path(Path::new(r"C:\Fake\Windows\"), &roots));
        assert!(is_refused_path(Path::new("C:/Fake/Windows"), &roots));
        assert!(is_refused_path(Path::new(r"C:\FAKE\PROGRAM FILES"), &roots));
        assert!(is_refused_path(Path::new(r"C:\Fake\ProgramData"), &roots));
    }

    #[test]
    fn refused_system_children_and_shallow_program_files() {
        let roots = fake_roots();
        // Anything under the (fake) SystemRoot is refused at any depth;
        // the system root is `C:\Fake\Windows` only because the test
        // injects it as such — the real env root is used in production.
        assert!(is_refused_path(
            Path::new(r"C:\Fake\Windows\System32"),
            &roots
        ));
        assert!(is_refused_path(
            Path::new(r"C:\Fake\Windows\System32\drivers"),
            &roots
        ));
        // Program Files itself and depth-1 children are refused...
        assert!(is_refused_path(
            Path::new(r"C:\Fake\Program Files\SomeApp"),
            &roots
        ));
        // ...as are shared Program Files directories at any depth.
        assert!(is_refused_path(
            Path::new(r"C:\Fake\Program Files\Common Files\Vendor\App"),
            &roots
        ));
        assert!(is_refused_path(
            Path::new(r"C:\Fake\Program Files\WindowsApps\Foo"),
            &roots
        ));
    }

    #[test]
    fn refused_disguised_spellings() {
        // Roots injected explicitly: C:\Windows is the SystemRoot here.
        let roots = ProtectedRoots::new(&[r"C:\Windows"], &[r"C:\Program Files"], &[]);
        for p in [
            r"C:\Windows",
            r"\\?\C:\Windows",
            r"C:\Windows.",
            r"C:\Windows\System32",
            r"C:\Program Files\..\Windows",
            r"C:\Windows\System32\..",
            r"C:\Program Files",
            r"C:\Program Files\SomeApp",
            r"C:\..\Windows",
            "C:/Windows/System32/",
        ] {
            assert!(is_refused_path(Path::new(p), &roots), "{p} must be refused");
        }
        // Lexical normalization itself: `..` resolved, trailing dot trimmed,
        // unresolvable `..` yields None (refused by is_refused_path).
        assert_eq!(
            normalize_path_key_str(r"C:\Program Files\..\Windows").as_deref(),
            Some(r"c:\windows")
        );
        assert_eq!(normalize_path_key_str(r"C:\..\Windows"), None);
    }

    #[test]
    fn allowed_paths_under_and_outside_roots() {
        let roots = fake_roots();
        // Program Files at depth >= 2 under a non-shared vendor dir: allowed.
        assert!(!is_refused_path(
            Path::new(r"C:\Fake\Program Files\Vendor\SomeApp"),
            &roots
        ));
        assert!(!is_refused_path(Path::new(r"D:\Apps\Foo"), &roots));
        // Children of APPDATA/ProgramData-class roots: allowed.
        assert!(!is_refused_path(
            Path::new(r"C:\Fake\AppData\Roaming\Vendor\App"),
            &roots
        ));
        assert!(!is_refused_path(
            Path::new(r"C:\Fake\ProgramData\Vendor\App"),
            &roots
        ));
        assert!(!is_refused_path(Path::new(r"relative\path"), &roots));
    }

    #[test]
    fn parse_display_hklm_and_hkcu() {
        let loc = parse_display_path(r"HKLM\Software\Microsoft\Foo").expect("HKLM parse");
        assert_eq!(loc.hive, Hive::Hklm);
        assert_eq!(loc.view, RegView::View64);
        assert_eq!(loc.path, r"Software\Microsoft\Foo");

        let loc = parse_display_path(r"HKCU\Software\Foo").expect("HKCU parse");
        assert_eq!(loc.hive, Hive::Hkcu);
        assert_eq!(loc.view, RegView::CurrentUser);
        assert_eq!(loc.path, r"Software\Foo");
    }

    #[test]
    fn parse_display_preserves_registry_view() {
        let loc = parse_display_path(r"HKLM64\Software\Foo").expect("HKLM64 parse");
        assert_eq!(loc.hive, Hive::Hklm);
        assert_eq!(loc.view, RegView::View64);
        assert_eq!(loc.path, r"Software\Foo");

        let loc = parse_display_path(r"HKLM32\Software\Foo").expect("HKLM32 parse");
        assert_eq!(loc.hive, Hive::Hklm);
        assert_eq!(loc.view, RegView::View32);
        assert_eq!(loc.path, r"Software\Foo");

        // Legacy plain HKLM is the 64-bit view (covered above too).
        let loc = parse_display_path(r"HKLM\Software\Foo").expect("legacy HKLM parse");
        assert_eq!(loc.view, RegView::View64);

        // Case-insensitive view prefixes.
        let loc = parse_display_path(r"hklm32\Software\Foo").expect("lowercase HKLM32");
        assert_eq!(loc.view, RegView::View32);
    }

    #[test]
    fn parse_display_case_and_long_names() {
        let loc = parse_display_path(r"hklm\Software\Foo").expect("lowercase parse");
        assert_eq!(loc.hive, Hive::Hklm);
        assert_eq!(loc.path, r"Software\Foo");

        let loc = parse_display_path(r"HKEY_LOCAL_MACHINE\Software\Foo").expect("long HKLM parse");
        assert_eq!(loc.hive, Hive::Hklm);
        assert_eq!(loc.path, r"Software\Foo");

        let loc = parse_display_path(r"HKEY_CURRENT_USER\Software\Foo").expect("long HKCU parse");
        assert_eq!(loc.hive, Hive::Hkcu);
        assert_eq!(loc.view, RegView::CurrentUser);
    }

    #[test]
    fn parse_display_rejects_garbage() {
        assert!(parse_display_path("").is_none());
        assert!(parse_display_path("HKLM").is_none());
        assert!(parse_display_path(r"HKLM").is_none());
        assert!(parse_display_path("HKLM\\").is_none());
        assert!(parse_display_path(r"Software\Foo").is_none());
        assert!(parse_display_path(r"HKLMX\Software\Foo").is_none());
        assert!(parse_display_path(r"HKEY_USERS\Software\Foo").is_none());
    }

    #[test]
    fn registry_shallow_paths_are_refused() {
        let shallow = parse_display_path(r"HKLM\Software").expect("parse");
        assert_eq!(registry_path_segments(&shallow), 1);
        assert!(registry_path_too_shallow(&shallow));

        let deep = parse_display_path(r"HKLM\Software\Foo").expect("parse");
        assert_eq!(registry_path_segments(&deep), 2);
        assert!(!registry_path_too_shallow(&deep));

        let deep_cu = parse_display_path(r"HKCU\Software\Microsoft\Foo").expect("parse");
        assert_eq!(registry_path_segments(&deep_cu), 3);
        assert!(!registry_path_too_shallow(&deep_cu));
    }

    #[test]
    fn store_apps_are_rejected_without_spawning() {
        let app = fake_app(
            "Store App",
            Source::Store {
                package_full_name: "Foo_1.0_x64__publisher".to_string(),
            },
        );
        match run_uninstall(&app, UninstallMode::Normal) {
            Err(e) => assert!(e.contains("Store"), "unexpected error: {e}"),
            Ok(_) => panic!("expected Err for Store app"),
        }
        match backup_uninstall_key(&app, Path::new("unused-backup-dir")) {
            Err(e) => assert!(e.contains("Store"), "unexpected error: {e}"),
            Ok(_) => panic!("expected Err for Store app"),
        }
    }

    #[test]
    fn missing_uninstall_command_is_an_error() {
        let app = registry_app("No Command App");
        match run_uninstall(&app, UninstallMode::Quiet) {
            Err(e) => assert!(e.contains("no uninstall command"), "unexpected error: {e}"),
            Ok(_) => panic!("expected Err when no command is recorded"),
        }
    }
}
